//! What the writes and listings of a plan's rows (decisions, milestones and
//! findings) share.

use super::card::{reach, readable};
use super::plan::{reject, same_text};
use super::project::{bug, invalid};
use super::status::plan_archived;
use super::token::Caller;
use crate::store::{
    Base, Change, Decision, EventRow, PlanDetail, ReadPlan, ReadStore, Reject, Rejection, Scope,
    Snapshot, StoreError, WriteRequest,
};
use serde_json::{Map, Value, json};

/// The plan `plan` of `project` when `caller` may read it: its id, and how to show a
/// card (`(code, plan)` when it is a card of the project) to that caller. Scope and
/// missing plans answer as the plan read does.
pub(super) async fn reached<S: ReadStore>(
    store: &S,
    caller: &Caller,
    project: &str,
    plan: &str,
) -> Result<Result<(i64, impl Fn(Option<&(String, i64)>) -> Value), Rejection>, StoreError> {
    let (set, plan_id) = match reach(store, caller, project, Some(plan)).await? {
        Ok(found) => found,
        Err(r) => return Ok(Err(r)),
    };
    let plan_id = plan_id.ok_or_else(|| StoreError::Internal("a plan without an id".into()))?;
    let readable = readable(caller, project, &set);
    // A card in a plan the caller cannot read is hidden; one that is no longer a card of
    // the project shows as null.
    let show = move |head: Option<&(String, i64)>| match head {
        Some((_, plan)) if readable.as_ref().is_some_and(|p| !p.contains(plan)) => {
            json!({"hidden": true})
        }
        Some((code, _)) => Value::from(code.clone()),
        None => Value::Null,
    };
    Ok(Ok((plan_id, show)))
}

/// The reads `plan` asks for, unless the write is refused before its body.
pub(super) fn reads(base: &Base, plan: ReadPlan) -> ReadPlan {
    if base.auth.scope == Scope::Session || base.plan_archived {
        return ReadPlan::default();
    }
    plan
}

/// Scope and archived plan, then the stored plan.
pub(super) fn plan_of(snapshot: &Snapshot) -> Result<&PlanDetail, Reject> {
    let base = &snapshot.base;
    if base.auth.scope == Scope::Session {
        return Err(reject(403, "out_of_scope", Value::Null));
    }
    if base.plan_archived {
        return Err(plan_archived());
    }
    snapshot
        .plan
        .as_ref()
        .ok_or_else(|| bug("a plan row write without its plan"))
}

/// 404 `not_found`.
pub(super) fn not_found() -> Reject {
    reject(404, "not_found", Value::Null)
}

/// The edited value of `key`: the stored one when absent or when `same` says the sent
/// value equals it (so stored data round-trips unchecked), else the checked one.
pub(super) fn edited<T: Clone>(
    b: &Map<String, Value>,
    key: &str,
    stored: &T,
    same: impl Fn(&Value) -> bool,
    check: impl Fn(Option<&Value>) -> Result<T, Reject>,
) -> Result<T, Reject> {
    match b.get(key) {
        None => Ok(stored.clone()),
        Some(v) if same(v) => Ok(stored.clone()),
        Some(v) => check(Some(v)),
    }
}

/// Whether a sent value is the stored optional text `stored`.
pub(super) fn same_as(stored: Option<&str>) -> impl Fn(&Value) -> bool + '_ {
    move |v| same_text(Some(v), stored)
}

/// The card codes the body names at `keys`, as a string or a list of at most `max`
/// strings, so the store loads those cards; anything else, a longer list included, is
/// left to the logic to refuse.
pub(super) fn codes_in(request: &WriteRequest, keys: &[&str], max: usize) -> Vec<String> {
    let Ok(Value::Object(b)) = serde_json::from_slice::<Value>(&request.body) else {
        return Vec::new();
    };
    let mut codes = Vec::new();
    for key in keys {
        match b.get(*key) {
            Some(Value::String(code)) => codes.push(code.clone()),
            Some(Value::Array(items)) if items.len() <= max => {
                codes.extend(items.iter().filter_map(Value::as_str).map(str::to_owned))
            }
            _ => {}
        }
    }
    codes
}

/// The id of the card of the project whose code is `value`, loaded through
/// [`codes_in`]; anything else is `field_invalid` at `path`.
pub(super) fn card_of(snapshot: &Snapshot, value: &Value, path: &str) -> Result<i64, Reject> {
    value
        .as_str()
        .and_then(|code| snapshot.cards.iter().find(|c| c.code == code))
        .map(|c| c.id)
        .ok_or_else(|| invalid(path, "expected the code of a card of the project"))
}

/// A write of the plan's rows: `change`, then its plan event with `payload`.
pub(super) fn written(
    snapshot: &Snapshot,
    plan: &PlanDetail,
    change: Change,
    payload: Value,
    status: u16,
    response: Value,
) -> Decision {
    Decision {
        changes: vec![
            change,
            Change::Event(EventRow {
                kind: "plan".into(),
                project_id: snapshot.base.auth.project_id,
                plan_id: Some(plan.row.id),
                payload: Some(payload),
                ..EventRow::default()
            }),
        ],
        status,
        response,
        claim_hash: None,
    }
}

/// A write that changes nothing: no version, no event, only the receipt.
pub(super) fn unchanged(response: Value) -> Decision {
    Decision {
        changes: vec![],
        status: 200,
        response,
        claim_hash: None,
    }
}
