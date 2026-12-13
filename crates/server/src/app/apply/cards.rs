//! The cards of a plan file, upserted by code in one batch. Every card is checked against
//! the batch's final state (the stored cards with the file's cards written over them,
//! new cards under the ids they get), so the result does not depend on the file's order.

use super::super::create::{refusal, valid_code};
use super::super::plan::reject;
use super::super::project::{MAX_TITLE_CHARS, valid_title};
use super::super::status::{
    Refs, card_of, data_schemas, end_with, indexed_paths, types_of, workflow_of,
};
use super::{Out, invalid, list, object, under};
use crate::store::{CardHead, CardRef, Change, EventRow, PlanDetail, Reject, SchemaRow, Snapshot};
use cardplan_core::card::TITLE_KEY;
use cardplan_core::content::{
    self, ContentError, CreateInput, CreateRequest, EditInput, EditRequest,
};
use cardplan_core::module::{
    Edge, Link, LinkEnd, LinkGraph, PlanSettings, Registry, TypeConfig, links_of,
};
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
/// Answers the heads of the cards it adds, for the rows after it that name cards.
pub(super) fn cards(
    registry: &Registry,
    work: &Snapshot,
    plan: &PlanDetail,
    project: &str,
    value: &Value,
    out: &mut Out,
) -> Result<Vec<CardHead>, Reject> {
    let items = list(value, "/cards")?;
    if items.is_empty() {
        return Ok(Vec::new());
    }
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
        // As on a create or an edit: stored trimmed.
        let title = match b.get("title") {
            None => None,
            Some(Value::String(t)) if valid_title(t) => Some(t.trim().to_owned()),
            Some(_) => {
                return Err(invalid(
                    &format!("{at}/title"),
                    &format!("expected a title of 1 to {MAX_TITLE_CHARS} characters"),
                ));
            }
        };
        let fields = match b.get("fields") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(m)) => m.clone(),
            Some(_) => return Err(invalid(&format!("{at}/fields"), "expected a mapping")),
        };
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
        // A stored card whose fields don't read refuses here, before anything indexes them.
        if let Some(s) = &stored {
            card_of(s).map_err(bug)?;
        }
        if stored.is_none() && title.is_none() {
            return Err(invalid(&format!("{at}/title"), "required"));
        }
        reserved_unchanged(work, stored.as_ref(), b.get("reserved"), &at)?;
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
    // Stored references name stored cards only, so a dangling id never reads as a new card.
    let codes: BTreeMap<i64, &str> = work.cards.iter().map(|c| (c.id, c.code.as_str())).collect();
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
    let mut heads: BTreeMap<i64, CardHead> = work.cards.iter().map(|c| (c.id, c.clone())).collect();
    for card in &sent {
        let type_name = type_of(&card.fields);
        let items = card
            .fields
            .get("links")
            .and_then(|l| l.get("items"))
            .cloned();
        match &card.stored {
            Some(stored) => {
                let head = heads
                    .get_mut(&stored.id)
                    .ok_or_else(|| bug("a stored card is not loaded"))?;
                if let Some(name) = type_name {
                    head.type_name = name;
                }
                if let Some(items) = items {
                    head.fields["links"] = json!({ "items": items });
                }
            }
            None => {
                let id = ids[&card.code];
                heads.insert(
                    id,
                    CardHead {
                        id,
                        code: card.code.clone(),
                        title: card.title.clone().unwrap_or_default(),
                        title_v: 1,
                        fields: json!({
                            "links": {"items": items.unwrap_or(Value::Array(vec![]))},
                            "workflow": {"state": initial},
                        }),
                        project_id,
                        plan_id: plan.row.id,
                        type_name: type_name.unwrap_or_default(),
                        state: initial.clone(),
                        class: Some(initial_class.as_str().to_owned()),
                        archived: false,
                    },
                );
            }
        }
    }
    // Every edge, to find cycles; a card whose stored fields don't read adds none, logged,
    // as only the cards a check looks at may refuse the write.
    let mut edges = Vec::new();
    for head in heads.values() {
        match card_of(head) {
            Ok(card) => edges.extend(links_of(&card).into_iter().map(|l| Edge {
                from: head.id,
                to: l.to,
                kind: l.kind,
            })),
            Err(m) => eprintln!(
                "cardplan-server: card {} has no links in an apply: {m}",
                head.id
            ),
        }
    }
    let added: Vec<CardHead> = sent
        .iter()
        .filter(|c| c.stored.is_none())
        .map(|c| heads[&ids[&c.code]].clone())
        .collect();

    // Refusals name cards by code, new ones included.
    let all: Vec<CardHead> = heads.values().cloned().collect();
    let mut ends = Ends {
        heads: &heads,
        rows: &rows,
        decided: &work.decided,
        types: BTreeMap::from([(plan.row.id, types.clone())]),
        ends: BTreeMap::new(),
    };
    let mut inserted = 0;
    for card in sent {
        let id = ids[&card.code];
        // Only the cards a link check looks at: the old and new targets and the sources
        // of incoming links, as on a create or an edit.
        let old: Vec<Link> = match &card.stored {
            Some(stored) => links_of(&card_of(stored).map_err(bug)?),
            None => Vec::new(),
        };
        let incoming: Vec<Edge> = edges.iter().filter(|e| e.to == id).copied().collect();
        let mut near: BTreeSet<i64> = old.iter().map(|l| l.to).collect();
        near.extend(edges.iter().filter(|e| e.from == id).map(|e| e.to));
        near.extend(incoming.iter().map(|e| e.from));
        near.remove(&id);
        let links = LinkGraph {
            ends: near
                .into_iter()
                .map(|n| ends.get(n))
                .filter_map(Result::transpose)
                .collect::<Result<_, _>>()?,
            reachable: edges.clone(),
            incoming,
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
            cards: &all,
            plans: None,
        };
        let refused = |e: ContentError, current: &BTreeMap<String, u64>| -> Reject {
            match refusal(e, &refs, current) {
                Ok(r) => named(under(&card.at, r), &card.code),
                Err(m) => bug(m),
            }
        };
        let (decided, old_title_v) = match &card.stored {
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
                let decided = content::create_as(registry, &input, &request, id)
                    .map_err(|e| refused(e, &BTreeMap::new()))?;
                (decided, 0)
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
                    if_version.insert(TITLE_KEY.to_owned(), current.title_v);
                }
                let input = EditInput {
                    owner: true,
                    workflow: &workflow,
                    types: &types,
                    plan: &settings,
                    links: &links,
                    schemas: &schemas,
                    // Only a card's own decisions lock its type, not its status history.
                    decision_history: work.plan_recorded.contains(&stored.id),
                    merge_target: None,
                    merge_chain: &[],
                };
                let request = EditRequest {
                    title: card.title.clone(),
                    fields: card.fields.clone(),
                    if_version,
                    force: false,
                };
                let decided = content::edit(registry, &input, &current, &request)
                    .map_err(|e| refused(e, &versions))?;
                (decided, current.title_v)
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
        let mut event = EventRow {
            kind: "content".into(),
            project_id: Some(project_id),
            plan_id: Some(plan.row.id),
            versions: Some(Value::Object(versions)),
            payload: Some(json!({ "op": "apply" })),
            ..EventRow::default()
        };
        match &card.stored {
            None => {
                event.card = Some(CardRef::New(inserted));
                event.to_state = Some(initial.clone());
                out.changes.push(Change::InsertCard {
                    id: Some(id),
                    code: card.code.clone(),
                    title: decided.card.title.clone(),
                    fields: Value::Object(decided.card.fields),
                    indexed,
                });
                out.changes.push(Change::Event(event));
                inserted += 1;
                out.diff.cards_added.push(card.code);
            }
            Some(stored) => {
                let changed = link_changes(&old, &links_of(&decided.card));
                if let (Some(changed), Some(p)) = (changed, event.payload.as_mut()) {
                    p["links"] = changed;
                }
                event.card = Some(CardRef::Id(stored.id));
                let title = (decided.card.title_v != old_title_v)
                    .then(|| i64::try_from(decided.card.title_v).map_err(|e| bug(e.to_string())))
                    .transpose()?
                    .map(|v| (decided.card.title.clone(), v));
                out.changes.push(Change::UpdateCard {
                    id: stored.id,
                    title,
                    fields: Value::Object(decided.card.fields),
                    indexed,
                });
                out.changes.push(Change::Event(event));
                out.diff.cards_changed.push(card.code);
            }
        }
    }
    Ok(added)
}

