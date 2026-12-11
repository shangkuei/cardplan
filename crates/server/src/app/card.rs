//! Card reads: a plan's cards with filters, and one card.

use super::schema::TYPE;
use super::status::{card_of, data_schemas, types_of};
use super::token::{Caller, ReadScope};
use crate::store::index::normalize;
use crate::store::{
    CardHead, ProjectSchemas, ReadStore, Reject, Rejection, SchemaRow, Scope, StoreError,
};
use cardplan_core::module::BUILTIN_ORDER;
use cardplan_core::readiness::{CardStatus, LinkTarget, Readiness, readiness};
use cardplan_core::schema::{FieldType, ScalarType};
use cardplan_core::workflow::StateClass;
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap};

/// The index paths every plan can filter on, besides x-indexed data fields.
const BUILTIN_PATHS: [&str; 5] = [
    "plan.lane",
    "plan.phase",
    "links.start",
    "links.finish",
    "lifecycle.merged_into",
];

/// Paths whose values are card references: given as codes, indexed as ids.
const CARD_PATHS: [&str; 3] = ["links.start", "links.finish", "lifecycle.merged_into"];

/// The readiness names a filter may ask for.
const READINESS: [&str; 5] = ["closed", "doing", "later", "wait", "ready"];

/// What a plan listing keeps: cards in `state`, of `type_name`, with `readiness`, and
/// with every `(path, value)` of `index` (values as the client wrote them).
#[derive(Debug, Default)]
pub struct Filters {
    pub state: Option<String>,
    pub type_name: Option<String>,
    pub readiness: Option<String>,
    pub index: Vec<(String, String)>,
}

fn refused(status: u16, code: &str, detail: Value) -> Rejection {
    Rejection::Logic(Reject {
        status,
        code: code.into(),
        detail,
    })
}

fn invalid(path: &str, reason: &str) -> Rejection {
    refused(
        422,
        "field_invalid",
        json!({"path": path, "reason": reason}),
    )
}

/// The project's plans and schemas when `caller` may read `project` (and `plan`, when
/// given), with the plan's id. A project or plan a session cannot reach is
/// [`Rejection::OutOfScope`]; one that does not exist is [`Rejection::NotFound`] for
/// owners.
async fn reach<S: ReadStore>(
    store: &S,
    caller: &Caller,
    project: &str,
    plan: Option<&str>,
) -> Result<Result<(ProjectSchemas, Option<i64>), Rejection>, StoreError> {
    let missing = || {
        if caller.scope == Scope::Owner {
            Rejection::NotFound
        } else {
            Rejection::OutOfScope
        }
    };
    let Some(scope) = caller.read_scope(project) else {
        return Ok(Err(Rejection::OutOfScope));
    };
    let Some(set) = store.schemas(project).await? else {
        return Ok(Err(missing()));
    };
    let Some(slug) = plan else {
        return Ok(Ok((set, None)));
    };
    if let ReadScope::Plans(plans) = &scope
        && !plans.iter().any(|p| p == slug)
    {
        return Ok(Err(Rejection::OutOfScope));
    }
    match set.plans.iter().find(|(_, s)| s == slug) {
        Some((id, _)) => {
            let id = *id;
            Ok(Ok((set, Some(id))))
        }
        None => Ok(Err(missing())),
    }
}

/// The cards of `project`'s plan `plan` that pass `filters`, by id, as clients see them.
pub async fn plan_cards<S: ReadStore>(
    store: &S,
    caller: &Caller,
    project: &str,
    plan: &str,
    filters: &Filters,
) -> Result<Result<Value, Rejection>, StoreError> {
    let (set, plan_id) = match reach(store, caller, project, Some(plan)).await? {
        Ok(found) => found,
        Err(r) => return Ok(Err(r)),
    };
    let plan_id = plan_id.ok_or_else(|| StoreError::Internal("a plan without an id".into()))?;
    if let Some(r) = &filters.readiness
        && !READINESS.contains(&r.as_str())
    {
        return Ok(Err(invalid(
            "?readiness",
            "expected closed, doing, later, wait or ready",
        )));
    }
    let rows: Vec<&SchemaRow> = set.rows.iter().collect();
    let mut index = Vec::new();
    for (path, raw) in &filters.index {
        match index_value(store, &rows, plan_id, project, path, raw).await? {
            Ok(Some(value)) => index.push((path.clone(), value)),
            // A card reference that names no card matches nothing.
            Ok(None) => return Ok(Ok(json!({ "cards": [] }))),
            Err(r) => return Ok(Err(r)),
        }
    }
    let heads = store
        .plan_cards(
            plan_id,
            filters.state.as_deref(),
            filters.type_name.as_deref(),
            &index,
        )
        .await?;
    let others = targets(store, &heads).await?;
    let mut cards = Vec::new();
    for head in &heads {
        let (ready, card) = card_json(head, &others).map_err(StoreError::Internal)?;
        if filters
            .readiness
            .as_deref()
            .is_none_or(|r| r == ready.as_str())
        {
            cards.push(card);
        }
    }
    Ok(Ok(json!({ "cards": cards })))
}

