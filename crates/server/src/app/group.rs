//! Card groups: named groups of a dimension, such as cycles, each with a key, a title, an
//! order and optional dates, open or closed, and open to the projects it lists. A group
//! belongs to no project or plan, so projects share it. The listing, adding one and
//! editing one; groups are never deleted, and the dimension and key a group was added with
//! stay, since cards name a group by them. The core gives no dimension a meaning.

use super::plan::{
    MAX_NOTE, check_version_of, long_text, reject, same_text, short_text, valid_key,
};
use super::plan_rows::{edited, not_found, same_as, unchanged};
use super::project::{body, bug, invalid};
use super::token::Caller;
use super::write::App;
use crate::store::{
    Base, CardGroup, Change, Decision, EventRow, Outcome, ReadPlan, ReadStore, Reject, Rejection,
    Scope, Snapshot, StoreError, Target, WriteLogic, WriteRequest, WriteStore,
};
use cardplan_core::import::time::normalize;
use serde_json::{Map, Value, json};

/// The most characters a dimension may hold.
const MAX_DIMENSION: usize = 32;

/// The highest order a group may have.
const MAX_ORDER: i64 = 1_000_000_000;

/// The most projects a group may be open to.
const MAX_PROJECTS: usize = 200;

/// The keys a group write takes.
const KEYS: [&str; 10] = [
    "dimension",
    "key",
    "title",
    "body",
    "order",
    "starts_on",
    "ends_on",
    "closed",
    "projects",
    "ifVersion",
];

/// The groups open to a project `caller` may read, or every group for an owner, by
/// dimension, order and id; those of one `dimension` and those open to one `project` when
/// given. A group lists only the projects the caller may read. A named project answers as
/// a project's plan listing does.
pub async fn list<S: ReadStore>(
    store: &S,
    caller: &Caller,
    dimension: Option<&str>,
    project: Option<&str>,
) -> Result<Result<Value, Rejection>, StoreError> {
    if dimension.is_some_and(|d| !valid_dimension(d)) {
        return Ok(Err(Rejection::Logic(invalid("?dimension", DIMENSION))));
    }
    if let Some(slug) = project
        && let Err(r) = super::project::plans(store, caller, Some(slug)).await?
    {
        return Ok(Err(r));
    }
    let mut groups = store.groups().await?;
    for g in &mut groups {
        g.projects
            .retain(|(_, slug)| caller.read_scope(slug).is_some());
    }
    let groups: Value = groups
        .iter()
        .filter(|g| caller.scope == Scope::Owner || !g.projects.is_empty())
        .filter(|g| dimension.is_none_or(|d| g.dimension == d))
        .filter(|g| project.is_none_or(|p| g.projects.iter().any(|(_, slug)| slug == p)))
        .map(shown)
        .collect();
    Ok(Ok(json!({ "groups": groups })))
}

/// A group as clients see it.
fn shown(g: &CardGroup) -> Value {
    json!({
        "id": g.id,
        "dimension": g.dimension,
        "key": g.key,
        "title": g.title,
        "body": g.body,
        "order": g.ord,
        "starts_on": g.starts_on,
        "ends_on": g.ends_on,
        "closed": g.closed_at.is_some(),
        "closed_at": g.closed_at,
        "projects": g.projects.iter().map(|(_, slug)| slug).collect::<Vec<_>>(),
        "version": g.version,
    })
}

/// Adds a group (owner): body `{dimension, key, title, projects, body?, order?,
/// starts_on?, ends_on?, closed?}`; see [`AddLogic`]. Answers 201 with its id and version.
pub async fn add<S: WriteStore>(
    app: &App<S>,
    request: &WriteRequest,
) -> Result<Outcome, StoreError> {
    app.write(request, &AddLogic).await
}

