//! Projects and plans: adding them, and listing what a caller may read.

use super::token::{Caller, ReadScope};
use super::write::App;
use crate::store::{
    Base, Change, Decision, EventRow, Outcome, PlanRow, ProjectRow, ReadPlan, ReadStore, Reject,
    Rejection, Scope, Snapshot, StoreError, WriteLogic, WriteRequest, WriteStore,
};
use cardplan_core::workflow::Workflow;
use serde_json::{Map, Value, json};

/// The most characters a project or plan slug may hold.
pub const MAX_SLUG_CHARS: usize = 64;

/// The most characters a project name or a plan title may hold.
pub const MAX_TITLE_CHARS: usize = 200;

/// Whether `slug` is 1 to [`MAX_SLUG_CHARS`] lowercase ASCII letters, digits and inner
/// hyphens, starting with a letter or digit.
pub fn valid_slug(slug: &str) -> bool {
    let bytes = slug.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_SLUG_CHARS
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        && bytes[0] != b'-'
        && bytes[bytes.len() - 1] != b'-'
}

/// Whether `repo` reads `owner/name`: two parts of ASCII letters, digits, `.`, `_` and
/// `-`, neither of them `.` or `..`.
fn valid_repo(repo: &str) -> bool {
    let Some((owner, name)) = repo.split_once('/') else {
        return false;
    };
    let part = |p: &str| {
        !p.is_empty()
            && p.len() <= 100
            && p != "."
            && p != ".."
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    };
    part(owner) && part(name)
}

/// Format characters that change how the text around them shows or hide text:
/// directional marks and overrides, zero-width spaces, soft hyphens, line and paragraph
/// separators, invisible operators, annotations, the language tag and the byte order mark.
/// The zero width joiner and non-joiner and the emoji tag characters stay allowed:
/// scripts and emoji sequences need them.
fn invisible(c: char) -> bool {
    matches!(c,
        '\u{00ad}' | '\u{034f}' | '\u{061c}' | '\u{180e}' | '\u{200b}' | '\u{200e}'
        | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
        | '\u{fff9}'..='\u{fffb}' | '\u{e0001}')
}

/// Letters that show as blank: the Hangul fillers and the blank Braille pattern.
fn blank(c: char) -> bool {
    matches!(
        c,
        '\u{115f}' | '\u{1160}' | '\u{2800}' | '\u{3164}' | '\u{ffa0}'
    )
}

/// Text of at most [`MAX_TITLE_CHARS`] characters after trimming, without control
/// characters or [`invisible`] ones, holding at least one letter, digit or ASCII symbol
/// that is not [`blank`].
fn valid_title(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.chars().count() <= MAX_TITLE_CHARS
        && !trimmed.chars().any(|c| c.is_control() || invisible(c))
        && trimmed
            .chars()
            .any(|c| (c.is_alphanumeric() || c.is_ascii_graphic()) && !blank(c))
}

/// The projects `caller` may read.
pub async fn projects<S: ReadStore>(
    store: &S,
    caller: &Caller,
) -> Result<Vec<ProjectRow>, StoreError> {
    let mut rows = store.projects().await?;
    rows.retain(|p| caller.read_scope(&p.slug).is_some());
    Ok(rows)
}

/// The plans `caller` may read, of the project `project` or of every project. A named
/// project that does not exist is [`Rejection::NotFound`] for owners; one a session
/// cannot reach, existing or not, is [`Rejection::OutOfScope`].
pub async fn plans<S: ReadStore>(
    store: &S,
    caller: &Caller,
    project: Option<&str>,
) -> Result<Result<Vec<PlanRow>, Rejection>, StoreError> {
    if let Some(slug) = project {
        if caller.read_scope(slug).is_none() {
            return Ok(Err(Rejection::OutOfScope));
        }
        if !store.projects().await?.iter().any(|p| p.slug == slug) {
            return Ok(Err(if caller.scope == Scope::Owner {
                Rejection::NotFound
            } else {
                Rejection::OutOfScope
            }));
        }
    }
    let mut rows = store.plans(project).await?;
    rows.retain(|p| match caller.read_scope(&p.project) {
        None => false,
        Some(ReadScope::All) => true,
        Some(ReadScope::Plans(plans)) => plans.contains(&p.slug),
    });
    Ok(Ok(rows))
}

