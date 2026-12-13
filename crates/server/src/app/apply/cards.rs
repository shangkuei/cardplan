//! The cards of a plan file, upserted by code in one batch. Every card is checked against
//! the batch's final state (the stored cards with the file's cards written over them,
//! new cards under the ids they get), so the result does not depend on the file's order.

use super::super::create::{refusal, valid_code};
use super::super::plan::reject;
use super::super::status::{
    Refs, card_of, data_schemas, end_of, indexed_paths, types_of, workflow_of,
};
use super::{Out, invalid, list, object, under};
use crate::store::{CardHead, CardRef, Change, EventRow, PlanDetail, Reject, SchemaRow, Snapshot};
use cardplan_core::content::{
    self, ContentError, CreateInput, CreateRequest, EditInput, EditRequest,
};
use cardplan_core::module::{Edge, LinkGraph, PlanSettings, Registry, links_of};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// The keys of a card in a file.
const CARD_KEYS: [&str; 4] = ["code", "title", "fields", "reserved"];

/// Built-in schemas only the server writes: a file may not hold them.
const READ_ONLY: [&str; 2] = ["workflow", "audit"];

/// A card of the file, its fields ready for the core (link targets as ids).
struct Sent {
    /// Its path in the file.
    at: String,
    code: String,
    title: Option<String>,
    fields: Map<String, Value>,
    /// The stored card with its code, if any.
    stored: Option<CardHead>,
}

