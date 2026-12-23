//! A plan's milestones: gates that are not cards, each with a code, a title, an
//! optional description and lane, and the cards it waits on. The listing, adding one and
//! editing one; milestones are never deleted.

use super::plan::{MAX_NOTE, check_version, long_text, short_text};
use super::plan_rows::{
    self, card_of, codes_in, edited, not_found, plan_of, reached, same_as, unchanged, written,
};
use super::project::{body, bug, invalid};
use super::token::Caller;
use super::write::App;
use crate::store::{
    Base, Change, Decision, Outcome, PlanMilestone, ReadPlan, ReadStore, Reject, Rejection,
    Snapshot, StoreError, WriteLogic, WriteRequest, WriteStore,
};
use cardplan_core::card::valid_code;
use serde_json::{Map, Value, json};

/// The most cards a milestone may wait on.
const MAX_DEPS: usize = 200;

/// The keys a milestone write takes.
const KEYS: [&str; 6] = ["code", "title", "body", "lane", "deps", "ifVersion"];

/// Every milestone of the plan `plan` of `project`, in the order they were added, when
/// `caller` may read the plan. Scope and missing plans answer as the plan read does; a
/// card in a plan the caller cannot read shows as `{"hidden": true}`.
pub async fn list<S: ReadStore>(
    store: &S,
    caller: &Caller,
    project: &str,
    plan: &str,
) -> Result<Result<Value, Rejection>, StoreError> {
    let (plan_id, show) = match reached(store, caller, project, plan).await? {
        Ok(found) => found,
        Err(r) => return Ok(Err(r)),
    };
    let milestones: Value = store
        .plan_milestones(plan_id)
        .await?
        .iter()
        .map(|m| {
            json!({
                "id": m.id,
                "code": m.code,
                "title": m.title,
                "body": m.body,
                "lane": m.lane,
                "deps": m.deps.iter().map(|(_, head)| show(head.as_ref())).collect::<Value>(),
            })
        })
        .collect();
    Ok(Ok(json!({ "milestones": milestones })))
}

/// Adds a milestone to the route's plan (owner): body `{code, title, body?, lane?,
/// deps?, ifVersion?}`; see [`AddLogic`]. Answers 201 with its id and the plan's new
/// version.
pub async fn add<S: WriteStore>(
    app: &App<S>,
    request: &WriteRequest,
) -> Result<Outcome, StoreError> {
    app.write(request, &AddLogic).await
}

/// Edits the milestone `id` of the route's plan (owner): body `{code?, title?, body?,
/// lane?, deps?, ifVersion}`; see [`EditLogic`]. `None` names no milestone. Answers 200
/// with the plan's version.
pub async fn edit<S: WriteStore>(
    app: &App<S>,
    request: &WriteRequest,
    id: Option<i64>,
) -> Result<Outcome, StoreError> {
    app.write(request, &EditLogic { id }).await
}

/// Adding a milestone. Order: scope, archived plan, body, then the version when sent. A
/// code the plan already uses answers 409 `conflict` (`milestone_code_taken`).
pub struct AddLogic;

/// Editing a milestone. Order: scope, archived plan, the milestone (404 `not_found` when
/// it is not the plan's), body, then the version (required). `deps` replaces the whole
/// list. A body that changes nothing changes nothing.
pub struct EditLogic {
    /// The milestone's id, from the route.
    pub id: Option<i64>,
}

fn reads(base: &Base, request: &WriteRequest) -> ReadPlan {
    plan_rows::reads(
        base,
        ReadPlan {
            plan_milestones: true,
            plan_settings: true,
            codes: codes_in(request, &["deps"], MAX_DEPS),
            ..ReadPlan::default()
        },
    )
}

pub(super) fn code_of(value: Option<&Value>) -> Result<String, Reject> {
    match value.and_then(Value::as_str) {
        Some(code) if valid_code(code) => Ok(code.to_owned()),
        _ => Err(invalid(
            "/code",
            "expected an uppercase letter, then up to 15 uppercase letters or digits",
        )),
    }
}

fn title_of(value: Option<&Value>) -> Result<String, Reject> {
    Ok(short_text(value.unwrap_or(&Value::Null), "/title", false)?.unwrap_or_default())
}

fn body_of(value: Option<&Value>) -> Result<Option<String>, Reject> {
    long_text(value.unwrap_or(&Value::Null), "/body", MAX_NOTE)
}

/// A lane key of the plan, or null.
fn lane_of(snapshot: &Snapshot, value: Option<&Value>) -> Result<Option<String>, Reject> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(key)) if snapshot.lanes.contains(key) => Ok(Some(key.clone())),
        _ => Err(invalid("/lane", "expected a lane key of the plan, or null")),
    }
}

