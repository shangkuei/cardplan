//! A plan read: its settings, lanes, phases, links, milestones, decisions and cards.

use super::card::{Filters, listing, reach, readable};
use super::project::plan_json;
use super::token::Caller;
use crate::store::{CardHead, PlanDetail, ReadStore, Rejection, Section, StoreError};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};

/// The plan `plan` of `project` as clients see it, when `caller` may read it. Scope and
/// missing plans answer as the plan's card listing does.
pub async fn plan<S: ReadStore>(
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
    let detail = store
        .plan_detail(plan_id)
        .await?
        .ok_or_else(|| StoreError::Internal(format!("no plan {plan_id}")))?;
    let mut cards =
        match listing(store, caller, project, &set, plan_id, &Filters::default()).await? {
            Ok(listed) => listed,
            Err(r) => return Ok(Err(r)),
        };
    let readable = readable(caller, project, &set);
    let wanted: BTreeSet<i64> = detail
        .milestones
        .iter()
        .flat_map(|m| m.deps.iter().copied())
        .chain(detail.decisions.iter().filter_map(|d| d.card))
        .collect();
    let wanted: Vec<i64> = wanted.into_iter().collect();
    let found: HashMap<i64, CardHead> = store
        .cards_by_ids(detail.project_id, &wanted)
        .await?
        .into_iter()
        .map(|h| (h.id, h))
        .collect();
    let code = |id: i64| match found.get(&id) {
        Some(t) if readable.as_ref().is_some_and(|p| !p.contains(&t.plan_id)) => {
            json!({"hidden": true})
        }
        Some(t) => Value::from(t.code.clone()),
        // A card that is no longer in the project shows as null.
        None => Value::Null,
    };
    Ok(Ok(detail_json(&detail, cards["cards"].take(), code)))
}

fn sections(list: &[Section]) -> Value {
    list.iter()
        .map(|s| json!({"key": s.key, "title": s.title, "note": s.note}))
        .collect()
}

fn detail_json(detail: &PlanDetail, cards: Value, code: impl Fn(i64) -> Value) -> Value {
    let mut settings = plan_json(&detail.row);
    for (key, value) in [
        ("kicker", json!(detail.kicker)),
        ("lede", json!(detail.lede)),
        ("revision", json!(detail.revision)),
        ("lane_label", json!(detail.lane_label)),
        ("preamble", json!(detail.preamble)),
        ("op_preamble", json!(detail.op_preamble)),
    ] {
        settings[key] = value;
    }
    json!({
        "plan": settings,
        "lanes": sections(&detail.lanes),
        "phases": sections(&detail.phases),
        "links": detail
            .links
            .iter()
            .map(|(label, url)| json!({"label": label, "url": url}))
            .collect::<Value>(),
        "milestones": detail
            .milestones
            .iter()
            .map(|m| json!({
                "code": m.code,
                "title": m.title,
                "body": m.body,
                "lane": m.lane,
                "deps": m.deps.iter().map(|&id| code(id)).collect::<Value>(),
            }))
            .collect::<Value>(),
        "decisions": detail
            .decisions
            .iter()
            .map(|d| json!({
                "title": d.title,
                "body": d.body,
                "decided_at": d.decided_at,
                "ref": d.reference,
                "card": d.card.map(&code),
                "reopened": d.reopened,
            }))
            .collect::<Value>(),
        "cards": cards,
    })
}
