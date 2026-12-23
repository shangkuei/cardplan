//! Projects and plans: adding them, and listing what a caller may read.

use super::plan::workflows_setting;
use super::token::{Caller, ReadScope};
use super::write::App;
use crate::store::{
    Base, Change, Decision, EventRow, Outcome, PlanRow, ProjectRow, ReadPlan, ReadStore, Reject,
    Rejection, Scope, Snapshot, StoreError, WriteLogic, WriteRequest, WriteStore,
};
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

/// Characters that show nothing on their own: every default-ignorable code point
/// (soft hyphen, joiners and selectors in other scripts, directional marks and
/// overrides, zero-width spaces, invisible operators, Hangul fillers, shorthand and
/// musical formatting controls, the byte order mark, the tag block) and the other
/// format characters that hide or reshape text (prepended number signs, line and
/// paragraph separators, annotations). The zero width joiner and non-joiner, the
/// variation selectors and the emoji tag characters are left out here: [`valid_title`]
/// accepts them only where they belong.
pub(super) fn ignorable(c: char) -> bool {
    matches!(c,
        '\u{00ad}' | '\u{034f}' | '\u{0600}'..='\u{0605}' | '\u{061c}' | '\u{06dd}'
        | '\u{070f}' | '\u{0890}' | '\u{0891}' | '\u{08e2}' | '\u{115f}' | '\u{1160}'
        | '\u{17b4}' | '\u{17b5}' | '\u{180e}' | '\u{200b}' | '\u{200e}'
        | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}'
        | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}' | '\u{110bd}' | '\u{110cd}'
        | '\u{13430}'..='\u{1343f}' | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}'
        | '\u{e0000}'..='\u{e001f}' | '\u{e0080}'..='\u{e00ff}' | '\u{e01f0}'..='\u{e0fff}')
}

pub(super) const ZWNJ: char = '\u{200c}';
pub(super) const ZWJ: char = '\u{200d}';
/// The blank Braille pattern: a symbol that shows as blank.
pub(super) const BLANK: char = '\u{2800}';

pub(super) fn variation_selector(c: char) -> bool {
    matches!(c, '\u{180b}'..='\u{180d}' | '\u{180f}' | '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}')
}

/// The black flag that starts an emoji tag sequence, the tag characters such a
/// sequence may hold (digits and lowercase letters, at most [`MAX_TAGS`]) and the
/// cancel tag that ends it.
const TAG_BASE: char = '\u{1f3f4}';
const CANCEL_TAG: char = '\u{e007f}';
const MAX_TAGS: usize = 7;

pub(super) fn tag(c: char) -> bool {
    matches!(c, '\u{e0020}'..='\u{e007f}')
}

fn sequence_tag(c: char) -> bool {
    matches!(c, '\u{e0030}'..='\u{e0039}' | '\u{e0061}'..='\u{e007a}')
}

/// Characters an emoji zero width joiner sequence joins: pictographs and the emoji
/// modifiers.
fn pictographic(c: char) -> bool {
    matches!(c,
        '\u{00a9}' | '\u{00ae}' | '\u{203c}' | '\u{2049}' | '\u{2122}' | '\u{2139}'
        | '\u{2194}'..='\u{21aa}' | '\u{231a}'..='\u{23ff}' | '\u{24c2}'
        | '\u{25aa}'..='\u{27bf}' | '\u{2934}' | '\u{2935}' | '\u{2b05}'..='\u{2b55}'
        | '\u{3030}' | '\u{303d}' | '\u{3297}' | '\u{3299}' | '\u{1f000}'..='\u{1faff}')
}

/// A character a joiner or selector may follow: one that shows on its own.
fn visible(c: char) -> bool {
    !c.is_whitespace()
        && !c.is_control()
        && !ignorable(c)
        && !tag(c)
        && !variation_selector(c)
        && !matches!(c, ZWJ | ZWNJ)
}

/// Where a script uses a zero width joiner or non-joiner inside a word (as Persian,
/// Indic and Sinhala text does): between two non-ASCII characters that show.
fn in_word(prev: Option<char>, next: Option<char>) -> bool {
    let shown = |c: char| !c.is_ascii() && visible(c);
    prev.is_some_and(shown) && next.is_some_and(shown)
}