/// Codes of cards of the project, each once; a set, kept by card id as the plan read
/// shows it.
fn deps_of(snapshot: &Snapshot, value: Option<&Value>) -> Result<Vec<i64>, Reject> {
    let items = match value {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(items)) if items.len() <= MAX_DEPS => items,
        _ => {
            return Err(invalid(
                "/deps",
                &format!("expected a list of at most {MAX_DEPS} card codes"),
            ));
        }
    };
    let mut deps = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let path = format!("/deps/{i}");
        let id = card_of(snapshot, item, &path)?;
        if deps.contains(&id) {
            return Err(invalid(&path, "given twice"));
        }
        deps.push(id);
    }
    deps.sort_unstable();
    Ok(deps)
}

/// The milestone's fields as `b` leaves them, from `stored` where it leaves them out.
pub(super) fn fields(
    snapshot: &Snapshot,
    b: &Map<String, Value>,
    stored: Option<&PlanMilestone>,
) -> Result<PlanMilestone, Reject> {
    let Some(stored) = stored else {
        return Ok(PlanMilestone {
            id: 0,
            code: code_of(b.get("code"))?,
            title: title_of(b.get("title"))?,
            body: body_of(b.get("body"))?,
            lane: lane_of(snapshot, b.get("lane"))?,
            deps: deps_of(snapshot, b.get("deps"))?
                .into_iter()
                .map(|id| (id, None))
                .collect(),
        });
    };
    let deps: Vec<i64> = stored.deps.iter().map(|(id, _)| *id).collect();
    // The stored set sent back as listed is no change, as long as every card in it is
    // still a card of the project (one that is not lists as null and cannot be sent).
    let stored_codes: Option<Vec<Value>> = stored
        .deps
        .iter()
        .map(|(_, head)| head.as_ref().map(|(code, _)| Value::from(code.clone())))
        .collect();
    let same_deps = |v: &Value| {
        stored_codes
            .as_ref()
            .is_some_and(|c| v.as_array() == Some(c))
    };
    Ok(PlanMilestone {
        id: stored.id,
        code: edited(
            b,
            "code",
            &stored.code,
            same_as(Some(&stored.code)),
            code_of,
        )?,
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
        lane: edited(
            b,
            "lane",
            &stored.lane,
            same_as(stored.lane.as_deref()),
            |v| lane_of(snapshot, v),
        )?,
        deps: edited(b, "deps", &deps, same_deps, |v| deps_of(snapshot, v))?
            .into_iter()
            .map(|id| (id, None))
            .collect(),
    })
}

/// The change for `m`; `deps` replaces the stored cards only when set.
pub(super) fn put(insert: bool, plan_id: i64, m: PlanMilestone, deps: bool) -> Change {
    Change::PutMilestone {
        insert,
        id: m.id,
        plan_id,
        code: m.code,
        title: m.title,
        body: m.body,
        lane: m.lane,
        deps: deps.then(|| m.deps.into_iter().map(|(id, _)| id).collect()),
    }
}

impl WriteLogic for AddLogic {
    fn plan_reads(&self, base: &Base, request: &WriteRequest) -> ReadPlan {
        reads(base, request)
    }

    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        let plan = plan_of(snapshot)?;
        let b = body(request, &KEYS)?;
        let mut m = fields(snapshot, &b, None)?;
        check_version(b.get("ifVersion"), plan.row.version, false)?;
        m.id = snapshot
            .next_milestone_id
            .ok_or_else(|| bug("no next milestone id"))?;
        let payload = json!({"op": "milestone_add", "id": m.id, "code": m.code});
        let response = json!({"id": m.id, "version": plan.row.version + 1});
        Ok(written(
            snapshot,
            plan,
            put(true, plan.row.id, m, true),
            payload,
            201,
            response,
        ))
    }
}

impl WriteLogic for EditLogic {
    fn plan_reads(&self, base: &Base, request: &WriteRequest) -> ReadPlan {
        reads(base, request)
    }

    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        let plan = plan_of(snapshot)?;
        let stored = self
            .id
            .and_then(|id| snapshot.plan_milestones.iter().find(|m| m.id == id))
            .ok_or_else(not_found)?;
        let b = body(request, &KEYS)?;
        let m = fields(snapshot, &b, Some(stored))?;
        check_version(b.get("ifVersion"), plan.row.version, true)?;
        let ids = |m: &PlanMilestone| m.deps.iter().map(|(id, _)| *id).collect::<Vec<_>>();
        let mut changed = Vec::new();
        for (key, differs) in [
            ("body", m.body != stored.body),
            ("code", m.code != stored.code),
            ("deps", ids(&m) != ids(stored)),
            ("lane", m.lane != stored.lane),
            ("title", m.title != stored.title),
        ] {
            if differs {
                changed.push(key);
            }
        }
        if changed.is_empty() {
            return Ok(unchanged(json!({ "version": plan.row.version })));
        }
        let payload = json!({"op": "milestone_edit", "id": m.id, "changed": changed});
        let response = json!({ "version": plan.row.version + 1 });
        let deps = changed.contains(&"deps");
        Ok(written(
            snapshot,
            plan,
            put(false, plan.row.id, m, deps),
            payload,
            200,
            response,
        ))
    }
}