/// The type name `fields` sets, if any.
fn type_of(fields: &Map<String, Value>) -> Option<String> {
    fields
        .get("type")
        .and_then(|t| t.get("name"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// The links an edit added and removed, as an edit's event writes them; `None` when the
/// links only moved.
fn link_changes(old: &[Link], new: &[Link]) -> Option<Value> {
    let item = |l: &Link| json!({"to": l.to, "kind": l.kind.as_str()});
    let mut added: Vec<Value> = new.iter().filter(|l| !old.contains(l)).map(item).collect();
    let mut removed: Vec<Value> = old.iter().filter(|l| !new.contains(l)).map(item).collect();
    // A link stored twice is one link.
    for list in [&mut added, &mut removed] {
        let mut seen = Vec::new();
        list.retain(|l| {
            let new = !seen.contains(l);
            seen.push(l.clone());
            new
        });
    }
    (!added.is_empty() || !removed.is_empty())
        .then(|| json!({ "added": added, "removed": removed }))
}

/// The cards of the final state as link ends, read once each, with each plan's type
/// settings read once.
struct Ends<'a> {
    heads: &'a BTreeMap<i64, CardHead>,
    rows: &'a [&'a SchemaRow],
    decided: &'a [i64],
    types: BTreeMap<i64, TypeConfig>,
    ends: BTreeMap<i64, LinkEnd>,
}

impl Ends<'_> {
    /// Card `id` as a link end; `None` for no card of the project (a dangling link).
    fn get(&mut self, id: i64) -> Result<Option<LinkEnd>, Reject> {
        if let Some(end) = self.ends.get(&id) {
            return Ok(Some(end.clone()));
        }
        let Some(head) = self.heads.get(&id) else {
            return Ok(None);
        };
        if !self.types.contains_key(&head.plan_id) {
            let types = types_of(self.rows, Some(head.plan_id)).map_err(bug)?;
            self.types.insert(head.plan_id, types);
        }
        let end = end_with(head, &self.types[&head.plan_id], self.decided).map_err(bug)?;
        self.ends.insert(id, end.clone());
        Ok(Some(end))
    }
}

