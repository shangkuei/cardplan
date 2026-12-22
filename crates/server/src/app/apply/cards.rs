//! The cards of a plan file, upserted by code in one batch. Every card is checked against
//! the batch's final state (the stored cards with the file's cards written over them,
//! new cards under the ids they get), so the result does not depend on the file's order.
//! Merges follow the merge rules over the final state's merges; numbers follow the
//! reservation rules, and the ones a file leaves out are kept.

use super::super::changes;
use super::super::create::refusal;
use super::super::edit::EDITS;
use super::super::hooks::{add_inbox, decisions_of, groups_of, writer_of};
use super::super::plan::reject;
use super::super::project::{MAX_TITLE_CHARS, valid_title};
use super::super::refs;
use super::super::reservation::{number, valid_namespace};
use super::super::schema::undefined_refusal_of;
use super::super::status::{
    Refs, card_of, data_schemas, end_with, indexed_paths, link_changes, segment, types_of,
    workflows_of,
};
use super::{Out, invalid, list, object, under};
use crate::store::index::card_ref;
use crate::store::{
    CardHead, CardRef, Change, EventRow, PlanDetail, Reject, SchemaRow, Snapshot, WriteRequest,
};
use cardplan_core::card::{Card, TITLE_KEY, valid_code};
use cardplan_core::content::{
    self, ContentError, CreateInput, CreateRequest, EditInput, EditRequest, MergeTarget,
};
use cardplan_core::module::{
    self, Edge, Link, LinkEnd, LinkGraph, Operation, PlanSettings, RECORD_DECISION, Registry,
    TypeConfig, builtin_schema, links_of,
};
use cardplan_core::workflow::StateClass;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// The keys of a card in a file.
const CARD_KEYS: [&str; 5] = ["code", "title", "versions", "fields", "reserved"];

/// Built-in schemas only the server writes: a file may not hold them.
const READ_ONLY: [&str; 3] = ["code", "workflow", "audit"];

/// A card of the file, its fields ready for the core (link targets as ids).
struct Sent {
    /// Its path in the file.
    at: String,
    code: String,
    title: Option<String>,
    fields: Map<String, Value>,
    /// The stored card with its code, if any.
    stored: Option<CardHead>,
    /// The merge the file changes to: the target's id, or null to unmerge.
    merge: Option<Value>,
    /// The numbers it names, `(namespace, value, key, index in its list)`.
    reserved: Vec<(String, String, String, usize)>,
    /// The versions the file holds for a stored card, if it gives any.
    versions: Option<BTreeMap<String, u64>>,
}

