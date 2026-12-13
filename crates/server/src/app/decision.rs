//! A plan's decisions: the listing, adding a decision with no source card (which may
//! supersede another such decision) and editing one. Decisions are never deleted, and a
//! decision a card recorded is managed only by that card's status writes.

use super::card::{reach, readable};
use super::plan::{MAX_LONG_TEXT, check_version, reject, same_text, short_text};
use super::project::{body, bug, invalid};
use super::status::plan_archived;
use super::token::Caller;
use super::write::App;
use crate::store::{
    Base, CardHead, Change, Decision, EventRow, Outcome, PlanDecision, PlanDetail, ReadPlan,
    ReadStore, Reject, Rejection, Scope, Snapshot, StoreError, WriteLogic, WriteRequest,
    WriteStore,
};
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap};

/// Every decision of the plan `plan` of `project`, superseded ones included, by number,
/// when `caller` may read the plan. Scope and missing plans answer as the plan read does.
/// A source card in a plan the caller cannot read shows as `{"hidden": true}`, and one
/// that is no longer in the project as null.
pub async fn list<S: ReadStore>(
    store: &S,
    caller: &Caller,
    project: &str,
    plan: &str,
) -> Result<Result<Value, Rejection>, StoreError> {
    let (set, plan_id) = match reach(store, caller, project, Some(plan)).await? {
        Ok(found) => found,
        Err(r) => return Ok(Err(r)),
    };
    let plan_id = plan_id.ok_or_else(|| StoreError::Internal("a plan without an id".into()))?;
    let rows = store.plan_decisions(plan_id).await?;
    let wanted: Vec<i64> = rows
        .iter()
        .filter_map(|d| d.card)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let project_id = match wanted.is_empty() {
        true => None,
        false => Some(
            store
                .plan_detail(plan_id)
                .await?
                .ok_or_else(|| StoreError::Internal(format!("no plan {plan_id}")))?
                .project_id,
        ),
    };
    let found: HashMap<i64, CardHead> = match project_id {
        Some(p) => store
            .cards_by_ids(p, &wanted)
            .await?
            .into_iter()
            .map(|h| (h.id, h))
            .collect(),
        None => HashMap::new(),
    };
    let readable = readable(caller, project, &set);
    let code = |id: i64| match found.get(&id) {
        Some(t) if readable.as_ref().is_some_and(|p| !p.contains(&t.plan_id)) => {
            json!({"hidden": true})
        }
        Some(t) => Value::from(t.code.clone()),
        None => Value::Null,
    };
    let decisions: Value = rows
        .iter()
        .map(|d| {
            json!({
                "id": d.id,
                "ord": d.ord,
                "title": d.title,
                "body": d.body,
                "decided_at": d.decided_at,
                "ref": d.reference,
                "card": d.card.map(code),
                "reopened": d.reopened,
                "superseded_by": d.superseded_by,
            })
        })
        .collect();
    Ok(Ok(json!({ "decisions": decisions })))
}

/// Adds a decision with no source card to the route's plan (owner): body `{title, body,
/// ref?, ifVersion?}`; see [`AddLogic`]. Answers 201 with its id, number and the plan's
/// new version.
pub async fn add<S: WriteStore>(
    app: &App<S>,
    request: &WriteRequest,
) -> Result<Outcome, StoreError> {
    app.write(request, &AddLogic).await
}

/// Supersedes the decision `id` of the route's plan (owner): body `{title?, body?, ref?,
/// ifVersion}`; see [`SupersedeLogic`]. `None` names no decision. Answers 200 with the id
/// and number of the decision now in force and the plan's version.
pub async fn supersede<S: WriteStore>(
    app: &App<S>,
    request: &WriteRequest,
    id: Option<i64>,
) -> Result<Outcome, StoreError> {
    app.write(request, &SupersedeLogic { id }).await
}

/// Adding a decision. Order: scope, archived plan, body, then the version when sent.
pub struct AddLogic;

/// Superseding a decision: a stored decision never changes, so an edit adds a new
/// decision (the old one's title, body and reference where the body leaves them out)
/// and points the old one at it. Order: scope, archived plan, the decision (404
/// `not_found` when it is not the plan's), body, version (required), then a decision
/// with a source card, or one already superseded, is `decision_locked`. A body that
/// changes nothing adds nothing.
pub struct SupersedeLogic {
    /// The decision's id, from the route.
    pub id: Option<i64>,
}

fn reads(base: &Base) -> ReadPlan {
    // A write refused before the body needs no reads.
    if base.auth.scope == Scope::Session || base.plan_archived {
        return ReadPlan::default();
    }
    ReadPlan {
        plan_edit: true,
        plan_decisions: true,
        ..ReadPlan::default()
    }
}

/// Scope and archived plan, then the stored plan.
fn plan_of(snapshot: &Snapshot) -> Result<&PlanDetail, Reject> {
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
        .ok_or_else(|| bug("a decision write without its plan"))
}

