//! Card reads: a plan's cards with filters, and one card.

use super::schema::TYPE;
use super::status::{card_of, data_schemas, edge_of, end_of, types_of};
use super::token::{Caller, ReadScope};
use crate::store::index::normalize;
use crate::store::{
    CardHead, ProjectSchemas, ReadStore, Reject, Rejection, SchemaRow, Scope, StoreError,
};
use cardplan_core::module::{BUILTIN_ORDER, LinkEnd, blocks};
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

/// The ids of the plans `caller` may read in `set`, or `None` when it reads them all. A
/// caller with no scope in `project` reads none.
fn readable(caller: &Caller, project: &str, set: &ProjectSchemas) -> Option<Vec<i64>> {
    match caller.read_scope(project) {
        None => Some(vec![]),
        Some(ReadScope::All) => None,
        Some(ReadScope::Plans(slugs)) => Some(
            set.plans
                .iter()
                .filter(|(_, s)| slugs.contains(s))
                .map(|(id, _)| *id)
                .collect(),
        ),
    }
}

/// A card id stored in fields: an integer, or a number with no fraction.
fn ref_id(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| {
        v.as_f64()
            .filter(|f| f.fract() == 0.0 && f.abs() < 9.007_199_254_740_992e15)
            .map(|f| f as i64)
    })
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
    let readable = readable(caller, project, &set);
    let mut index = Vec::new();
    let mut nothing = false;
    for (path, raw) in &filters.index {
        let found = index_value(
            store,
            &rows,
            plan_id,
            project,
            readable.as_deref(),
            path,
            raw,
        );
        match found.await? {
            Ok(Some(value)) => index.push((path.clone(), value)),
            // A card reference that names no card the caller can read matches nothing.
            Ok(None) => nothing = true,
            Err(r) => return Ok(Err(r)),
        }
    }
    if nothing {
        return Ok(Ok(json!({ "cards": [] })));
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
        // One card with bad stored data does not take the listing down with it.
        let (ready, card) = match card_json(head, &others, readable.as_deref()) {
            Ok(found) => found,
            Err(e) => {
                bad_card(head, &e);
                continue;
            }
        };
        let wanted = filters.readiness.as_deref();
        if wanted.is_none_or(|r| ready.as_ref().is_some_and(|ready| r == ready.as_str())) {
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
    let readable = readable(caller, project, &set);
    // A session cannot tell a missing card from one outside its plans.
    let Some(head) = store.card(project, code).await? else {
        return Ok(Err(if caller.scope == Scope::Owner {
            Rejection::NotFound
        } else {
            Rejection::OutOfScope
        }));
    };
    if readable
        .as_ref()
        .is_some_and(|plans| !plans.contains(&head.plan_id))
    {
        return Ok(Err(Rejection::OutOfScope));
    }
    let heads = std::slice::from_ref(&head);
    let mut others = targets(store, heads).await?;
    let edges = store.incoming(head.id).await?;
    let missing: Vec<i64> = edges
        .iter()
        .map(|e| e.from)
        .filter(|id| !others.contains_key(id))
        .collect();
    for other in store.cards_by_ids(head.project_id, &missing).await? {
        others.insert(other.id, other);
    }
    let (_, mut out) =
        card_json(&head, &others, readable.as_deref()).map_err(StoreError::Internal)?;
    let rows: Vec<&SchemaRow> = set.rows.iter().collect();
    let decided = match store.valid_decision(head.id).await? {
        true => vec![head.id],
        false => vec![],
    };
    // Bad stored data on this card or a source leaves it out of `blocks`, logged.
    let incoming: Vec<_> = edges
        .iter()
        .filter_map(|e| {
            edge_of(e)
                .map_err(|m| eprintln!("cardplan-server: link from card {} skipped: {m}", e.from))
                .ok()
        })
        .collect();
    let sources: Vec<LinkEnd> = edges
        .iter()
        .filter_map(|e| others.get(&e.from))
        .filter_map(|h| end_of(h, &rows, &[]).map_err(|m| bad_card(h, &m)).ok())
        .collect();
    // `null` when this card's own stored data leaves what it blocks unknown.
    let blocked = match end_of(&head, &rows, &decided) {
        Ok(this) => Some(blocks(&this, &incoming, &sources)),
        Err(m) => {
            bad_card(&head, &m);
            None
        }
    };
    let blocks = blocked.map(|blocked| {
        blocked
            .iter()
            .filter_map(|b| {
                let from = others.get(&b.card)?;
                let hidden = readable
                    .as_ref()
                    .is_some_and(|p| !p.contains(&from.plan_id));
                Some(if hidden {
                    json!({"hidden": true, "kind": b.kind.as_str()})
                } else {
                    json!({"ref": format!("{project}/{}", from.code), "kind": b.kind.as_str()})
                })
            })
            .collect::<Vec<Value>>()
    });
    let behaviours = match types_of(&rows, Some(head.plan_id)) {
        Ok(types) => types
            .get(&head.type_name)
            .map(|d| d.behaviours.clone())
            .unwrap_or_default(),
        Err(m) => {
            bad_card(&head, &m);
            vec![]
        }
    };
    // Readiness belongs to listings; a single read shows the card itself.
    if let Value::Object(m) = &mut out {
        m.remove("readiness");
        m.remove("waits_on");
    }
    out["blocks"] = json!(blocks);
    out["behaviours"] = json!(behaviours);
    Ok(Ok(out))
}

/// The index value a filter on `path` looks up, from the client's `raw` text: a card
/// code becomes its id (`None` when no card in a plan of `readable` has it), a data field's value is read by the
/// field's merged type. A path outside the plan's indexed paths is `field_not_indexed`.
async fn index_value<S: ReadStore>(
    store: &S,
    rows: &[&SchemaRow],
    plan: i64,
    project: &str,
    readable: Option<&[i64]>,
    path: &str,
    raw: &str,
) -> Result<Result<Option<String>, Rejection>, StoreError> {
    if CARD_PATHS.contains(&path) {
        return Ok(Ok(store
            .card(project, raw)
            .await?
            .filter(|h| readable.is_none_or(|p| p.contains(&h.plan_id)))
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
    let merged = match data_schemas(rows, Some(plan), &[schema.to_owned()]) {
        Ok(merged) => merged,
        Err(m) => {
            eprintln!("cardplan-server: schema {schema} of plan {plan} does not merge: {m}");
            return not_indexed();
        }
    };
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
    if raw.trim() != raw {
        return Ok(Err(invalid(
            &at,
            &format!("expected a value of type {}", def.ty),
        )));
    }
    let value = match scalar {
        ScalarType::String => Some(raw.to_owned()),
        ScalarType::Boolean => matches!(raw, "true" | "false").then(|| raw.to_owned()),
        ScalarType::Integer | ScalarType::Number => {
            let number = serde_json::from_str::<Value>(raw)
                .ok()
                .filter(Value::is_number);
            let integral = |n: &Value| {
                n.is_i64() || n.is_u64() || n.as_f64().is_some_and(|f| f.fract() == 0.0)
            };
            number
                .filter(|n| scalar == ScalarType::Number || integral(n))
                .and_then(|n| normalize(&n))
        }
    };
    Ok(match value {
        Some(v) => Ok(Some(v)),
        None => Err(invalid(
            &at,
            &format!("expected a value of type {}", def.ty),
        )),
    })
}

/// The cards of the project of `heads` (all in one project) that `heads` reference
/// through links or merges, with `heads` themselves, by id.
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
            if let Some(id) = item.get("to").and_then(ref_id) {
                wanted.insert(id);
            }
        }
        if let Some(id) = head
            .fields
            .pointer("/lifecycle/merged_into")
            .and_then(ref_id)
        {
            wanted.insert(id);
        }
    }
    let missing: Vec<i64> = wanted
        .into_iter()
        .filter(|id| !known.contains_key(id))
        .collect();
    let Some(project) = heads.first().map(|h| h.project_id) else {
        return Ok(known);
    };
    for other in store.cards_by_ids(project, &missing).await? {
        known.insert(other.id, other);
    }
    Ok(known)
}

fn merged(head: &CardHead) -> bool {
    head.fields
        .pointer("/lifecycle/merged_into")
        .is_some_and(|v| !v.is_null())
}

/// Logs stored data that a read had to leave out.
fn bad_card(head: &CardHead, reason: &str) {
    eprintln!(
        "cardplan-server: card {} read without part of its data: {reason}",
        head.id
    );
}

fn class(head: &CardHead) -> Result<StateClass, String> {
    head.class
        .as_deref()
        .and_then(StateClass::parse)
        .ok_or_else(|| format!("card {} has no state class", head.id))
}

/// A card as clients see it, with its readiness: card references as codes (a card in a
/// plan outside `readable` as `{"hidden": true}`, a missing one as null), no claim hash but whether it is
/// claimed, no `_v` keys and no tombstones (their versions stay in `versions`).
fn card_json(
    head: &CardHead,
    others: &HashMap<i64, CardHead>,
    readable: Option<&[i64]>,
) -> Result<(Option<Readiness>, Value), String> {
    let target = |v: &Value| ref_id(v).and_then(|id| others.get(&id));
    let hidden = |t: &CardHead| readable.is_some_and(|p| !p.contains(&t.plan_id));
    let code = |v: &Value| match target(v) {
        Some(t) if hidden(t) => json!({"hidden": true}),
        Some(t) => Value::from(t.code.clone()),
        // A reference to no card of the project shows as null.
        None => Value::Null,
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
                        let Some(to) = item.get("to") else { continue };
                        match target(to) {
                            Some(t) if hidden(t) => {
                                if let Value::Object(m) = item {
                                    m.remove("to");
                                    m.insert("hidden".into(), Value::Bool(true));
                                }
                            }
                            _ => item["to"] = code(to),
                        }
                    }
                }
                "lifecycle" => {
                    if let Some(to) = value.get("merged_into").filter(|v| !v.is_null()) {
                        value["merged_into"] = code(to);
                    }
                }
                _ => {}
            }
            fields.insert(name.clone(), value);
        }
    }
    // A start link to no card of the project leaves readiness unknown.
    let mut unresolved = None;
    let starts: Vec<&CardHead> = head
        .fields
        .pointer("/links/items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|item| item.get("kind").and_then(Value::as_str) == Some("start"))
        .filter_map(|item| {
            let to = item.get("to")?;
            let found = target(to);
            if found.is_none() {
                unresolved = Some(format!(
                    "start link to {to}, which is no card of the project"
                ));
            }
            found
        })
        .collect();
    let start = starts
        .iter()
        .map(|t| {
            Ok(LinkTarget {
                code: t.code.clone(),
                class: class(t)?,
                merged: merged(t),
                valid_decision: None,
            })
        })
        .collect::<Result<Vec<LinkTarget>, String>>();
    // A card whose own state or a start target's state has no class has no readiness.
    let start = match unresolved {
        Some(m) => Err(m),
        None => start,
    };
    let ready = start.and_then(|start| {
        Ok(readiness(
            CardStatus {
                class: class(head)?,
                merged: merged(head),
            },
            &start,
        ))
    });
    let ready = ready.map_err(|m| bad_card(head, &m)).ok();
    let mut seen = BTreeSet::new();
    let waits_on: Vec<Value> = ready
        .as_ref()
        .map_or(&[][..], Readiness::waits_on)
        .iter()
        .filter(|c| seen.insert(c.as_str()))
        .filter_map(|c| starts.iter().find(|t| t.code == *c))
        .map(|t| {
            if hidden(t) {
                json!({"hidden": true})
            } else {
                Value::from(t.code.clone())
            }
        })
        .collect();
    let out = json!({
        "id": head.id,
        "code": head.code,
        "title": head.title,
        "fields": fields,
        "versions": card.versions(),
        "readiness": ready.as_ref().map(Readiness::as_str),
        "waits_on": waits_on,
    });
    Ok((ready, out))
}