/// The `cards` part of a file, upserted by code in the route's plan.
/// Answers the heads of the cards it adds, for the rows after it that name cards.
pub(super) fn cards(
    registry: &Registry,
    work: &Snapshot,
    request: &WriteRequest,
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
        // Every refusal of a row names its card.
        let parsed = (|| -> Result<_, Reject> {
            // As on a create or an edit: stored trimmed. The stored title, as exported, is no
            // change even where today's rule would refuse it.
            let title = match b.get("title") {
                None => None,
                Some(Value::String(t)) if stored.as_ref().is_some_and(|s| s.title == *t) => None,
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
            // A stored card whose fields don't read refuses here, before anything indexes them.
            if let Some(s) = &stored {
                card_of(s).map_err(bug)?;
            }
            if stored.is_none() && title.is_none() {
                return Err(invalid(&format!("{at}/title"), "required"));
            }
            let live: Vec<&(i64, String, String, String)> = match &stored {
                Some(s) => work.plan_reserved.iter().filter(|r| r.0 == s.id).collect(),
                None => Vec::new(),
            };
            let reserved = numbers(b.get("reserved"), &at, &live)?;
            // A new card's versions are not read: a file may come from another plan.
            let versions = versions_of(b.get("versions"), &at)?.filter(|_| stored.is_some());
            Ok((title, fields, reserved, versions))
        })();
        let (title, fields, reserved, versions) = parsed.map_err(|r| named(r, &code))?;
        sent.push(Sent {
            at,
            code,
            title,
            fields,
            stored,
            merge: None,
            reserved,
            versions,
        });
    }
    // The file's order means nothing: cards are decided, and new ones numbered, by code.
    sent.sort_by(|a, b| a.code.cmp(&b.code));
    // Each number once in the file, by namespace and key: a repeat is blamed on the card
    // later by code, or later in its own list. A number its own card lists live counts
    // first: another card naming it is left to `reserve()`'s conflict, whatever the codes.
    // Any other number held already (live on a card that does not list it, or released)
    // named more than once answers 409 `conflict` (`reservation_taken`), blamed on the
    // first card by code that names it. As with every repeat, this check over all entries
    // comes before each card's own checks, so it answers even where that card, archived
    // or merged, would be refused for its mark. The first repeat met in code order answers.
    let live_here = |card: &Sent, namespace: &str, key: &str| {
        card.stored.as_ref().is_some_and(|s| {
            work.plan_reserved
                .iter()
                .any(|(c, ns, _, k)| *c == s.id && ns == namespace && k == key)
        })
    };
    let mut held = BTreeSet::new();
    let mut taken = BTreeSet::new();
    let mut outside: BTreeMap<(String, String), (String, &str)> = BTreeMap::new();
    for card in &sent {
        for (namespace, _, key, j) in &card.reserved {
            if live_here(card, namespace, key) && !held.insert((namespace.clone(), key.clone())) {
                return Err(named(
                    invalid(&format!("{}/reserved/{j}", card.at), "given twice"),
                    &card.code,
                ));
            }
        }
    }
    for card in &sent {
        for (namespace, _, key, j) in &card.reserved {
            let number = (namespace.clone(), key.clone());
            if held.contains(&number) {
                continue;
            }
            if work
                .numbers
                .iter()
                .any(|(n, _, _)| n.namespace == *namespace && n.key == *key)
            {
                if let Some((at, code)) = outside.get(&number) {
                    return Err(named(
                        reject(
                            409,
                            "conflict",
                            json!({ "constraint": "reservation_taken", "path": at }),
                        ),
                        code,
                    ));
                }
                outside.insert(
                    number,
                    (format!("{}/reserved/{j}", card.at), card.code.as_str()),
                );
                continue;
            }
            if !taken.insert(number) {
                return Err(named(
                    invalid(&format!("{}/reserved/{j}", card.at), "given twice"),
                    &card.code,
                ));
            }
        }
    }
    let next_id = work.next_card_id.ok_or_else(|| bug("no next card id"))?;
    let mut ids: BTreeMap<String, i64> =
        work.cards.iter().map(|c| (c.code.clone(), c.id)).collect();
    for (id, card) in (next_id..).zip(sent.iter().filter(|c| c.stored.is_none())) {
        ids.insert(card.code.clone(), id);
    }
    // Stored references name stored cards only, so a dangling id never reads as a new card.
    let codes: BTreeMap<i64, &str> = work.cards.iter().map(|c| (c.id, c.code.as_str())).collect();
    for card in &mut sent {
        let code = card.code.clone();
        prepare(registry, card, &ids, &codes).map_err(|r| named(r, &code))?;
    }

    let workflows = workflows_of(work).map_err(bug)?;
    let rows: Vec<&SchemaRow> = work.schemas.iter().collect();
    let types = types_of(&rows, Some(plan.row.id)).map_err(bug)?;
    let settings = PlanSettings {
        lanes: work.lanes.clone(),
        phases: work.phases.clone(),
    };
    let decisions = decisions_of(work);
    let groups = groups_of(work);
    let writer = writer_of(work, request);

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
                if let Some(name) = type_name.filter(|n| *n != head.type_name) {
                    // The state stays: a type that would move the card is refused below.
                    let new = workflows.of(Some(&name));
                    head.decides = new.has_state_rule(RECORD_DECISION);
                    head.type_name = name;
                }
                if let Some(items) = items {
                    head.fields["links"] = json!({ "items": items });
                }
                if let (Some(to), Some(f)) = (&card.merge, head.fields.as_object_mut()) {
                    let lifecycle = f.entry("lifecycle").or_insert_with(|| json!({}));
                    if !lifecycle.is_object() {
                        *lifecycle = json!({});
                    }
                    lifecycle["merged_into"] = to.clone();
                }
            }
            None => {
                let id = ids[&card.code];
                let type_name = type_name.unwrap_or_default();
                let follows = workflows.of(Some(&type_name));
                heads.insert(
                    id,
                    CardHead {
                        id,
                        code: card.code.clone(),
                        title: card.title.clone().unwrap_or_default(),
                        title_v: 1,
                        fields: json!({
                            "code": {"value": card.code},
                            "links": {"items": items.unwrap_or(Value::Array(vec![]))},
                            "workflow": {"state": follows.initial()},
                            "lifecycle": {"merged_into": card.merge.clone().unwrap_or(Value::Null)},
                        }),
                        project_id,
                        plan_id: plan.row.id,
                        type_name,
                        state: follows.initial().to_owned(),
                        // A workflow starts in an open state.
                        class: Some(StateClass::Open.as_str().to_owned()),
                        decides: follows.has_state_rule(RECORD_DECISION),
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
    // The merges of the final state, for the merge rules' loop check.
    let chain: Vec<(i64, i64)> = heads
        .values()
        .filter_map(|h| {
            let to = card_ref(h.fields.pointer("/lifecycle/merged_into")?)?;
            Some((h.id, to))
        })
        .collect();
    let merge_target = |to: &Value| {
        let id = to.as_i64()?;
        let head = heads.get(&id)?;
        Some(MergeTarget {
            id,
            archived: head.archived,
            plan_archived: work.archived_plans.contains(&head.plan_id),
        })
    };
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
    let references = refs::Graph::new(
        registry,
        &[&EDITS[..], &[Operation::Create]].concat(),
        &rows,
        &heads.values().collect::<Vec<_>>(),
        &sent.iter().map(|c| (ids[&c.code], &c.fields)).collect(),
    );
    let mut inserted = 0;
    for card in sent {
        let id = ids[&card.code];
        let old_type = card.stored.as_ref().map(|s| s.type_name.clone());
        let new_type = type_of(&card.fields).filter(|t| old_type.as_ref() != Some(t));
        let listed: Vec<(&str, &[String])> = [old_type.as_deref(), new_type.as_deref()]
            .into_iter()
            .flatten()
            .filter_map(|ty| types.get(ty).map(|d| (ty, d.schemas.as_slice())))
            .collect();
        // Stored type settings may list a schema that has no project layer: the card's
        // type, or the type the file changes it to. Refused as a create or an edit is.
        if let Some(r) = undefined_refusal_of(&rows, listed.iter().copied()) {
            return Err(named(r, &card.code));
        }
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
        let reads = references.answers(id);
        let mut names: Vec<String> = listed.iter().flat_map(|(_, n)| n.to_vec()).collect();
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
                // As an unmerge refused for an active card answers.
                Ok(mut r) if r.code == "card_active" => {
                    r.detail = json!({
                        "path": format!("{}/fields/lifecycle/merged_into", card.at),
                        "cards": [],
                        "message": match card.stored {
                            Some(_) => "an apply does not merge an active card (that clears its claim); use card edit --merged-into CODE --force",
                            None => "a new card that starts active is not merged by a file; add it, then use card edit --merged-into CODE --force",
                        },
                    });
                    named(r, &card.code)
                }
                Ok(r) => named(under(&card.at, r), &card.code),
                Err(m) => bug(m),
            }
        };
        let (decided, old_title_v) = match &card.stored {
            None => {
                let input = CreateInput {
                    writer,
                    project_id,
                    plan_id: plan.row.id,
                    workflows: &workflows,
                    types: &types,
                    plan: &settings,
                    decisions: decisions.as_deref(),
                    groups: groups.as_deref(),
                    links: &links,
                    refs: &reads,
                    schemas: &schemas,
                };
                let request = CreateRequest {
                    code: card.code.clone(),
                    title: card.title.clone().unwrap_or_default(),
                    fields: card.fields.clone(),
                };
                let created = content::create_as(registry, &input, &request, id)
                    .map_err(|e| refused(e, &BTreeMap::new()))?;
                // A new card merges as a stored one would, right after it is created.
                let decided = match card.merge.as_ref().filter(|to| !to.is_null()) {
                    None => created,
                    Some(to) => {
                        let versions = created.card.versions();
                        let input = EditInput {
                            writer,
                            workflows: &workflows,
                            types: &types,
                            plan: &settings,
                            decisions: decisions.as_deref(),
                            groups: groups.as_deref(),
                            links: &links,
                            refs: &reads,
                            schemas: &schemas,
                            decision_history: false,
                            merge_target: merge_target(to),
                            merge_chain: &chain,
                        };
                        let request = EditRequest {
                            title: None,
                            fields: Map::from_iter([(
                                "lifecycle".to_owned(),
                                json!({ "merged_into": to }),
                            )]),
                            if_version: BTreeMap::from([(
                                "lifecycle".to_owned(),
                                versions.get("lifecycle").copied().unwrap_or(0),
                            )]),
                            force: false,
                        };
                        let mut merged = content::edit(registry, &input, &created.card, &request)
                            .map_err(|e| refused(e, &versions))?;
                        // The create's rows with the merge's.
                        merged.index_rows.extend(created.index_rows);
                        merged.versions = merged.card.versions();
                        merged.inbox.splice(0..0, created.inbox);
                        merged
                    }
                };
                (decided, 0)
            }
            Some(stored) => {
                let current = card_of(stored).map_err(bug)?;
                let versions = current.versions();
                // First at the versions just read (always current), as with no versions
                // in the file; the file's versions are checked below.
                let mut if_version: BTreeMap<String, u64> = card
                    .fields
                    .keys()
                    .map(|k| (k.clone(), versions.get(k).copied().unwrap_or(0)))
                    .collect();
                if card.title.is_some() {
                    if_version.insert(TITLE_KEY.to_owned(), current.title_v);
                }
                let input = EditInput {
                    writer,
                    workflows: &workflows,
                    types: &types,
                    plan: &settings,
                    decisions: decisions.as_deref(),
                    groups: groups.as_deref(),
                    links: &links,
                    refs: &reads,
                    schemas: &schemas,
                    // Only a card's own decisions lock its type, not its status history.
                    decision_history: work.plan_recorded.contains(&stored.id),
                    merge_target: card.merge.as_ref().and_then(merge_target),
                    merge_chain: &chain,
                };
                let mut request = EditRequest {
                    title: card.title.clone(),
                    fields: card.fields.clone(),
                    if_version,
                    force: false,
                };
                let first = content::edit(registry, &input, &current, &request);
                // The versions the file holds: each key the entry names and the write
                // changes at the file's version, 0 for a group the file does not list. A
                // key the entry leaves as stored is not checked, so a file applies again
                // after its own apply; the workflow is not named (a write that moves it is
                // refused below as `card_active`). When the write is refused, each named key
                // whose content differs from the stored one is checked, so a stale file
                // answers the conflict rather than a refusal the core makes after its own
                // version check (links, merges, type rules).
                if let Some(file) = &card.versions {
                    let read = request.if_version.clone();
                    let changes = |k: &str| {
                        let sent = &card.fields[k];
                        let schema = schemas.iter().find(|s| s.name == k);
                        let sent = schema.map_or_else(|| sent.clone(), |s| s.stored_form(sent));
                        let merges = builtin_schema(k).is_some() || registry.plugin(k).is_some();
                        differs(&current, k, &sent, merges)
                    };
                    let checked: Vec<&String> = match &first {
                        Ok(decided) => read
                            .keys()
                            .filter(|k| decided.versions.contains_key(*k))
                            // A plugin may change its own group though the entry does not.
                            .filter(|k| registry.plugin(k).is_none() || changes(k))
                            .collect(),
                        Err(_) => read
                            .keys()
                            .filter(|k| *k == TITLE_KEY || changes(k))
                            .collect(),
                    };
                    let mut stale = false;
                    for key in checked {
                        let held = file.get(key).copied().unwrap_or(0);
                        if held != read[key] {
                            request.if_version.insert(key.clone(), held);
                            stale = true;
                        }
                    }
                    if stale {
                        // The core's check answers the conflict, with its mismatches.
                        let decided = content::edit(registry, &input, &current, &request)
                            .map_err(|e| refused(e, &versions))?;
                        return Err(bug(format!(
                            "card {} passed a stale version check: {:?}",
                            card.code, decided.versions
                        )));
                    }
                }
                let decided = first.map_err(|e| refused(e, &versions))?;
                (decided, current.title_v)
            }
        };
        // An apply does not touch status: a merge, an unmerge or a new type that would move
        // the card's workflow is refused, as the card's own edit does it.
        let moved = (card.stored.as_ref()).filter(|_| decided.versions.contains_key("workflow"));
        if let Some(stored) = moved {
            // Only a merge or unmerge moves an active card; a new type is refused there.
            let (field, message) = if stored.class.as_deref() == Some(StateClass::Active.as_str()) {
                (
                    "lifecycle/merged_into",
                    "an apply does not unmerge an active card (that moves it to the start); use card edit --unmerge",
                )
            } else {
                (
                    "type/name",
                    "an apply does not give a card a type whose workflow lacks its state (that moves it to the start); use card edit",
                )
            };
            return Err(named(
                Reject {
                    status: 422,
                    code: "card_active".into(),
                    detail: json!({
                        "path": format!("{}/fields/{field}", card.at),
                        "cards": [],
                        "message": message,
                    }),
                },
                &card.code,
            ));
        }
        if card.stored.is_some() && decided.versions.is_empty() && decided.inbox.is_empty() {
            reserve(work, &card, id, &heads, out)?;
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
                event.to_state = module::CardHead::of(&decided.card).state;
                if let (Some(to), Some(p)) =
                    (content::merge_of(&decided.card), event.payload.as_mut())
                {
                    p["merged_into"] = json!({ "from": null, "to": to });
                }
                out.changes.push(Change::InsertCard {
                    id: Some(id),
                    title: decided.card.title.clone(),
                    fields: Value::Object(decided.card.fields),
                    indexed,
                });
                out.changes.push(Change::Event(event));
                add_inbox(&mut out.changes, CardRef::New(inserted), decided.inbox);
                inserted += 1;
                out.diff.cards_added.push(card.code.clone());
            }
            Some(stored) => {
                let current = card_of(stored).map_err(bug)?;
                if let Some(p) = event.payload.as_mut() {
                    if let Some(changed) = link_changes(&old, &links_of(&decided.card)) {
                        p["links"] = changed;
                    }
                    let (from, to) = (
                        content::merge_of(&current),
                        content::merge_of(&decided.card),
                    );
                    if !content::same_merge(from, to) {
                        p["merged_into"] = json!({ "from": from, "to": to });
                    }
                    changes::record(p, &current, &decided.card);
                }
                event.card = Some(CardRef::Id(stored.id));
                let title = (decided.card.title_v != old_title_v)
                    .then(|| i64::try_from(decided.card.title_v).map_err(|e| bug(e.to_string())))
                    .transpose()?
                    .map(|v| (decided.card.title.clone(), v));
                // An inbox item alone leaves the card as it is.
                if !decided.versions.is_empty() {
                    out.changes.push(Change::UpdateCard {
                        id: stored.id,
                        title,
                        fields: Value::Object(decided.card.fields),
                        indexed,
                    });
                    out.diff.cards_changed.push(card.code.clone());
                }
                out.changes.push(Change::Event(event));
                add_inbox(&mut out.changes, CardRef::Id(stored.id), decided.inbox);
            }
        }
        // After the card's insert, so a new card's numbers name a card.
        reserve(work, &card, id, &heads, out)?;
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

/// Whether a group sent for `card` differs from the stored one: in any field it sends when
/// its fields merge (`merges`: a built-in or a plugin's), else as a whole.
fn differs(card: &Card, name: &str, sent: &Value, merges: bool) -> bool {
    let stored = card.live(name).cloned().unwrap_or(Value::Null);
    let field = |v: &Value, f: &str| v.get(f).cloned().unwrap_or(Value::Null);
    match sent {
        Value::Object(m) if merges => m.iter().any(|(f, v)| field(&stored, f) != *v),
        _ => {
            let mut stored = stored;
            if let Value::Object(m) = &mut stored {
                m.remove("_v");
            }
            stored != *sent
        }
    }
}

/// A card's `versions` in a file: a mapping of version keys to whole numbers, or
/// nothing (left out or null). Its shape is checked on a new card too.
fn versions_of(value: Option<&Value>, at: &str) -> Result<Option<BTreeMap<String, u64>>, Reject> {
    let path = format!("{at}/versions");
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(m)) => m
            .iter()
            .map(|(k, v)| {
                v.as_u64().map(|v| (k.clone(), v)).ok_or_else(|| {
                    invalid(&format!("{path}/{}", segment(k)), "expected a whole number")
                })
            })
            .collect::<Result<_, _>>()
            .map(Some),
        Some(_) => Err(invalid(&path, "expected a mapping")),
    }
}