/// Edits the group `id` (owner): body `{title?, body?, order?, starts_on?, ends_on?,
/// closed?, projects?, ifVersion}`; see [`EditLogic`]. `None` names no group. Answers 200
/// with the group's version.
pub async fn edit<S: WriteStore>(
    app: &App<S>,
    request: &WriteRequest,
    id: Option<i64>,
) -> Result<Outcome, StoreError> {
    app.write(request, &EditLogic { id }).await
}

/// Adding a group. Order: scope, then body. A key the dimension already has answers 409
/// `conflict` (`group_key_taken`).
pub struct AddLogic;

/// Editing a group. Order: scope, the group (404 `not_found`), body, then
/// `ifVersion.group` (required), then that the end is not before the start. `projects`
/// replaces the whole list. A body that changes nothing changes nothing.
pub struct EditLogic {
    /// The group's id, from the route.
    pub id: Option<i64>,
}

/// The groups and the projects the body names; nothing for a write refused before its
/// body.
fn reads(base: &Base, request: &WriteRequest) -> ReadPlan {
    if base.auth.scope == Scope::Session {
        return ReadPlan::default();
    }
    let slugs = match serde_json::from_slice(&request.body) {
        Ok(Value::Object(b)) => match b.get("projects") {
            Some(Value::Array(items)) if items.len() <= MAX_PROJECTS => {
                items.iter().filter_map(|v| v.as_str().map(whole)).collect()
            }
            _ => vec![],
        },
        _ => vec![],
    };
    ReadPlan {
        groups: true,
        targets: slugs,
        ..ReadPlan::default()
    }
}

fn whole(slug: &str) -> Target {
    Target {
        project: slug.to_owned(),
        plan: None,
    }
}

fn owner_only(snapshot: &Snapshot) -> Result<(), Reject> {
    match snapshot.base.auth.scope {
        Scope::Session => Err(reject(403, "out_of_scope", Value::Null)),
        Scope::Owner | Scope::Web => Ok(()),
    }
}

/// What a dimension looks like, for the refusals.
const DIMENSION: &str =
    "expected a lowercase letter, then up to 31 lowercase letters, digits or underscores";