/// A card's `reserved` as the export writes it: left out, or the card's live numbers as
/// stored, is no change; issuing or releasing numbers through a file is not supported yet.
fn reserved_unchanged(
    work: &Snapshot,
    stored: Option<&CardHead>,
    sent: Option<&Value>,
    at: &str,
) -> Result<(), Reject> {
    let Some(sent) = sent.filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let live: Vec<Value> = stored
        .map(|s| {
            work.plan_reserved
                .iter()
                .filter(|(card, _, _)| *card == s.id)
                .map(|(_, namespace, value)| json!({"namespace": namespace, "value": value}))
                .collect()
        })
        .unwrap_or_default();
    if *sent == Value::Array(live) {
        return Ok(());
    }
    Err(invalid(
        &format!("{at}/reserved"),
        "changing reserved numbers is not supported yet",
    ))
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
            // `archived_at` is the export's: as stored it is no change, and archiving goes
            // through its own route. A merge left out is kept.
            let archived = card.stored.as_ref().is_some_and(|s| s.archived);
            if l.get("archived_at")
                .is_some_and(|a| a.is_null() == archived)
            {
                return Err(invalid(
                    &format!("{path}/archived_at"),
                    "an apply does not archive or unarchive a card; use card archive",
                ));
            }
            if l.get("merged_into")
                .is_some_and(|merge| *merge != stored_merge)
            {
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
    let group = object(links, &path, &["items"])?;
    let items = match group.get("items") {
        // A group with no list sets nothing, as on a create or an edit.
        None => {
            card.fields.remove("links");
            return Ok(());
        }
        Some(Value::Array(items)) => items.clone(),
        Some(_) => {
            return Err(invalid(
                &format!("{path}/items"),
                "expected a list of links",
            ));
        }
    };
    let mut resolved = Vec::new();
    for (j, mut item) in items.into_iter().enumerate() {
        if let Some(to) = item.get("to") {
            let id = to.as_str().and_then(|code| ids.get(code)).ok_or_else(|| {
                let message = match to {
                    // A link to a card that is gone, as the export writes it.
                    Value::Null => "a link to no card can only be left out",
                    _ => "expected the code of a card of the project",
                };
                invalid(&format!("{path}/items/{j}/to"), message)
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