/// One card of `project` as clients see it, with the cards it blocks and the behaviours
/// its type turns on.
pub async fn card<S: ReadStore>(
    store: &S,
    caller: &Caller,
    project: &str,
    code: &str,
) -> Result<Result<Value, Rejection>, StoreError> {
    let (set, _) = match reach(store, caller, project, None).await? {
        Ok(found) => found,
        Err(r) => return Ok(Err(r)),
    };
    let Some(head) = store.card(project, code).await? else {
        return Ok(Err(Rejection::NotFound));
    };
    if let Some(ReadScope::Plans(plans)) = caller.read_scope(project) {
        let slug = set.plans.iter().find(|(id, _)| *id == head.plan_id);
        if !slug.is_some_and(|(_, s)| plans.contains(s)) {
            return Ok(Err(Rejection::OutOfScope));
        }
    }
    let heads = std::slice::from_ref(&head);
    let mut others = targets(store, heads).await?;
    let edges = store.incoming(head.id).await?;
    let missing: Vec<i64> = edges
        .iter()
        .map(|e| e.from)
        .filter(|id| !others.contains_key(id))
        .collect();
    for other in store.cards_by_ids(&missing).await? {
        others.insert(other.id, other);
    }
    let (_, mut out) = card_json(&head, &others).map_err(StoreError::Internal)?;
    let blocks: Vec<Value> = edges
        .iter()
        .filter_map(|e| {
            let from = others.get(&e.from)?;
            Some(json!({"ref": format!("{project}/{}", from.code), "kind": e.kind}))
        })
        .collect();
    let rows: Vec<&SchemaRow> = set.rows.iter().collect();
    let behaviours = if rows.iter().any(|r| r.name == TYPE) {
        let types = types_of(&rows, Some(head.plan_id)).map_err(StoreError::Internal)?;
        types
            .get(&head.type_name)
            .map(|d| d.behaviours.clone())
            .unwrap_or_default()
    } else {
        vec![]
    };
    out["blocks"] = Value::from(blocks);
    out["behaviours"] = json!(behaviours);
    Ok(Ok(out))
}

/// The index value a filter on `path` looks up, from the client's `raw` text: a card
/// code becomes its id (`None` when no card has it), a data field's value is read by the
/// field's merged type. A path outside the plan's indexed paths is `field_not_indexed`.
async fn index_value<S: ReadStore>(
    store: &S,
    rows: &[&SchemaRow],
    plan: i64,
    project: &str,
    path: &str,
    raw: &str,
) -> Result<Result<Option<String>, Rejection>, StoreError> {
    if CARD_PATHS.contains(&path) {
        return Ok(Ok(store
            .card(project, raw)
            .await?
            .map(|h| h.id.to_string())));
    }
    if BUILTIN_PATHS.contains(&path) {
        return Ok(Ok(Some(raw.to_owned())));
    }
    let not_indexed = || {
        Ok(Err(refused(
            400,
            "field_not_indexed",
            json!({ "path": path }),
        )))
    };
    let Some((schema, field)) = path.split_once('.') else {
        return not_indexed();
    };
    let listed = rows
        .iter()
        .any(|r| r.plan_id.is_none() && r.name == schema && r.name != TYPE);
    if !listed {
        return not_indexed();
    }
    let merged =
        data_schemas(rows, Some(plan), &[schema.to_owned()]).map_err(StoreError::Internal)?;
    let Some(def) = merged
        .first()
        .and_then(|s| s.fields.get(field))
        .filter(|f| f.indexed)
    else {
        return not_indexed();
    };
    let scalar = match def.ty {
        FieldType::Scalar(t) | FieldType::Array(t) => t,
    };
    let at = format!("?f.{path}");
    let value = match scalar {
        ScalarType::String => Some(raw.to_owned()),
        ScalarType::Boolean => matches!(raw, "true" | "false").then(|| raw.to_owned()),
        ScalarType::Integer => raw.parse::<i64>().ok().map(|i| i.to_string()),
        ScalarType::Number => raw
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite())
            .and_then(|f| normalize(&Value::from(f))),
    };
    Ok(match value {
        Some(v) => Ok(Some(v)),
        None => Err(invalid(
            &at,
            &format!("expected a value of type {}", def.ty),
        )),
    })
}

