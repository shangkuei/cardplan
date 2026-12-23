//! Editing a card's content: the core decision run inside the store's transaction.

use super::changes;
use super::create::{refusal, target_codes};
use super::hooks::{add_inbox, decisions_of, groups_of, reads_decisions, reads_groups, writer_of};
use super::project::valid_title;
use super::refs;
use super::schema::undefined_refusal_of;
use super::status::{
    Refs, bug, card_of, data_schemas, edge_of, end_of, field_invalid, field_refused, indexed_paths,
    link_changes, plan_archived, refused_at, segment, types_of, workflows_of,
};
use super::write::App;
use crate::store::{
    Base, CardRef, Change, Decision, EventRow, Outcome, ReadPlan, Reject, SchemaRow, Scope,
    Snapshot, StoreError, WriteLogic, WriteRequest, WriteStore,
};
use cardplan_core::card::Card;
use cardplan_core::content::{self, EditInput, EditRequest, MergeTarget};
use cardplan_core::error::FieldReason;
use cardplan_core::module::{LinkGraph, LinkKind, Operation, PlanSettings, Registry, links_of};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// Edits the route's card: body `{title?, fields?, ifVersion, force?}`, where `fields`
/// holds `plan`, `type`, `links` (targets as codes of the project), `lifecycle`
/// (`merged_into` as a code of the project, or null), data schemas and the plugins the
/// card's type lists. Answers `{versions}` with the card's versions after the write.
pub async fn edit<S: WriteStore>(
    app: &App<S>,
    registry: &Registry,
    request: &WriteRequest,
) -> Result<Outcome, StoreError> {
    app.write(
        request,
        &EditLogic {
            registry,
            mode: Mode::Edit,
        },
    )
    .await
}

/// Adds (`add`) or removes one of the route card's links: body `{to, kind, ifVersion}`,
/// `to` a code of the project. Runs as an edit of `links.items` and writes a `link`
/// event. Answers `{versions}` like an edit.
pub async fn link<S: WriteStore>(
    app: &App<S>,
    registry: &Registry,
    request: &WriteRequest,
    add: bool,
) -> Result<Outcome, StoreError> {
    app.write(
        request,
        &EditLogic {
            registry,
            mode: Mode::Link { add },
        },
    )
    .await
}

/// A request body as sent, link targets still codes.
struct Body {
    title: Option<String>,
    fields: Map<String, Value>,
    if_version: BTreeMap<String, u64>,
    force: bool,
}

/// Parses the body. Unknown keys and wrong types are `field_invalid` at their path.
fn parse(body: &[u8]) -> Result<Body, Reject> {
    let value: Value = serde_json::from_slice(body).map_err(|_| field_invalid(""))?;
    let Value::Object(mut obj) = value else {
        return Err(field_invalid(""));
    };
    if let Some(key) = obj
        .keys()
        .find(|k| !["title", "fields", "ifVersion", "force"].contains(&k.as_str()))
    {
        return Err(field_refused(
            &format!("/{}", segment(key)),
            &FieldReason::Unknown,
        ));
    }
    let title = match obj.remove("title") {
        None => None,
        Some(Value::String(t)) if valid_title(&t) => Some(t.trim().to_owned()),
        Some(_) => {
            return Err(refused_at(
                "/title",
                json!({"reason": "invalid", "expected": "1 to 200 characters that show and hide nothing"}),
            ));
        }
    };
    let fields = match obj.remove("fields") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(f)) => f,
        Some(_) => return Err(field_invalid("/fields")),
    };
    let if_version = if_version_of(obj.remove("ifVersion"))?;
    let force = match obj.remove("force") {
        None => false,
        Some(Value::Bool(b)) => b,
        Some(_) => return Err(field_invalid("/force")),
    };
    Ok(Body {
        title,
        fields,
        if_version,
        force,
    })
}

/// The body's `ifVersion`: an object of versions, null the same as leaving it out.
pub(super) fn if_version_of(value: Option<Value>) -> Result<BTreeMap<String, u64>, Reject> {
    let mut if_version = BTreeMap::new();
    match value {
        None | Some(Value::Null) => {}
        Some(Value::Object(map)) => {
            for (key, v) in map {
                let v = v
                    .as_u64()
                    .ok_or_else(|| field_invalid(&format!("/ifVersion/{}", segment(&key))))?;
                if_version.insert(key, v);
            }
        }
        Some(_) => return Err(field_invalid("/ifVersion")),
    }
    Ok(if_version)
}

