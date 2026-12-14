//! A plan's findings (test results): what was tested, the result (`pass`, `fail` or
//! `new`), what the owner wrote about it and the card it belongs to. The listing, adding
//! one and editing one; findings are never deleted.

use super::plan::{MAX_LONG_TEXT, check_version, long_text, short_text};
use super::plan_rows::{
    self, card_of, codes_in, edited, not_found, plan_of, reached, same_as, unchanged, written,
};
use super::project::{body, bug, invalid};
use super::token::Caller;
use super::write::App;
use crate::store::{
    Base, Change, Decision, Outcome, PlanFinding, ReadPlan, ReadStore, Reject, Rejection, Snapshot,
    StoreError, WriteLogic, WriteRequest, WriteStore,
};
use serde_json::{Map, Value, json};

/// The results a finding may have.
const RESULTS: [&str; 3] = ["pass", "fail", "new"];

/// The keys a finding write takes.
const KEYS: [&str; 5] = ["item", "result", "said", "card", "ifVersion"];

/// Every finding of the plan `plan` of `project`, by number, when `caller` may read the
/// plan. Scope and missing plans answer as the plan read does; a card in a plan the
/// caller cannot read shows as `{"hidden": true}`.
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
    let findings: Value = store
        .plan_findings(plan_id)
        .await?
        .iter()
        .map(|f| {
            json!({
                "id": f.id,
                "ord": f.ord,
                "item": f.item,
                "result": f.result,
                "said": f.said,
                "card": f.card.as_ref().map(|(_, head)| show(head.as_ref())),
            })
        })
        .collect();
    Ok(Ok(json!({ "findings": findings })))
}

/// Adds a finding to the route's plan (owner): body `{item, result, said?, card?,
/// ifVersion?}`; see [`AddLogic`]. Answers 201 with its id, number and the plan's new
/// version.
pub async fn add<S: WriteStore>(
    app: &App<S>,
    request: &WriteRequest,
) -> Result<Outcome, StoreError> {
    app.write(request, &AddLogic).await
}

/// Edits the finding `id` of the route's plan (owner): body `{item?, result?, said?,
/// card?, ifVersion}`; see [`EditLogic`]. `None` names no finding. Answers 200 with the
/// plan's version.
pub async fn edit<S: WriteStore>(
    app: &App<S>,
    request: &WriteRequest,
    id: Option<i64>,
) -> Result<Outcome, StoreError> {
    app.write(request, &EditLogic { id }).await
}

/// Adding a finding. Order: scope, archived plan, body, then the version when sent.
pub struct AddLogic;

/// Editing a finding. Order: scope, archived plan, the finding (404 `not_found` when it
/// is not the plan's), body, then the version (required). A body that changes nothing
/// changes nothing; the number never changes.
pub struct EditLogic {
    /// The finding's id, from the route.
    pub id: Option<i64>,
}

fn reads(base: &Base, request: &WriteRequest) -> ReadPlan {
    plan_rows::reads(
        base,
        ReadPlan {
            plan_findings: true,
            codes: codes_in(request, &["card"], 0),
            ..ReadPlan::default()
        },
    )
}

fn item_of(value: Option<&Value>) -> Result<String, Reject> {
    Ok(short_text(value.unwrap_or(&Value::Null), "/item", false)?.unwrap_or_default())
}

fn result_of(value: Option<&Value>) -> Result<String, Reject> {
    match value.and_then(Value::as_str) {
        Some(r) if RESULTS.contains(&r) => Ok(r.to_owned()),
        _ => Err(invalid("/result", "expected pass, fail or new")),
    }
}

fn said_of(value: Option<&Value>) -> Result<Option<String>, Reject> {
    long_text(value.unwrap_or(&Value::Null), "/said", MAX_LONG_TEXT)
}

fn card_or_none(snapshot: &Snapshot, value: Option<&Value>) -> Result<Option<i64>, Reject> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(v) => card_of(snapshot, v, "/card").map(Some),
    }
}

/// The finding's fields as `b` leaves them, from `stored` where it leaves them out.
pub(super) fn fields(
    snapshot: &Snapshot,
    b: &Map<String, Value>,
    stored: Option<&PlanFinding>,
) -> Result<(String, String, Option<String>, Option<i64>), Reject> {
    let Some(stored) = stored else {
        return Ok((
            item_of(b.get("item"))?,
            result_of(b.get("result"))?,
            said_of(b.get("said"))?,
            card_or_none(snapshot, b.get("card"))?,
        ));
    };
    let card = stored.card.as_ref().map(|(id, _)| *id);
    let code = stored
        .card
        .as_ref()
        .and_then(|(_, head)| head.as_ref())
        .map(|(code, _)| code.as_str());
    // A stored card that is no card of the project any more has no code to send back.
    let same_card = |v: &Value| card.is_none_or(|_| code.is_some()) && same_as(code)(v);
    Ok((
        edited(
            b,
            "item",
            &stored.item,
            same_as(Some(&stored.item)),
            item_of,
        )?,
        edited(
            b,
            "result",
            &stored.result,
            same_as(Some(&stored.result)),
            result_of,
        )?,
        edited(
            b,
            "said",
            &stored.said,
            same_as(stored.said.as_deref()),
            said_of,
        )?,
        edited(b, "card", &card, same_card, |v| card_or_none(snapshot, v))?,
    ))
}

impl WriteLogic for AddLogic {
    fn plan_reads(&self, base: &Base, request: &WriteRequest) -> ReadPlan {
        reads(base, request)
    }

    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        let plan = plan_of(snapshot)?;
        let b = body(request, &KEYS)?;
        let (item, result, said, card) = fields(snapshot, &b, None)?;
        check_version(b.get("ifVersion"), plan.row.version, false)?;
        let id = snapshot
            .next_finding_id
            .ok_or_else(|| bug("no next finding id"))?;
        let ord = snapshot
            .plan_findings
            .iter()
            .map(|f| f.ord)
            .max()
            .unwrap_or(0)
            + 1;
        let change = Change::PutFinding {
            insert: true,
            id,
            plan_id: plan.row.id,
            ord,
            item,
            result,
            said,
            card: Some(card),
        };
        let payload = json!({"op": "finding_add", "id": id, "ord": ord});
        let response = json!({"id": id, "ord": ord, "version": plan.row.version + 1});
        Ok(written(snapshot, plan, change, payload, 201, response))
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
            .and_then(|id| snapshot.plan_findings.iter().find(|f| f.id == id))
            .ok_or_else(not_found)?;
        let b = body(request, &KEYS)?;
        let (item, result, said, card) = fields(snapshot, &b, Some(stored))?;
        check_version(b.get("ifVersion"), plan.row.version, true)?;
        let mut changed = Vec::new();
        for (key, differs) in [
            ("card", card != stored.card.as_ref().map(|(id, _)| *id)),
            ("item", item != stored.item),
            ("result", result != stored.result),
            ("said", said != stored.said),
        ] {
            if differs {
                changed.push(key);
            }
        }
        if changed.is_empty() {
            return Ok(unchanged(json!({ "version": plan.row.version })));
        }
        let change = Change::PutFinding {
            insert: false,
            id: stored.id,
            plan_id: plan.row.id,
            ord: stored.ord,
            item,
            result,
            said,
            // The stored card is kept, not written again, unless the edit changes it.
            card: changed.contains(&"card").then_some(card),
        };
        let payload = json!({"op": "finding_edit", "id": stored.id, "changed": changed});
        let response = json!({ "version": plan.row.version + 1 });
        Ok(written(snapshot, plan, change, payload, 200, response))
    }
}