/// A project as clients see it.
pub fn project_json(row: &ProjectRow) -> Value {
    json!({
        "slug": row.slug,
        "name": row.name,
        "repo": row.repo,
        "created_at": row.created_at,
    })
}

/// A plan as clients see it.
pub fn plan_json(row: &PlanRow) -> Value {
    json!({
        "project": row.project,
        "slug": row.slug,
        "title": row.title,
        "workflow": row.workflow,
        "status": row.status,
        "version": row.version,
        "created_at": row.created_at,
        "updated_at": row.updated_at,
    })
}

/// Adds a project: body `{slug, name?, repo?}`; the name defaults to the slug. Owners
/// only. Answers 201 with the project.
pub async fn add_project<S: WriteStore>(
    app: &App<S>,
    request: &WriteRequest,
) -> Result<Outcome, StoreError> {
    app.write(request, &ProjectLogic(Op::Project)).await
}

/// Adds a plan to the route's project: body `{project, slug, title, workflow}`, where
/// `project` is the route's project and `workflow` names a built-in workflow. Owners only.
/// Answers 201 with the plan.
pub async fn add_plan<S: WriteStore>(
    app: &App<S>,
    request: &WriteRequest,
) -> Result<Outcome, StoreError> {
    app.write(request, &ProjectLogic(Op::Plan)).await
}

/// The project slug a plan body names, for routing; `None` when the body does not name
/// one as text.
pub fn plan_route(body: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let project = value.get("project")?.as_str()?;
    valid_slug(project).then(|| project.to_owned())
}

enum Op {
    Project,
    Plan,
}

struct ProjectLogic(Op);

fn invalid(path: &str, reason: &str) -> Reject {
    Reject {
        status: 422,
        code: "field_invalid".into(),
        detail: json!({"path": path, "reason": reason}),
    }
}

fn bug(message: &str) -> Reject {
    Reject {
        status: 500,
        code: "internal".into(),
        detail: json!({ "message": message }),
    }
}

/// The body as an object holding no keys but `allowed`.
fn body(request: &WriteRequest, allowed: &[&str]) -> Result<Map<String, Value>, Reject> {
    let Ok(Value::Object(m)) = serde_json::from_slice(&request.body) else {
        return Err(invalid("", "expected a JSON object"));
    };
    if let Some(key) = m.keys().find(|k| !allowed.contains(&k.as_str())) {
        let path = format!("/{}", key.replace('~', "~0").replace('/', "~1"));
        return Err(invalid(&path, "unknown field"));
    }
    Ok(m)
}

/// The text at `key`: `Ok(None)` when absent or null, refused when not a string.
fn text<'a>(body: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, Reject> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(invalid(&format!("/{key}"), "expected text")),
    }
}

fn required<'a>(body: &'a Map<String, Value>, key: &str) -> Result<&'a str, Reject> {
    text(body, key)?.ok_or_else(|| invalid(&format!("/{key}"), "required"))
}

fn slug(body: &Map<String, Value>) -> Result<&str, Reject> {
    let slug = required(body, "slug")?;
    if !valid_slug(slug) {
        return Err(invalid(
            "/slug",
            "expected 1 to 64 lowercase letters, digits and inner hyphens",
        ));
    }
    Ok(slug)
}

fn title<'a>(body: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, Reject> {
    match text(body, key)? {
        Some(t) if !valid_title(t) => Err(invalid(
            &format!("/{key}"),
            "expected 1 to 200 characters without control characters",
        )),
        t => Ok(t.map(str::trim)),
    }
}

impl ProjectLogic {
    fn project(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        let b = body(request, &["slug", "name", "repo"])?;
        let slug = slug(&b)?;
        let name = title(&b, "name")?.unwrap_or(slug);
        let repo = text(&b, "repo")?;
        if repo.is_some_and(|r| !valid_repo(r)) {
            return Err(invalid("/repo", "expected owner/name"));
        }
        let id = snapshot
            .next_project_id
            .ok_or_else(|| bug("no project id read"))?;
        let response = project_json(&ProjectRow {
            id,
            slug: slug.to_owned(),
            name: name.to_owned(),
            repo: repo.map(str::to_owned),
            created_at: snapshot.base.auth.now.clone(),
        });
        Ok(Decision {
            changes: vec![
                Change::InsertProject {
                    id,
                    slug: slug.to_owned(),
                    name: name.to_owned(),
                    repo: repo.map(str::to_owned),
                },
                Change::Event(EventRow {
                    kind: "project".into(),
                    project_id: Some(id),
                    payload: Some(json!({"op": "add", "slug": slug, "name": name, "repo": repo})),
                    ..EventRow::default()
                }),
            ],
            status: 201,
            response,
            claim_hash: None,
        })
    }