/// Text of at most [`MAX_TITLE_CHARS`] characters after trimming that hides nothing: no
/// control or [`ignorable`] characters; variation selectors only right after a
/// [`visible`] character; the zero width joiner and non-joiner only [`in_word`], and the
/// joiner also between two pictographs (an emoji sequence, selectors allowed before
/// it); tag characters only in a
/// whole emoji tag sequence (the black flag, one to [`MAX_TAGS`] sequence tags, then the
/// cancel tag); and at least one [`visible`] character other than the blank Braille
/// pattern.
pub(super) fn valid_title(text: &str) -> bool {
    let chars: Vec<char> = text.trim().chars().take(MAX_TITLE_CHARS + 1).collect();
    if chars.len() > MAX_TITLE_CHARS {
        return false;
    }
    // The number of tags read so far while inside an emoji tag sequence.
    let mut tags: Option<usize> = None;
    let mut shows = false;
    for (i, &c) in chars.iter().enumerate() {
        let prev = i.checked_sub(1).map(|j| chars[j]);
        let next = chars.get(i + 1).copied();
        if let Some(n) = tags {
            tags = match c {
                CANCEL_TAG if n > 0 => None,
                c if sequence_tag(c) && n < MAX_TAGS => Some(n + 1),
                _ => return false,
            };
            continue;
        }
        let ok = match c {
            ZWJ | ZWNJ if in_word(prev, next) => true,
            ZWJ => {
                let base = chars[..i].iter().rev().find(|&&p| !variation_selector(p));
                base.is_some_and(|&p| pictographic(p)) && next.is_some_and(pictographic)
            }
            ZWNJ => false,
            c if variation_selector(c) => prev.is_some_and(visible),
            c if tag(c) => false,
            c => !c.is_control() && !ignorable(c),
        };
        if !ok {
            return false;
        }
        if c == TAG_BASE && next.is_some_and(tag) {
            tags = Some(0);
        }
        shows |= visible(c) && c != BLANK;
    }
    tags.is_none() && shows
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
        "workflows": row.workflows,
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

/// Adds a plan to the route's project: body `{project, slug, title, workflows}`, where
/// `project` is the route's project and `workflows` names a built-in workflow by type, with
/// `default` for the others. Owners only. Answers 201 with the plan.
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

pub(super) fn invalid(path: &str, reason: &str) -> Reject {
    Reject {
        status: 422,
        code: "field_invalid".into(),
        detail: json!({"path": path, "reason": reason}),
    }
}

pub(super) fn bug(message: &str) -> Reject {
    Reject {
        status: 500,
        code: "internal".into(),
        detail: json!({ "message": message }),
    }
}

/// The body as an object holding no keys but `allowed`.
pub(super) fn body(request: &WriteRequest, allowed: &[&str]) -> Result<Map<String, Value>, Reject> {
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

pub(super) fn required<'a>(body: &'a Map<String, Value>, key: &str) -> Result<&'a str, Reject> {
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
            "expected 1 to 200 characters that show and hide nothing",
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
        let b = body(request, &["project", "slug", "title", "workflows"])?;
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
        let workflows = b.get("workflows");
        let workflows = workflows.ok_or_else(|| invalid("/workflows", "required"))?;
        let workflows =
            workflows_setting(workflows, "/workflows", None, &snapshot.project_workflows)?;
        let id = snapshot
            .next_plan_id
            .ok_or_else(|| bug("no plan id read"))?;
        Ok(Decision {
            changes: vec![
                Change::InsertPlan {
                    id,
                    slug: slug.to_owned(),
                    title: title.to_owned(),
                    workflows: workflows.clone(),
                },
                Change::Event(EventRow {
                    kind: "plan".into(),
                    project_id: Some(project_id),
                    plan_id: Some(id),
                    payload: Some(json!({
                        "op": "add", "slug": slug, "title": title, "workflows": workflows,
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
                workflows,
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
            project_workflows: matches!(self.0, Op::Plan),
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
        assert!(valid_title("🚀"));
        assert!(valid_title("★ ★"));
        assert!(valid_title("❤\u{fe0f}"));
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

    #[test]
    fn titles_hide_nothing_in_format_characters() {
        for good in [
            // Emoji joined, varied and toned; a subdivision flag.
            "👨\u{200d}👩\u{200d}👧",
            "👩\u{1f3fd}\u{200d}⚕\u{fe0f}",
            "❤\u{fe0f}\u{200d}🔥 Demo",
            "🏴\u{e0067}\u{e0062}\u{e0073}\u{e0063}\u{e0074}\u{e007f}",
            // Persian and Devanagari non-joiners.
            "می\u{200c}خواهم",
            "क्\u{200c}ष",
            "ශ්\u{200d}රී ලංකා",
            "র\u{200d}\u{09cd}যাব",
            "ᠮᠣᠩᠭᠣᠯ\u{180b}",
        ] {
            assert!(valid_title(good), "{good:?}");
        }
        for bad in [
            // Joiners outside emoji or between ASCII letters, doubled or at an end.
            "De\u{200d}mo",
            "De\u{200c}mo",
            "a\u{200c}\u{200c}b",
            "👨\u{200d}\u{200d}👩",
            "👨\u{200d}",
            "\u{200d}👨",
            // Selectors after a joiner or doubled; Mongolian selectors; Khmer vowels.
            "👨\u{200d}\u{fe0f}",
            "a\u{fe0f}\u{fe0f}",
            "\u{180b}Release",
            "a\u{180b}\u{180f}",
            "Release\u{180e}",
            "Release\u{17b4}",
            // Tags outside a closed, short sequence of digits and lowercase letters.
            "🏴\u{e0069}\u{e0067}\u{e006e} Demo",
            "🏴\u{e0067}\u{e0062}",
            "a\u{e0041}b",
            "🏴\u{e0047}\u{e0042}\u{e007f}",
            "🏴\u{e0061}\u{e0062}\u{e0063}\u{e0064}\u{e0065}\u{e0066}\u{e0067}\u{e0068}\u{e007f}",
            // Other default-ignorable and blank characters.
            "\u{3164}",
            "\u{2800}",
            "a\u{fff0}b",
            "a\u{e0100}\u{e0100}",
        ] {
            assert!(!valid_title(bad), "{bad:?}");
        }
    }
}