/// The numbers a card's `reserved` names, as a reservation takes them: each once in the
/// file. Left out or null names none.
fn numbers(
    value: Option<&Value>,
    at: &str,
    live: &[&(i64, String, String, String)],
) -> Result<Vec<(String, String, String, usize)>, Reject> {
    let items = match value {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(v) => list(v, &format!("{at}/reserved"))?,
    };
    let mut out = Vec::new();
    for (j, item) in items.iter().enumerate() {
        let path = format!("{at}/reserved/{j}");
        let n = object(item, &path, &["namespace", "value"])?;
        let text = |k: &str| n.get(k).and_then(Value::as_str);
        // The card's live number as stored (as exported) is no change, even where
        // today's rules would refuse it.
        if let Some((_, ns, value, key)) = live.iter().find(|(_, ns, v, _)| {
            text("namespace") == Some(ns) && text("value").map(str::trim) == Some(v)
        }) {
            out.push((ns.clone(), value.clone(), key.clone(), j));
            continue;
        }
        let Some(namespace) = n
            .get("namespace")
            .and_then(Value::as_str)
            .filter(|ns| valid_namespace(ns))
        else {
            return Err(invalid(
                &format!("{path}/namespace"),
                "expected a lowercase letter, then lowercase letters, digits or -",
            ));
        };
        let Some((value, key)) = n.get("value").and_then(Value::as_str).and_then(number) else {
            return Err(invalid(
                &format!("{path}/value"),
                "expected a number that shows, as text",
            ));
        };
        // The same number written another way: a number keeps how it was written.
        if live
            .iter()
            .any(|(_, ns, _, k)| ns == namespace && *k == key)
        {
            return Err(invalid(
                &format!("{path}/value"),
                "the card holds this number written another way; a file does not rewrite it",
            ));
        }
        out.push((namespace.to_owned(), value, key, j));
    }
    Ok(out)
}