fn valid_dimension(text: &str) -> bool {
    text.len() <= MAX_DIMENSION
        && text.starts_with(|c: char| c.is_ascii_lowercase())
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn dimension_of(value: Option<&Value>) -> Result<String, Reject> {
    match value.and_then(Value::as_str) {
        Some(d) if valid_dimension(d) => Ok(d.to_owned()),
        _ => Err(invalid("/dimension", DIMENSION)),
    }
}

fn key_of(value: Option<&Value>) -> Result<String, Reject> {
    match value.and_then(Value::as_str) {
        Some(k) if valid_key(k) => Ok(k.to_owned()),
        _ => Err(invalid(
            "/key",
            "expected 1 to 64 characters that show, without spaces",
        )),
    }
}

fn title_of(value: Option<&Value>) -> Result<String, Reject> {
    Ok(short_text(value.unwrap_or(&Value::Null), "/title", false)?.unwrap_or_default())
}

fn body_of(value: Option<&Value>) -> Result<Option<String>, Reject> {
    long_text(value.unwrap_or(&Value::Null), "/body", MAX_NOTE)
}

fn order_of(value: Option<&Value>) -> Result<i64, Reject> {
    value
        .and_then(Value::as_i64)
        .filter(|n| (1..=MAX_ORDER).contains(n))
        .ok_or_else(|| {
            invalid(
                "/order",
                &format!("expected a whole number from 1 to {MAX_ORDER}"),
            )
        })
}

/// A calendar date `YYYY-MM-DD`, or null.
fn date_of(value: Option<&Value>, path: &str) -> Result<Option<String>, Reject> {
    match value {
        None | Some(Value::Null) => Ok(None),
        // Ten characters that make a valid time with a time of day are a calendar date.
        Some(Value::String(d))
            if d.len() == 10 && normalize(&format!("{d}T00:00:00Z")).is_some() =>
        {
            Ok(Some(d.clone()))
        }
        _ => Err(invalid(path, "expected a date as YYYY-MM-DD, or null")),
    }
}

/// When the group was closed, as `closed` leaves it: `now` for one it closes.
fn closed_of(
    value: Option<&Value>,
    stored: Option<&String>,
    now: &str,
) -> Result<Option<String>, Reject> {
    match value {
        None => Ok(stored.cloned()),
        Some(Value::Bool(false)) => Ok(None),
        Some(Value::Bool(true)) => Ok(Some(stored.map_or(now, String::as_str).to_owned())),
        Some(_) => Err(invalid("/closed", "expected true or false")),
    }
}

/// `key` when sent must be the stored text.
fn kept(b: &Map<String, Value>, key: &str, stored: &str) -> Result<String, Reject> {
    match b.get(key) {
        Some(v) if !same_text(Some(v), Some(stored)) => Err(invalid(
            &format!("/{key}"),
            "a group keeps the one it was added with",
        )),
        _ => Ok(stored.to_owned()),
    }
}

/// The projects a group is open to, one or more, by slug: `(id, slug)`.
fn projects_of(snapshot: &Snapshot, value: Option<&Value>) -> Result<Vec<(i64, String)>, Reject> {
    let items = match value {
        Some(Value::Array(items)) if (1..=MAX_PROJECTS).contains(&items.len()) => items,
        _ => {
            return Err(invalid(
                "/projects",
                &format!("expected a list of 1 to {MAX_PROJECTS} project slugs"),
            ));
        }
    };
    let mut projects = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let path = format!("/projects/{i}");
        let found = item.as_str().and_then(|slug| {
            let found = snapshot.targets.iter().find(|r| r.target.project == slug)?;
            Some((found.project_id?, slug.to_owned()))
        });
        let Some(project) = found else {
            return Err(invalid(&path, "expected the slug of a project"));
        };
        if projects.contains(&project) {
            return Err(invalid(&path, "given twice"));
        }
        projects.push(project);
    }
    // A set, kept by slug as the store lists it.
    projects.sort_by(|a, b| a.1.cmp(&b.1));
    Ok(projects)
}

/// The group's fields as `b` leaves them, from `stored` where it leaves them out. A new
/// group without an order goes after the last of its dimension in the store.
fn fields(
    snapshot: &Snapshot,
    b: &Map<String, Value>,
    stored: Option<&CardGroup>,
) -> Result<CardGroup, Reject> {
    let now = &snapshot.base.auth.now;
    let group = if let Some(stored) = stored {
        let (starts, ends) = (stored.starts_on.as_deref(), stored.ends_on.as_deref());
        CardGroup {
            id: stored.id,
            dimension: kept(b, "dimension", &stored.dimension)?,
            key: kept(b, "key", &stored.key)?,
            title: edited(
                b,
                "title",
                &stored.title,
                same_as(Some(&stored.title)),
                title_of,
            )?,
            body: edited(
                b,
                "body",
                &stored.body,
                same_as(stored.body.as_deref()),
                body_of,
            )?,
            ord: edited(b, "order", &stored.ord, |v| *v == stored.ord, order_of)?,
            starts_on: edited(b, "starts_on", &stored.starts_on, same_as(starts), |v| {
                date_of(v, "/starts_on")
            })?,
            ends_on: edited(b, "ends_on", &stored.ends_on, same_as(ends), |v| {
                date_of(v, "/ends_on")
            })?,
            closed_at: closed_of(b.get("closed"), stored.closed_at.as_ref(), now)?,
            projects: match b.get("projects") {
                None => stored.projects.clone(),
                sent => projects_of(snapshot, sent)?,
            },
            version: stored.version + 1,
        }
    } else {
        let dimension = dimension_of(b.get("dimension"))?;
        CardGroup {
            id: 0,
            key: key_of(b.get("key"))?,
            title: title_of(b.get("title"))?,
            body: body_of(b.get("body"))?,
            ord: match b.get("order") {
                Some(v) => order_of(Some(v))?,
                None => snapshot
                    .groups
                    .iter()
                    .filter(|g| g.dimension == dimension)
                    .map(|g| g.ord)
                    .max()
                    .map_or(1, |last| (last + 1).clamp(1, MAX_ORDER)),
            },
            starts_on: date_of(b.get("starts_on"), "/starts_on")?,
            ends_on: date_of(b.get("ends_on"), "/ends_on")?,
            closed_at: closed_of(b.get("closed"), None, now)?,
            projects: projects_of(snapshot, b.get("projects"))?,
            version: 1,
            dimension,
        }
    };
    Ok(group)
}