    fn plan(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        let b = body(request, &["project", "slug", "title", "workflow"])?;
        let project = required(&b, "project")?;
        if !valid_slug(project) {
            return Err(invalid("/project", "expected a project slug"));
        }
        let auth = &snapshot.base.auth;
        let (Some(project_id), Some(routed)) = (auth.project_id, request.route.project.as_deref())
        else {
            return Err(bug("a plan write without a project route"));
        };
        if routed != project {
            return Err(bug("the plan route does not match the body"));
        }
        let slug = slug(&b)?;
        let title = title(&b, "title")?.ok_or_else(|| invalid("/title", "required"))?;
        let workflow = required(&b, "workflow")?;
        if !Workflow::builtins().iter().any(|w| w.name() == workflow) {
            return Err(invalid("/workflow", "no such workflow"));
        }
        let id = snapshot
            .next_plan_id
            .ok_or_else(|| bug("no plan id read"))?;
        Ok(Decision {
            changes: vec![
                Change::InsertPlan {
                    id,
                    slug: slug.to_owned(),
                    title: title.to_owned(),
                    workflow: workflow.to_owned(),
                },
                Change::Event(EventRow {
                    kind: "plan".into(),
                    project_id: Some(project_id),
                    plan_id: Some(id),
                    payload: Some(json!({
                        "op": "add", "slug": slug, "title": title, "workflow": workflow,
                    })),
                    ..EventRow::default()
                }),
            ],
            status: 201,
            response: plan_json(&PlanRow {
                id,
                project: project.to_owned(),
                slug: slug.to_owned(),
                title: title.to_owned(),
                workflow: workflow.to_owned(),
                status: "active".into(),
                version: 1,
                created_at: auth.now.clone(),
                updated_at: auth.now.clone(),
            }),
            claim_hash: None,
        })
    }
}

impl WriteLogic for ProjectLogic {
    fn plan_reads(&self, _: &Base, _: &WriteRequest) -> ReadPlan {
        ReadPlan {
            next_project_id: matches!(self.0, Op::Project),
            next_plan_id: matches!(self.0, Op::Plan),
            ..ReadPlan::default()
        }
    }

    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        if snapshot.base.auth.scope == Scope::Session {
            return Err(Reject {
                status: 403,
                code: "out_of_scope".into(),
                detail: Value::Null,
            });
        }
        match self.0 {
            Op::Project => self.project(snapshot, request),
            Op::Plan => self.plan(snapshot, request),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_are_lowercase_words_joined_by_hyphens() {
        for good in ["demo", "demo-2", "a", "0x", &"a".repeat(64)] {
            assert!(valid_slug(good), "{good}");
        }
        for bad in ["", "-a", "a-", "Demo", "a_b", "a/b", "a b", &"a".repeat(65)] {
            assert!(!valid_slug(bad), "{bad}");
        }
    }

    #[test]
    fn repos_read_owner_slash_name() {
        assert!(valid_repo("someone/demo"));
        assert!(valid_repo("some-one/demo_2.rs"));
        for bad in [
            "demo", "/demo", "someone/", "a/b/c", "a /b", "a/b\n", "../..", "./x", "a/b?x=1",
            "a/%2e",
        ] {
            assert!(!valid_repo(bad), "{bad:?}");
        }
    }

    #[test]
    fn titles_are_trimmed_text_without_controls() {
        assert!(valid_title(" Demo "));
        assert!(valid_title("Demo\n"));
        assert!(valid_title("計畫，第一版"));
        for bad in [
            "",
            "   ",
            "a\tb",
            "a\u{202e}b",
            "a\u{200b}b",
            &"字".repeat(201),
        ] {
            assert!(!valid_title(bad), "{bad:?}");
        }
        assert!(valid_title(&"字".repeat(200)));
    }
}