/// Reserves `card`'s numbers it does not hold live yet, as a reservation does: a number
/// held already (live on another card, or released) is the store's 409 `conflict`
/// (`reservation_taken`); numbers the file leaves out are kept. A card archived or merged
/// in the batch's final state takes no new number.
fn reserve(
    work: &Snapshot,
    card: &Sent,
    id: i64,
    heads: &BTreeMap<i64, CardHead>,
    out: &mut Out,
) -> Result<(), Reject> {
    let new: Vec<&(String, String, String, usize)> = card
        .reserved
        .iter()
        .filter(|(namespace, _, key, _)| {
            !work
                .plan_reserved
                .iter()
                .any(|(c, ns, _, k)| *c == id && ns == namespace && k == key)
        })
        .collect();
    if new.is_empty() {
        return Ok(());
    }
    let head = heads
        .get(&id)
        .ok_or_else(|| bug("a card of the file is not loaded"))?;
    let mark = if head.archived {
        Some("card_archived")
    } else if super::super::card::merged(head) {
        Some("card_merged")
    } else {
        None
    };
    if let Some(code) = mark {
        return Err(named(
            Reject {
                status: 422,
                code: code.into(),
                detail: json!({ "path": format!("{}/reserved", card.at) }),
            },
            &card.code,
        ));
    }
    // Taken already, live on another card or released: never moved.
    for (namespace, _, key, j) in &new {
        if work
            .numbers
            .iter()
            .any(|(n, _, _)| n.namespace == *namespace && n.key == *key)
        {
            return Err(named(
                reject(
                    409,
                    "conflict",
                    json!({
                        "constraint": "reservation_taken",
                        "path": format!("{}/reserved/{j}", card.at),
                    }),
                ),
                &card.code,
            ));
        }
    }
    for (namespace, value, key, _) in new {
        out.changes.push(Change::Reserve {
            card: id,
            namespace: namespace.clone(),
            value: value.clone(),
            key: key.clone(),
        });
        out.changes.push(Change::Event(EventRow {
            kind: "reservation".into(),
            project_id: Some(head.project_id),
            plan_id: Some(head.plan_id),
            card: Some(CardRef::Id(id)),
            payload: Some(json!({ "reserved": {"namespace": namespace, "value": value} })),
            ..EventRow::default()
        }));
        out.diff
            .cards_reserved
            .push(json!({"card": card.code, "namespace": namespace, "value": value}));
    }
    Ok(())
}