/// A link request body as sent, the target still a code.
struct LinkBody {
    to: String,
    kind: String,
    if_version: BTreeMap<String, u64>,
}

/// Parses a link request body. Unknown keys and wrong types are `field_invalid` at
/// their path.
fn parse_link(body: &[u8]) -> Result<LinkBody, Reject> {
    let value: Value = serde_json::from_slice(body).map_err(|_| field_invalid(""))?;
    let Value::Object(mut obj) = value else {
        return Err(field_invalid(""));
    };
    if let Some(key) = obj
        .keys()
        .find(|k| !["to", "kind", "ifVersion"].contains(&k.as_str()))
    {
        return Err(field_refused(
            &format!("/{}", segment(key)),
            &FieldReason::Unknown,
        ));
    }
    let Some(Value::String(to)) = obj.remove("to") else {
        return Err(field_invalid("/to"));
    };
    let kind = match obj.remove("kind") {
        Some(Value::String(k)) if LinkKind::parse(&k).is_some() => k,
        _ => return Err(field_invalid("/kind")),
    };
    Ok(LinkBody {
        to,
        kind,
        if_version: if_version_of(obj.remove("ifVersion"))?,
    })
}

/// The merge target the body names, as a code; `Ok(None)` when it names none or clears
/// the merge.
fn merge_code(fields: &Map<String, Value>) -> Result<Option<String>, Reject> {
    match fields.get("lifecycle").and_then(|l| l.get("merged_into")) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(code)) => Ok(Some(code.clone())),
        Some(_) => Err(field_invalid(MERGED_INTO)),
    }
}

const MERGED_INTO: &str = "/fields/lifecycle/merged_into";

/// The write an [`EditLogic`] runs.
#[derive(Debug, Clone, Copy)]
enum Mode {
    /// A content `PATCH`.
    Edit,
    /// Adding (`add`) or removing one link.
    Link { add: bool },
}

struct EditLogic<'a> {
    registry: &'a Registry,
    mode: Mode,
}