fn title_of(value: Option<&Value>) -> Result<String, Reject> {
    Ok(short_text(value.unwrap_or(&Value::Null), "/title", false)?.unwrap_or_default())
}

/// A decision's body: text that is not blank, of at most [`MAX_LONG_TEXT`] characters,
/// kept as sent.
fn body_of(value: Option<&Value>) -> Result<String, Reject> {
    match value {
        Some(Value::String(s)) if !s.trim().is_empty() && s.chars().count() <= MAX_LONG_TEXT => {
            Ok(s.clone())
        }
        _ => Err(invalid(
            "/body",
            &format!("expected text that is not blank, of at most {MAX_LONG_TEXT} characters"),
        )),
    }
}

fn reference_of(value: Option<&Value>) -> Result<Option<String>, Reject> {
    short_text(value.unwrap_or(&Value::Null), "/ref", true)
}

/// The edited value of `key`: the stored one when absent or equal to it (so stored data
/// round-trips unchecked), else the checked one.
fn edited<T: Clone>(
    b: &Map<String, Value>,
    key: &str,
    stored: &T,
    stored_text: Option<&str>,
    check: impl Fn(Option<&Value>) -> Result<T, Reject>,
) -> Result<T, Reject> {
    match b.get(key) {
        None => Ok(stored.clone()),
        Some(v) if same_text(Some(v), stored_text) => Ok(stored.clone()),
        Some(v) => check(Some(v)),
    }
}

/// The new decision `fields` (title, body, reference) of `plan`, superseding `old`, and
/// its event.
fn added(
    snapshot: &Snapshot,
    plan: &PlanDetail,
    fields: (String, String, Option<String>),
    old: Option<i64>,
) -> Result<Decision, Reject> {
    let (title, body, reference) = fields;
    let id = snapshot
        .next_decision_id
        .ok_or_else(|| bug("no next decision id"))?;
    let ord = snapshot
        .plan_decisions
        .iter()
        .map(|d| d.ord)
        .max()
        .unwrap_or(0)
        + 1;
    let plan_id = plan.row.id;
    let mut payload = json!({"op": "decision_add", "id": id, "ord": ord});
    if let Some(old) = old {
        payload["supersedes"] = json!(old);
    }
    Ok(Decision {
        changes: vec![
            Change::AddDecision {
                id,
                plan_id,
                ord,
                title,
                body,
                reference,
                supersedes: old,
            },
            Change::Event(EventRow {
                kind: "plan".into(),
                project_id: snapshot.base.auth.project_id,
                plan_id: Some(plan_id),
                payload: Some(payload),
                ..EventRow::default()
            }),
        ],
        status: if old.is_some() { 200 } else { 201 },
        response: json!({"id": id, "ord": ord, "version": plan.row.version + 1}),
        claim_hash: None,
    })
}

impl WriteLogic for AddLogic {
    fn plan_reads(&self, base: &Base, _: &WriteRequest) -> ReadPlan {
        reads(base)
    }

    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        let plan = plan_of(snapshot)?;
        let b = body(request, &["title", "body", "ref", "ifVersion"])?;
        let title = title_of(b.get("title"))?;
        let text = body_of(b.get("body"))?;
        let reference = reference_of(b.get("ref"))?;
        check_version(b.get("ifVersion"), plan.row.version, false)?;
        added(snapshot, plan, (title, text, reference), None)
    }
}

impl WriteLogic for SupersedeLogic {
    fn plan_reads(&self, base: &Base, _: &WriteRequest) -> ReadPlan {
        reads(base)
    }

    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        let plan = plan_of(snapshot)?;
        let stored: &PlanDecision = self
            .id
            .and_then(|id| snapshot.plan_decisions.iter().find(|d| d.id == id))
            .ok_or_else(|| reject(404, "not_found", Value::Null))?;
        let b = body(request, &["title", "body", "ref", "ifVersion"])?;
        let title = edited(&b, "title", &stored.title, Some(&stored.title), title_of)?;
        let text = edited(&b, "body", &stored.body, Some(&stored.body), body_of)?;
        let reference = edited(
            &b,
            "ref",
            &stored.reference,
            stored.reference.as_deref(),
            reference_of,
        )?;
        check_version(b.get("ifVersion"), plan.row.version, true)?;
        if stored.card.is_some() {
            return Err(reject(422, "decision_locked", json!({"card": true})));
        }
        if let Some(by) = stored.superseded_by {
            return Err(reject(422, "decision_locked", json!({"superseded_by": by})));
        }
        if title == stored.title && text == stored.body && reference == stored.reference {
            // Nothing changes: no new decision, no version, no event.
            return Ok(Decision {
                changes: vec![],
                status: 200,
                response: json!({"id": stored.id, "ord": stored.ord, "version": plan.row.version}),
                claim_hash: None,
            });
        }
        added(snapshot, plan, (title, text, reference), Some(stored.id))
    }
}