/// `card`'s fields as the core takes them: the read-only groups refused, the plan's
/// placement left out, the lifecycle checked and kept only for a merge it changes (into
/// [`Sent::merge`], the target as an id), and link targets turned from codes into ids.
/// Links and a merge given as stored are left out.
fn prepare(
    registry: &Registry,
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
        .and_then(card_ref)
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
            // A merge as stored (as the export writes it) is no change; another names a
            // card of the project, or null to unmerge.
            if let Some(merge) = l.get("merged_into").filter(|m| **m != stored_merge) {
                let to = match merge {
                    Value::Null => Value::Null,
                    Value::String(code) if ids.contains_key(code) => Value::from(ids[code]),
                    _ => {
                        return Err(invalid(
                            &format!("{path}/merged_into"),
                            "expected the code of a card of the project, or null",
                        ));
                    }
                };
                card.merge = Some(to.clone());
                if card.stored.is_some() {
                    card.fields
                        .insert("lifecycle".into(), json!({ "merged_into": to }));
                }
            }
        }
    }
    if let Some(stored) = &card.stored {
        refs::keep_dangling(registry, &mut card.fields, stored, |id| {
            codes.contains_key(&id)
        });
    }
    refs::to_ids(registry, &mut card.fields, |code| ids.get(code).copied()).map_err(|path| {
        invalid(
            &format!("{}{path}", card.at),
            "expected the code of a card of the project, or null",
        )
    })?;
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