impl EditLogic<'_> {
    fn decide_inner(
        &self,
        snapshot: &Snapshot,
        request: &WriteRequest,
    ) -> Result<Result<Decision, Reject>, String> {
        let base = &snapshot.base;
        let Some(head) = base.card.as_ref() else {
            // As the store answers a missing card.
            let (status, code) = match base.auth.plans {
                Some(_) => (403, "out_of_scope"),
                None => (404, "not_found"),
            };
            return Ok(Err(Reject {
                status,
                code: code.into(),
                detail: Value::Null,
            }));
        };
        // Only the owner writes content; a session learns nothing about the body.
        if base.auth.scope == Scope::Session {
            return Ok(Err(Reject {
                status: 403,
                code: "out_of_scope".into(),
                detail: Value::Null,
            }));
        }
        if base.plan_archived {
            return Ok(Err(plan_archived()));
        }
        let parsed = match self.mode {
            Mode::Edit => parse(&request.body),
            Mode::Link { add } => match parse_link(&request.body) {
                Ok(link) => links_body(link, add, &card_of(head)?, snapshot),
                Err(reject) => Err(reject),
            },
        };
        let mut body = match parsed {
            Ok(body) => body,
            Err(reject) => return Ok(Err(reject)),
        };
        // A link request adds its link last: the only item a field check can blame on it.
        let added_at = match self.mode {
            Mode::Link { add: true } => body.fields["links"]["items"]
                .as_array()
                .and_then(|items| items.len().checked_sub(1)),
            _ => None,
        };
        // Link targets: codes of the project become ids, once, here. A link request
        // names its target by id already.
        let codes = match self.mode {
            Mode::Edit => match target_codes(&body.fields) {
                Ok(codes) => codes,
                Err(reject) => return Ok(Err(reject)),
            },
            Mode::Link { .. } => vec![],
        };
        for (i, code) in codes {
            let Some(card) = snapshot.cards.iter().find(|c| c.code == code) else {
                return Ok(Err(field_invalid(&format!("/fields/links/items/{i}/to"))));
            };
            body.fields["links"]["items"][i]["to"] = Value::from(card.id);
        }
        // The merge target too.
        let merge = match merge_code(&body.fields) {
            Ok(code) => code,
            Err(reject) => return Ok(Err(reject)),
        };
        let mut merge_target = None;
        if let Some(code) = merge {
            let Some(target) = snapshot.cards.iter().find(|c| c.code == code) else {
                return Ok(Err(field_invalid(MERGED_INTO)));
            };
            body.fields["lifecycle"]["merged_into"] = Value::from(target.id);
            merge_target = Some(target.id);
        }
        let id_of = |code: &str| {
            let card = snapshot.cards.iter().find(|c| c.code == code);
            card.map(|c| c.id)
        };
        if let Err(path) = refs::to_ids(self.registry, &mut body.fields, id_of) {
            return Ok(Err(field_invalid(&path)));
        }
        let card = card_of(head)?;
        let rows: Vec<&SchemaRow> = base.schemas.iter().chain(&snapshot.schemas).collect();
        let workflows = workflows_of(snapshot)?;
        let types = types_of(&rows, Some(head.plan_id))?;
        let new_type = body
            .fields
            .get("type")
            .and_then(|t| t.get("name"))
            .and_then(Value::as_str)
            .filter(|t| *t != head.type_name);
        let listed: Vec<(&str, &[String])> = [Some(head.type_name.as_str()), new_type]
            .into_iter()
            .flatten()
            .filter_map(|ty| types.get(ty).map(|d| (ty, d.schemas.as_slice())))
            .collect();
        // Stored type settings may list a schema that has no project layer: the card's
        // type, or the type it changes to.
        if let Some(reject) = undefined_refusal_of(&rows, listed.iter().copied()) {
            return Ok(Err(reject));
        }
        let mut names: Vec<String> = listed.iter().flat_map(|(_, n)| n.to_vec()).collect();
        names.sort();
        names.dedup();
        let schemas = data_schemas(&rows, Some(head.plan_id), &names)?;
        // Only the cards a link check looks at: the old and new targets and the sources of
        // incoming links. Cards further along are loaded to name a cycle, nothing more.
        let mut ends_of: Vec<i64> = links_of(&card).iter().map(|l| l.to).collect();
        ends_of.extend(snapshot.incoming.iter().map(|e| e.from));
        if let Some(items) = body
            .fields
            .get("links")
            .and_then(|l| l.get("items"))
            .and_then(Value::as_array)
        {
            ends_of.extend(
                items
                    .iter()
                    .filter_map(|i| i.get("to"))
                    .filter_map(Value::as_i64),
            );
        }
        let links = LinkGraph {
            ends: snapshot
                .cards
                .iter()
                .filter(|c| c.id != head.id && ends_of.contains(&c.id))
                .map(|c| end_of(c, &rows, &snapshot.decided))
                .collect::<Result<_, _>>()?,
            reachable: snapshot
                .edges
                .iter()
                .map(edge_of)
                .collect::<Result<_, _>>()?,
            incoming: snapshot
                .incoming
                .iter()
                .map(edge_of)
                .collect::<Result<_, _>>()?,
        };
        let plan = PlanSettings {
            lanes: snapshot.lanes.clone(),
            phases: snapshot.phases.clone(),
        };
        let decisions = decisions_of(snapshot);
        let groups = groups_of(snapshot);
        let input = EditInput {
            // Sessions were refused above; the core checks again.
            writer: writer_of(snapshot, request),
            workflows: &workflows,
            types: &types,
            plan: &plan,
            decisions: decisions.as_deref(),
            groups: groups.as_deref(),
            links: &links,
            refs: &refs::answers(self.registry, &EDITS, snapshot),
            schemas: &schemas,
            decision_history: snapshot.decision_history,
            merge_target: merge_target.and_then(|id| {
                let head = snapshot.cards.iter().find(|c| c.id == id)?;
                Some(MergeTarget {
                    id,
                    archived: head.archived,
                    plan_archived: snapshot.merge_plan_archived,
                })
            }),
            merge_chain: &snapshot.merge_chain,
        };
        let edit = EditRequest {
            title: body.title,
            fields: body.fields,
            if_version: body.if_version,
            force: body.force,
        };
        let decided = match content::edit(self.registry, &input, &card, &edit) {
            Ok(decided) => decided,
            Err(e) => {
                let mut known = snapshot.cards.clone();
                known.push(head.clone());
                let refs = Refs {
                    project: request.route.project.as_deref().unwrap_or_default(),
                    cards: &known,
                    plans: base.auth.plans.as_deref(),
                };
                let mut reject = refusal(e, &refs, &card.versions())?;
                if let Some(i) = added_at {
                    to_path(&mut reject, i);
                }
                return Ok(Err(reject));
            }
        };
        let all: Map<String, Value> = decided
            .card
            .versions()
            .iter()
            .map(|(k, v)| (k.clone(), Value::from(*v)))
            .collect();
        let response = json!({ "versions": all });
        if decided.versions.is_empty() && decided.inbox.is_empty() {
            // Nothing changes: no event, only the receipt.
            return Ok(Ok(Decision {
                changes: vec![],
                status: 200,
                response,
                claim_hash: None,
            }));
        }
        let mut indexed = indexed_paths(&schemas);
        indexed.extend(decided.index_rows.iter().map(|r| r.path.clone()));
        indexed.sort();
        indexed.dedup();
        let title = (decided.card.title_v != card.title_v)
            .then(|| -> Result<_, String> {
                let v = i64::try_from(decided.card.title_v).map_err(|e| e.to_string())?;
                Ok((decided.card.title.clone(), v))
            })
            .transpose()?;
        let mut payload = match self.mode {
            Mode::Edit => json!({ "op": "edit" }),
            Mode::Link { add } => json!({ "op": if add { "add" } else { "remove" } }),
        };
        // A write that only reorders the links adds and removes nothing.
        if let Some(changed) = link_changes(&links_of(&card), &links_of(&decided.card)) {
            payload["links"] = changed;
        }
        let (from, to) = (content::merge_of(&card), content::merge_of(&decided.card));
        if !content::same_merge(from, to) {
            payload["merged_into"] = json!({ "from": from, "to": to });
        }
        changes::record(&mut payload, &card, &decided.card);
        // An unmerge or a new type can move the card back to the start.
        let state = |c: &Card| {
            c.live("workflow")
                .and_then(|w| w.get("state"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let (from_state, to_state) = (state(&card), state(&decided.card));
        let moved = from_state != to_state;
        let versions: Map<String, Value> = decided
            .versions
            .iter()
            .map(|(k, v)| (k.clone(), Value::from(*v)))
            .collect();
        let mut changes = Vec::new();
        // An inbox item alone leaves the card and its audit as they are.
        if !decided.versions.is_empty() {
            changes.push(Change::UpdateCard {
                id: head.id,
                title,
                fields: Value::Object(decided.card.fields),
                indexed,
            });
        }
        changes.push(Change::Event(EventRow {
            kind: match self.mode {
                Mode::Edit => "content",
                Mode::Link { .. } => "link",
            }
            .into(),
            project_id: Some(head.project_id),
            plan_id: Some(head.plan_id),
            card: Some(CardRef::Id(head.id)),
            versions: Some(Value::Object(versions)),
            payload: Some(payload),
            flags: decided.forced.then(|| json!({ "force": true })),
            from_state: moved.then_some(from_state).flatten(),
            to_state: moved.then_some(to_state).flatten(),
            ..EventRow::default()
        }));
        add_inbox(&mut changes, CardRef::Id(head.id), decided.inbox);
        Ok(Ok(Decision {
            changes,
            status: 200,
            response,
            claim_hash: None,
        }))
    }
}

/// The operations an edit can turn out to be.
pub(super) const EDITS: [Operation; 4] = [
    Operation::Content,
    Operation::ChangeType,
    Operation::Merge,
    Operation::Unmerge,
];

impl WriteLogic for EditLogic<'_> {
    fn plan_reads(&self, base: &Base, request: &WriteRequest) -> ReadPlan {
        // A session, or a write into an archived plan, is refused whatever it sends, and a
        // body that does not parse is refused before it needs any reads (decide parses it
        // again first). None of them reads anything.
        let Some(head) = base.card.as_ref() else {
            return ReadPlan::default();
        };
        if base.auth.scope == Scope::Session || base.plan_archived {
            return ReadPlan::default();
        }
        let Ok(card) = card_of(head) else {
            return ReadPlan::default();
        };
        let targets: Vec<i64> = links_of(&card).iter().map(|l| l.to).collect();
        let body = match self.mode {
            Mode::Edit => parse(&request.body),
            Mode::Link { add } => {
                let Ok(link) = parse_link(&request.body) else {
                    return ReadPlan::default();
                };
                let mut reads = ReadPlan {
                    plan_decisions: reads_decisions(self.registry, &EDITS),
                    groups: reads_groups(self.registry, &EDITS),
                    // The current targets give the codes the new list is written in.
                    cards: targets,
                    codes: vec![link.to],
                    codes_reachable: add,
                    // Only the card's own links change: no rule looks at incoming links.
                    card_plans: true,
                    workflows: true,
                    plan_settings: true,
                    decisions: true,
                    decision_history: true,
                    ..ReadPlan::default()
                };
                refs::plan(self.registry, &EDITS, &Map::new(), Some(head), &mut reads);
                return reads;
            }
        };
        let Ok(body) = body else {
            return ReadPlan::default();
        };
        let mut reads = ReadPlan {
            plan_decisions: reads_decisions(self.registry, &EDITS),
            groups: reads_groups(self.registry, &EDITS),
            cards: targets,
            codes: target_codes(&body.fields)
                .unwrap_or_default()
                .into_iter()
                .map(|(_, c)| c)
                .chain(refs::codes(self.registry, &body.fields))
                .collect(),
            // The cycle path is only needed when links are written.
            codes_reachable: body.fields.get("links").is_some(),
            incoming: vec![head.id],
            card_plans: true,
            workflows: true,
            plan_settings: true,
            decisions: true,
            decision_history: true,
            merge_code: merge_code(&body.fields).ok().flatten(),
            ..ReadPlan::default()
        };
        refs::plan(self.registry, &EDITS, &body.fields, Some(head), &mut reads);
        reads
    }

    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        self.decide_inner(snapshot, request)
            .unwrap_or_else(|m| Err(bug(m)))
    }
}