/// Refuses an end before the start. An edit may send only one of the two, so this comes
/// after the version check: against a changed group, the stale version is the answer.
fn check_dates(group: &CardGroup) -> Result<(), Reject> {
    // Dates of this form compare as text.
    match (&group.starts_on, &group.ends_on) {
        (Some(from), Some(to)) if to < from => {
            Err(invalid("/ends_on", "expected a date not before starts_on"))
        }
        _ => Ok(()),
    }
}

/// A write of the group: `change`, then its event, which belongs to no project.
fn written(change: Change, payload: Value, status: u16, response: Value) -> Decision {
    Decision {
        changes: vec![
            change,
            Change::Event(EventRow {
                kind: "group".into(),
                payload: Some(payload),
                ..EventRow::default()
            }),
        ],
        status,
        response,
        claim_hash: None,
    }
}

impl WriteLogic for AddLogic {
    fn plan_reads(&self, base: &Base, request: &WriteRequest) -> ReadPlan {
        reads(base, request)
    }

    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        owner_only(snapshot)?;
        let b = body(request, &KEYS[..KEYS.len() - 1])?;
        let mut group = fields(snapshot, &b, None)?;
        check_dates(&group)?;
        group.id = snapshot
            .next_group_id
            .ok_or_else(|| bug("no next group id"))?;
        let payload = json!({
            "op": "add", "id": group.id, "dimension": group.dimension, "key": group.key,
        });
        let response = json!({"id": group.id, "version": group.version});
        let change = Change::PutGroup {
            insert: true,
            projects: true,
            group,
        };
        Ok(written(change, payload, 201, response))
    }
}

impl WriteLogic for EditLogic {
    fn plan_reads(&self, base: &Base, request: &WriteRequest) -> ReadPlan {
        reads(base, request)
    }

    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        owner_only(snapshot)?;
        let stored = self
            .id
            .and_then(|id| snapshot.groups.iter().find(|g| g.id == id))
            .ok_or_else(not_found)?;
        let b = body(request, &KEYS)?;
        let group = fields(snapshot, &b, Some(stored))?;
        check_version_of("group", b.get("ifVersion"), stored.version, true)?;
        check_dates(&group)?;
        let changed: Vec<&str> = [
            ("body", group.body != stored.body),
            ("closed", group.closed_at != stored.closed_at),
            ("ends_on", group.ends_on != stored.ends_on),
            ("order", group.ord != stored.ord),
            ("projects", group.projects != stored.projects),
            ("starts_on", group.starts_on != stored.starts_on),
            ("title", group.title != stored.title),
        ]
        .into_iter()
        .filter_map(|(key, differs)| differs.then_some(key))
        .collect();
        if changed.is_empty() {
            return Ok(unchanged(json!({ "version": stored.version })));
        }
        let payload = json!({
            "op": "edit", "id": group.id, "dimension": group.dimension, "key": group.key,
            "changed": changed,
        });
        let response = json!({ "version": group.version });
        let change = Change::PutGroup {
            insert: false,
            projects: changed.contains(&"projects"),
            group,
        };
        Ok(written(change, payload, 200, response))
    }
}
