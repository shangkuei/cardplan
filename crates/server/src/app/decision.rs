//! A plan's decisions: the listing, adding a decision with no source card, and
//! superseding one, with an edited copy or with another decision of the plan. Decisions
//! are never deleted, and a decision a card recorded is managed only by that card's
//! status writes.

use super::plan::{MAX_LONG_TEXT, check_version, reject, short_text};
use super::plan_rows::{self, edited, not_found, plan_of, reached, same_as, unchanged, written};
use super::project::{body, bug, invalid};
use super::token::Caller;
use super::write::App;
use crate::store::{
    Base, Change, Decision, Outcome, PlanDecision, PlanDetail, ReadPlan, ReadStore, Reject,
    Rejection, Snapshot, StoreError, WriteLogic, WriteRequest, WriteStore,
};
use serde_json::{Value, json};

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
    let (plan_id, show) = match reached(store, caller, project, plan).await? {
        Ok(found) => found,
        Err(r) => return Ok(Err(r)),
    };
    let decisions: Value = store
        .plan_decisions(plan_id)
        .await?
        .iter()
        .map(|d| {
            json!({
                "id": d.id,
                "ord": d.ord,
                "title": d.title,
                "body": d.body,
                "decided_at": d.decided_at,
                "ref": d.reference,
                "card": d.card.map(|_| show(d.card_head.as_ref())),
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
/// ifVersion}` or `{superseded_by, ifVersion}`; see [`SupersedeLogic`]. `None` names no
/// decision. Answers 200 with the id and number of the decision that now supersedes it
/// (or, for an edit that changes nothing, of the decision itself) and the plan's
/// version.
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
/// and points the old one at it. With `superseded_by`, the old one points at that
/// decision instead: any other decision of the plan whose successors do not lead back
/// to it. Order: scope, archived plan, the decision (404 `not_found` when it is not the
/// plan's), body, version (required), then a decision with a source card, or one
/// already superseded, is `decision_locked`; a link that would make a loop is refused
/// last. A body that changes nothing adds nothing.
pub struct SupersedeLogic {
    /// The decision's id, from the route.
    pub id: Option<i64>,
}

fn reads(base: &Base) -> ReadPlan {
    plan_rows::reads(
        base,
        ReadPlan {
            plan_decisions: true,
            ..ReadPlan::default()
        },
    )
}

pub(super) fn title_of(value: Option<&Value>) -> Result<String, Reject> {
    Ok(short_text(value.unwrap_or(&Value::Null), "/title", false)?.unwrap_or_default())
}

/// A decision's body: text that is not blank, of at most [`MAX_LONG_TEXT`] characters,
/// kept as sent.
pub(super) fn body_of(value: Option<&Value>) -> Result<String, Reject> {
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

pub(super) fn reference_of(value: Option<&Value>) -> Result<Option<String>, Reject> {
    short_text(value.unwrap_or(&Value::Null), "/ref", true)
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
        .flatten()
        .map(|d| d.ord)
        .max()
        .unwrap_or(0)
        + 1;
    let mut payload = json!({"op": "decision_add", "id": id, "ord": ord});
    if let Some(old) = old {
        payload["supersedes"] = json!(old);
    }
    let change = Change::AddDecision {
        id,
        plan_id: plan.row.id,
        ord,
        title,
        body,
        reference,
        supersedes: old,
    };
    let response = json!({"id": id, "ord": ord, "version": plan.row.version + 1});
    Ok(written(
        snapshot,
        plan,
        change,
        payload,
        if old.is_some() { 200 } else { 201 },
        response,
    ))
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
            .and_then(|id| {
                snapshot
                    .plan_decisions
                    .iter()
                    .flatten()
                    .find(|d| d.id == id)
            })
            .ok_or_else(not_found)?;
        let b = body(
            request,
            &["title", "body", "ref", "superseded_by", "ifVersion"],
        )?;
        if let Some(value) = b.get("superseded_by") {
            if let Some(key) = ["body", "ref", "title"]
                .into_iter()
                .find(|k| b.contains_key(*k))
            {
                return Err(invalid(
                    &format!("/{key}"),
                    "cannot be sent with superseded_by",
                ));
            }
            let by = named(snapshot, stored, value)?;
            check_version(b.get("ifVersion"), plan.row.version, true)?;
            locked(stored)?;
            no_loop(snapshot, stored, by)?;
            let change = Change::LinkDecision {
                id: stored.id,
                plan_id: plan.row.id,
                by: by.id,
            };
            let payload = json!({"op": "decision_supersede", "id": stored.id, "by": by.id});
            return Ok(written(
                snapshot,
                plan,
                change,
                payload,
                200,
                json!({"id": by.id, "ord": by.ord, "version": plan.row.version + 1}),
            ));
        }
        let title = edited(
            &b,
            "title",
            &stored.title,
            same_as(Some(&stored.title)),
            title_of,
        )?;
        let text = edited(
            &b,
            "body",
            &stored.body,
            same_as(Some(&stored.body)),
            body_of,
        )?;
        let reference = edited(
            &b,
            "ref",
            &stored.reference,
            same_as(stored.reference.as_deref()),
            reference_of,
        )?;
        check_version(b.get("ifVersion"), plan.row.version, true)?;
        locked(stored)?;
        if title == stored.title && text == stored.body && reference == stored.reference {
            // Nothing changes: no new decision, no version, no event.
            return Ok(unchanged(
                json!({"id": stored.id, "ord": stored.ord, "version": plan.row.version}),
            ));
        }
        added(snapshot, plan, (title, text, reference), Some(stored.id))
    }
}

/// `decision_locked` when `stored` was recorded by a card or is superseded already.
fn locked(stored: &PlanDecision) -> Result<(), Reject> {
    if stored.card.is_some() {
        return Err(reject(422, "decision_locked", json!({"card": true})));
    }
    if let Some(by) = stored.superseded_by {
        return Err(reject(422, "decision_locked", json!({"superseded_by": by})));
    }
    Ok(())
}

/// The decision `value` names to supersede `stored`: the id of another decision of the
/// plan.
fn named<'a>(
    snapshot: &'a Snapshot,
    stored: &PlanDecision,
    value: &Value,
) -> Result<&'a PlanDecision, Reject> {
    value
        .as_i64()
        .and_then(|id| {
            snapshot
                .plan_decisions
                .iter()
                .flatten()
                .find(|d| d.id == id)
        })
        .filter(|d| d.id != stored.id)
        .ok_or_else(|| {
            invalid(
                "/superseded_by",
                "expected the id of another decision of the plan",
            )
        })
}

/// Refuses `by` as the successor of `stored` when `by`'s own chain of successors leads
/// back to `stored`.
fn no_loop(snapshot: &Snapshot, stored: &PlanDecision, by: &PlanDecision) -> Result<(), Reject> {
    let find = |id: i64| {
        snapshot
            .plan_decisions
            .iter()
            .flatten()
            .find(|d| d.id == id)
    };
    // Each step moves to a decision of the plan, so a chain longer than the plan's
    // decisions has a loop of its own; stop there.
    let mut next = by.superseded_by;
    for _ in 0..snapshot.plan_decisions.iter().flatten().count() {
        match next {
            Some(id) if id == stored.id => {
                return Err(invalid(
                    "/superseded_by",
                    "that decision is superseded, through its successors, by this one",
                ));
            }
            Some(id) => next = find(id).and_then(|d| d.superseded_by),
            None => break,
        }
    }
    Ok(())
}