/// The cards that `heads` reference through links or merges and that are not in `heads`,
/// with `heads` themselves, by id.
async fn targets<S: ReadStore>(
    store: &S,
    heads: &[CardHead],
) -> Result<HashMap<i64, CardHead>, StoreError> {
    let mut known: HashMap<i64, CardHead> = heads.iter().map(|h| (h.id, h.clone())).collect();
    let mut wanted = BTreeSet::new();
    for head in heads {
        let items = head
            .fields
            .pointer("/links/items")
            .and_then(Value::as_array);
        for item in items.into_iter().flatten() {
            if let Some(id) = item.get("to").and_then(Value::as_i64) {
                wanted.insert(id);
            }
        }
        if let Some(id) = head
            .fields
            .pointer("/lifecycle/merged_into")
            .and_then(Value::as_i64)
        {
            wanted.insert(id);
        }
    }
    let missing: Vec<i64> = wanted
        .into_iter()
        .filter(|id| !known.contains_key(id))
        .collect();
    for other in store.cards_by_ids(&missing).await? {
        known.insert(other.id, other);
    }
    Ok(known)
}

fn merged(head: &CardHead) -> bool {
    head.fields
        .pointer("/lifecycle/merged_into")
        .is_some_and(|v| !v.is_null())
}

fn class(head: &CardHead) -> Result<StateClass, String> {
    head.class
        .as_deref()
        .and_then(StateClass::parse)
        .ok_or_else(|| format!("card {} has no state class", head.id))
}

/// A card as clients see it, with its readiness: card references as codes, no claim
/// hash but whether it is claimed, no `_v` keys and no tombstones (their versions stay
/// in `versions`).
fn card_json(
    head: &CardHead,
    others: &HashMap<i64, CardHead>,
) -> Result<(Readiness, Value), String> {
    let code = |v: &Value| match v.as_i64().and_then(|id| others.get(&id)) {
        Some(other) => Value::from(other.code.clone()),
        None => v.clone(),
    };
    let card = card_of(head)?;
    let mut fields = Map::new();
    if let Value::Object(all) = &head.fields {
        for (name, value) in all {
            if !BUILTIN_ORDER.contains(&name.as_str()) && card.is_tombstone(name) {
                continue;
            }
            let mut value = value.clone();
            if let Value::Object(m) = &mut value {
                m.remove("_v");
            }
            match name.as_str() {
                "workflow" => {
                    if let Value::Object(m) = &mut value {
                        let hash = m.remove("claim_hash");
                        let claimed = hash.is_some_and(|h| !h.is_null());
                        m.insert("claimed".into(), Value::from(claimed));
                    }
                }
                "links" => {
                    let items = value.get_mut("items").and_then(Value::as_array_mut);
                    for item in items.into_iter().flatten() {
                        if let Some(to) = item.get("to").map(&code) {
                            item["to"] = to;
                        }
                    }
                }
                "lifecycle" => {
                    if let Some(to) = value.get("merged_into").filter(|v| !v.is_null()).map(&code) {
                        value["merged_into"] = to;
                    }
                }
                _ => {}
            }
            fields.insert(name.clone(), value);
        }
    }
    let start: Vec<LinkTarget> = head
        .fields
        .pointer("/links/items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|item| item.get("kind").and_then(Value::as_str) == Some("start"))
        .filter_map(|item| others.get(&item.get("to")?.as_i64()?))
        .map(|t| {
            Ok(LinkTarget {
                code: t.code.clone(),
                class: class(t)?,
                merged: merged(t),
                valid_decision: None,
            })
        })
        .collect::<Result<_, String>>()?;
    let ready = readiness(
        CardStatus {
            class: class(head)?,
            merged: merged(head),
        },
        &start,
    );
    let out = json!({
        "id": head.id,
        "code": head.code,
        "title": head.title,
        "fields": fields,
        "versions": card.versions(),
        "readiness": ready.as_str(),
        "waits_on": ready.waits_on(),
    });
    Ok((ready, out))
}