/// The edit a link request stands for: the card's stored link items, kept as they are,
/// with the named link added or removed; the target code becomes an id here. Removing a
/// link that is not there leaves the list as it is. Items stored more than once are kept
/// once.
fn links_body(link: LinkBody, add: bool, card: &Card, snapshot: &Snapshot) -> Result<Body, Reject> {
    let to = snapshot
        .cards
        .iter()
        .find(|c| c.code == link.to)
        .filter(|c| add || c.id != card.id)
        .ok_or_else(|| field_invalid("/to"))?
        .id;
    let mut items: Vec<Value> = card
        .live("links")
        .and_then(|l| l.get("items"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let named = |item: &Value| {
        item.get("to").and_then(Value::as_i64) == Some(to)
            && item.get("kind").and_then(Value::as_str) == Some(link.kind.as_str())
    };
    let present = items.iter().any(named);
    // A write that changes the list keeps one copy of a link stored twice, so the
    // duplicate check looks at the request's link only. Adding a link already there
    // leaves the copies, and the check refuses it; removing one not there changes nothing.
    if add != present {
        let mut seen = Vec::new();
        items.retain(|item| {
            let key = item
                .get("to")
                .and_then(Value::as_i64)
                .zip(item.get("kind").and_then(Value::as_str).map(str::to_owned));
            let Some(key) = key else {
                return true;
            };
            let first = !seen.contains(&key);
            seen.push(key);
            first
        });
    }
    if add {
        items.push(json!({ "to": to, "kind": link.kind }));
    } else {
        items.retain(|item| !named(item));
    }
    let mut fields = Map::new();
    fields.insert("links".into(), json!({ "items": items }));
    Ok(Body {
        title: None,
        fields,
        if_version: link.if_version,
        force: false,
    })
}

/// Points a field refusal at item `i` of `links.items`, the request's own link, at
/// the request's `to`. Refusals of other items keep their path.
fn to_path(reject: &mut Reject, i: usize) {
    let item = format!("/fields/links/items/{i}");
    let at_item = |v: &Value| {
        v.as_str()
            .is_some_and(|p| p == item || p.starts_with(&format!("{item}/")))
    };
    if reject.code != "field_invalid" || !at_item(&reject.detail["path"]) {
        return;
    }
    reject.detail["path"] = Value::from("/to");
    if let Some(errors) = reject.detail["errors"].as_array_mut() {
        for e in errors.iter_mut().filter(|e| at_item(&e["path"])) {
            e["path"] = Value::from("/to");
        }
    }
}