/// The `cards` part of a file, upserted by code in the route's plan.
pub(super) fn cards(
    registry: &Registry,
    work: &Snapshot,
    plan: &PlanDetail,
    project: &str,
    value: &Value,
    out: &mut Out,
) -> Result<(), Reject> {
    let items = list(value, "/cards")?;
    let project_id = work
        .base
        .auth
        .project_id
        .ok_or_else(|| bug("a plan file without a project"))?;
    let mut sent = Vec::new();
    let mut seen = BTreeSet::new();
    for (i, item) in items.iter().enumerate() {
        let at = format!("/cards/{i}");
        let b = object(item, &at, &CARD_KEYS)?;
        let code = b
            .get("code")
            .and_then(Value::as_str)
            .filter(|c| valid_code(c))
            .ok_or_else(|| invalid(&format!("{at}/code"), "expected a card code"))?
            .to_owned();
        if !seen.insert(code.clone()) {
            return Err(invalid(&format!("{at}/code"), "given twice"));
        }
        let title = match b.get("title") {
            None => None,
            Some(Value::String(t)) => Some(t.clone()),
            Some(_) => return Err(invalid(&format!("{at}/title"), "expected text")),
        };
        let fields = match b.get("fields") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(m)) => m.clone(),
            Some(_) => return Err(invalid(&format!("{at}/fields"), "expected a mapping")),
        };
        if b.get("reserved").is_some_and(|r| {
            !matches!(r, Value::Null) && r.as_array().is_none_or(|a| !a.is_empty())
        }) {
            return Err(invalid(
                &format!("{at}/reserved"),
                "applying reserved numbers is not supported yet",
            ));
        }
        let stored = work.cards.iter().find(|c| c.code == code).cloned();
        if let Some(other) = stored.as_ref().filter(|c| c.plan_id != plan.row.id) {
            let slug = work
                .plans
                .iter()
                .find(|(id, _)| *id == other.plan_id)
                .map(|(_, s)| s.clone());
            return Err(reject(
                409,
                "conflict",
                json!({"constraint": "card_code_taken", "path": format!("{at}/code"), "plan": slug}),
            ));
        }
        if stored.is_none() && title.is_none() {
            return Err(invalid(&format!("{at}/title"), "required"));
        }
        sent.push(Sent {
            at,
            code,
            title,
            fields,
            stored,
        });
    }
    // The file's order means nothing: cards are decided, and new ones numbered, by code.
    sent.sort_by(|a, b| a.code.cmp(&b.code));
    let next_id = work.next_card_id.ok_or_else(|| bug("no next card id"))?;
    let mut ids: BTreeMap<String, i64> =
        work.cards.iter().map(|c| (c.code.clone(), c.id)).collect();
    for (id, card) in (next_id..).zip(sent.iter().filter(|c| c.stored.is_none())) {
        ids.insert(card.code.clone(), id);
    }
    let codes: BTreeMap<i64, &str> = ids.iter().map(|(c, id)| (*id, c.as_str())).collect();
    for card in &mut sent {
        prepare(card, &ids, &codes)?;
    }

    let workflow = workflow_of(work).map_err(bug)?;
    let rows: Vec<&SchemaRow> = work.schemas.iter().collect();
    let types = types_of(&rows, Some(plan.row.id)).map_err(bug)?;
    let settings = PlanSettings {
        lanes: work.lanes.clone(),
        phases: work.phases.clone(),
    };
    let initial = workflow.initial().to_owned();
    let initial_class = workflow
        .class_of(&initial)
        .ok_or_else(|| bug("the initial state has no class"))?;

    // The batch's final state: every card of the project, the file's written over the
    // stored ones, as the link checks see them.
    let mut heads: Vec<CardHead> = work.cards.clone();
    for card in &sent {
        let type_name = card
            .fields
            .get("type")
            .and_then(|t| t.get("name"))
            .and_then(Value::as_str);
        let items = card
            .fields
            .get("links")
            .and_then(|l| l.get("items"))
            .cloned();
        match &card.stored {
            Some(stored) => {
                let head = heads
                    .iter_mut()
                    .find(|h| h.id == stored.id)
                    .ok_or_else(|| bug("a stored card is not loaded"))?;
                if let Some(name) = type_name {
                    head.type_name = name.to_owned();
                }
                if let Some(items) = items {
                    head.fields["links"] = json!({ "items": items });
                }
            }
            None => heads.push(CardHead {
                id: ids[&card.code],
                code: card.code.clone(),
                title: card.title.clone().unwrap_or_default(),
                title_v: 1,
                fields: json!({
                    "links": {"items": items.unwrap_or(Value::Array(vec![]))},
                    "workflow": {"state": initial},
                }),
                project_id,
                plan_id: plan.row.id,
                type_name: type_name.unwrap_or_default().to_owned(),
                state: initial.clone(),
                class: Some(initial_class.as_str().to_owned()),
                archived: false,
            }),
        }
    }
    let mut edges = Vec::new();
    for head in &heads {
        let card = card_of(head).map_err(bug)?;
        edges.extend(links_of(&card).into_iter().map(|l| Edge {
            from: head.id,
            to: l.to,
            kind: l.kind,
        }));
    }
    let ends = heads
        .iter()
        .map(|h| end_of(h, &rows, &work.decided))
        .collect::<Result<Vec<_>, _>>()
        .map_err(bug)?;

    let mut inserted = 0;
    for card in sent {
        let id = ids[&card.code];
        let links = LinkGraph {
            ends: ends.iter().filter(|e| e.id != id).cloned().collect(),
            reachable: edges.clone(),
            incoming: edges.iter().filter(|e| e.to == id).copied().collect(),
        };
        let type_of = |fields: &Map<String, Value>| {
            fields
                .get("type")
                .and_then(|t| t.get("name"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let mut names: Vec<String> = Vec::new();
        let old_type = card.stored.as_ref().map(|s| s.type_name.clone());
        for ty in [old_type, type_of(&card.fields)].into_iter().flatten() {
            names.extend(
                types
                    .get(&ty)
                    .map(|d| d.schemas.clone())
                    .unwrap_or_default(),
            );
        }
        names.sort();
        names.dedup();
        let schemas = data_schemas(&rows, Some(plan.row.id), &names).map_err(bug)?;
        let refs = Refs {
            project,
            cards: &heads,
            plans: None,
        };
        let refused = |e: ContentError, current: &BTreeMap<String, u64>| -> Reject {
            match refusal(e, &refs, current) {
                Ok(r) => named(under(&card.at, r), &card.code),
                Err(m) => bug(m),
            }
        };
        let decided = match &card.stored {
            None => {
                let input = CreateInput {
                    owner: true,
                    project_id,
                    plan_id: plan.row.id,
                    workflow: &workflow,
                    types: &types,
                    plan: &settings,
                    links: &links,
                    schemas: &schemas,
                };
                let request = CreateRequest {
                    code: card.code.clone(),
                    title: card.title.clone().unwrap_or_default(),
                    fields: card.fields.clone(),
                };
                content::create_as(registry, &input, &request, id)
                    .map_err(|e| refused(e, &BTreeMap::new()))?
            }
            Some(stored) => {
                let current = card_of(stored).map_err(bug)?;
                let versions = current.versions();
                // The file is applied over what it was read from: every key it names is
                // checked at its stored version.
                let mut if_version: BTreeMap<String, u64> = card
                    .fields
                    .keys()
                    .map(|k| (k.clone(), versions.get(k).copied().unwrap_or(0)))
                    .collect();
                if card.title.is_some() {
                    if_version.insert(
                        cardplan_core::card::TITLE_KEY.to_owned(),
                        versions
                            .get(cardplan_core::card::TITLE_KEY)
                            .copied()
                            .unwrap_or(0),
                    );
                }
                let input = EditInput {
                    owner: true,
                    workflow: &workflow,
                    types: &types,
                    plan: &settings,
                    links: &links,
                    schemas: &schemas,
                    decision_history: work.plan_history.contains(&stored.id),
                    merge_target: None,
                    merge_chain: &[],
                };
                let request = EditRequest {
                    title: card.title.clone(),
                    fields: card.fields.clone(),
                    if_version,
                    force: false,
                };
                content::edit(registry, &input, &current, &request)
                    .map_err(|e| refused(e, &versions))?
            }
        };
        if card.stored.is_some() && decided.versions.is_empty() {
            continue;
        }
        let mut indexed = indexed_paths(&schemas);
        indexed.extend(decided.index_rows.iter().map(|r| r.path.clone()));
        indexed.sort();
        indexed.dedup();
        let versions: Map<String, Value> = decided
            .versions
            .iter()
            .map(|(k, v)| (k.clone(), Value::from(*v)))
            .collect();
        let event = |card_ref| {
            Change::Event(EventRow {
                kind: "content".into(),
                project_id: Some(project_id),
                plan_id: Some(plan.row.id),
                card: Some(card_ref),
                versions: Some(Value::Object(versions.clone())),
                payload: Some(json!({ "op": "apply" })),
                ..EventRow::default()
            })
        };
        match &card.stored {
            None => {
                out.changes.push(Change::InsertCard {
                    id: Some(id),
                    code: card.code.clone(),
                    title: decided.card.title.clone(),
                    fields: Value::Object(decided.card.fields),
                    indexed,
                });
                out.changes.push(event(CardRef::New(inserted)));
                inserted += 1;
                out.diff.cards_added.push(card.code);
            }
            Some(stored) => {
                let title = (decided.card.title_v != stored.title_v.try_into().unwrap_or(0))
                    .then(|| -> Result<_, Reject> {
                        let v =
                            i64::try_from(decided.card.title_v).map_err(|e| bug(e.to_string()))?;
                        Ok((decided.card.title.clone(), v))
                    })
                    .transpose()?;
                out.changes.push(Change::UpdateCard {
                    id: stored.id,
                    title,
                    fields: Value::Object(decided.card.fields),
                    indexed,
                });
                out.changes.push(event(CardRef::Id(stored.id)));
                out.diff.cards_changed.push(card.code);
            }
        }
    }
    Ok(())
}

/// `card`'s fields as the core takes them: the read-only groups refused, the plan's
/// placement and the lifecycle (merges are not applied yet) checked and left out, and
/// link targets turned from codes into ids. Links given as stored are left out.
fn prepare(
    card: &mut Sent,
    ids: &BTreeMap<String, i64>,
    codes: &BTreeMap<i64, &str>,
) -> Result<(), Reject> {
    let at = format!("{}/fields", card.at);
    if let Some(name) = READ_ONLY.iter().find(|n| card.fields.contains_key(**n)) {
        return Err(invalid(
            &format!("{at}/{name}"),
            "written by the server, not by a file",
        ));
    }
    // Where the card belongs is the route's plan; the export writes it, an apply
    // ignores it.
    if let Some(Value::Object(p)) = card.fields.get_mut("plan") {
        p.remove("project_id");
        p.remove("plan_id");
    }
    let stored_merge = card
        .stored
        .as_ref()
        .and_then(|s| s.fields.pointer("/lifecycle/merged_into"))
        .and_then(Value::as_i64)
        .map(|id| codes.get(&id).map_or(Value::Null, |c| Value::from(*c)))
        .unwrap_or(Value::Null);
    if let Some(lifecycle) = card.fields.remove("lifecycle") {
        let path = format!("{at}/lifecycle");
        if !lifecycle.is_null() {
            let l = object(&lifecycle, &path, &["archived_at", "merged_into"])?;
            // `archived_at` is the export's, not applied.
            let merge = l.get("merged_into").cloned().unwrap_or(Value::Null);
            if merge != stored_merge {
                return Err(invalid(
                    &format!("{path}/merged_into"),
                    "changing a merge is not supported yet",
                ));
            }
        }
    } else if card.stored.is_none() && !stored_merge.is_null() {
        return Err(bug("a new card with a stored merge"));
    }
    let Some(links) = card.fields.get("links") else {
        return Ok(());
    };
    let path = format!("{at}/links");
    // As stored, in the export's form: no change, and dangling targets stay as they are.
    if let Some(stored) = &card.stored {
        let shown: Vec<Value> = stored
            .fields
            .pointer("/links/items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|item| {
                let to = item
                    .get("to")
                    .and_then(Value::as_i64)
                    .and_then(|id| codes.get(&id))
                    .map_or(Value::Null, |c| Value::from(*c));
                json!({"to": to, "kind": item.get("kind").cloned().unwrap_or(Value::Null)})
            })
            .collect();
        if *links == json!({ "items": shown }) {
            card.fields.remove("links");
            return Ok(());
        }
    }
    let Some(Value::Array(items)) = links.get("items").cloned() else {
        // The core refuses a links group of the wrong shape.
        return Ok(());
    };
    let mut resolved = Vec::new();
    for (j, mut item) in items.into_iter().enumerate() {
        if let Some(to) = item.get("to") {
            let id = to.as_str().and_then(|code| ids.get(code)).ok_or_else(|| {
                invalid(
                    &format!("{path}/items/{j}/to"),
                    "expected the code of a card of the project",
                )
            })?;
            item["to"] = Value::from(*id);
        }
        resolved.push(item);
    }
    card.fields["links"]["items"] = Value::Array(resolved);
    Ok(())
}

/// `r` naming the card it refuses.
fn named(mut r: Reject, code: &str) -> Reject {
    match &mut r.detail {
        Value::Object(d) => {
            d.insert("card".into(), Value::from(code));
        }
        d => *d = json!({ "card": code }),
    }
    r
}

fn bug(message: impl Into<String>) -> Reject {
    super::super::status::bug(message)
}
