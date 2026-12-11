//! Editing a card's content: the core decision run inside the store's transaction.

use super::create::{refusal, target_codes};
use super::project::valid_title;
use super::status::{
    Refs, bug, card_of, data_schemas, edge_of, end_of, field_invalid, field_refused, indexed_paths,
    plan_archived, refused_at, segment, types_of, workflow_of,
};
use super::write::App;
use crate::store::{
    Base, CardRef, Change, Decision, EventRow, Outcome, ReadPlan, Reject, SchemaRow, Scope,
    Snapshot, StoreError, WriteLogic, WriteRequest, WriteStore,
};
use cardplan_core::content::{self, EditInput, EditRequest, MergeTarget};
use cardplan_core::error::FieldReason;
use cardplan_core::module::{LinkGraph, PlanSettings, Registry, links_of};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// Edits the route's card: body `{title?, fields?, ifVersion, force?}`, where `fields`
/// holds `plan`, `type`, `links` (targets as codes of the project), `lifecycle`
/// (`merged_into` as a code of the project, or null) and data schemas. Answers
/// `{versions}` with the card's versions after the write.
pub async fn edit<S: WriteStore>(
    app: &App<S>,
    registry: &Registry,
    request: &WriteRequest,
) -> Result<Outcome, StoreError> {
    app.write(request, &EditLogic { registry }).await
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
    let mut if_version = BTreeMap::new();
    match obj.remove("ifVersion") {
        // As with `fields`, null is the same as leaving it out.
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
    let force = match obj.remove("force") {
        None | Some(Value::Null) => false,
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

fn merged_into(card: &cardplan_core::card::Card) -> Option<i64> {
    card.live("lifecycle")
        .and_then(|l| l.get("merged_into"))
        .and_then(Value::as_i64)
}

struct EditLogic<'a> {
    registry: &'a Registry,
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
        let mut body = match parse(&request.body) {
            Ok(body) => body,
            Err(reject) => return Ok(Err(reject)),
        };
        // Link targets: codes of the project become ids, once, here.
        let codes = match target_codes(&body.fields) {
            Ok(codes) => codes,
            Err(reject) => return Ok(Err(reject)),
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
        let card = card_of(head)?;
        let rows: Vec<&SchemaRow> = base.schemas.iter().chain(&snapshot.schemas).collect();
        let workflow = workflow_of(snapshot)?;
        let types = types_of(&rows, Some(head.plan_id))?;
        let mut names: Vec<String> = Vec::new();
        let new_type = body
            .fields
            .get("type")
            .and_then(|t| t.get("name"))
            .and_then(Value::as_str);
        for ty in [Some(head.type_name.as_str()), new_type]
            .into_iter()
            .flatten()
        {
            names.extend(types.get(ty).map(|d| d.schemas.clone()).unwrap_or_default());
        }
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
        let input = EditInput {
            // Sessions were refused above; the core checks again.
            owner: base.auth.scope != Scope::Session,
            workflow: &workflow,
            types: &types,
            plan: &plan,
            links: &links,
            schemas: &schemas,
            decision_history: snapshot.decision_history,
            merge_target: merge_target.and_then(|id| {
                let head = snapshot.cards.iter().find(|c| c.id == id)?;
                Some(MergeTarget {
                    id,
                    archived: head.archived,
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
                return Ok(Err(refusal(e, &refs, &card.versions())?));
            }
        };
        let all: Map<String, Value> = decided
            .card
            .versions()
            .iter()
            .map(|(k, v)| (k.clone(), Value::from(*v)))
            .collect();
        let response = json!({ "versions": all });
        if decided.versions.is_empty() {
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
        let mut payload = json!({ "op": "edit" });
        let (old, new) = (links_of(&card), links_of(&decided.card));
        let item = |l: &cardplan_core::module::Link| json!({"to": l.to, "kind": l.kind.as_str()});
        let added: Vec<Value> = new.iter().filter(|l| !old.contains(l)).map(item).collect();
        let removed: Vec<Value> = old.iter().filter(|l| !new.contains(l)).map(item).collect();
        // A write that only reorders the links adds and removes nothing.
        if !added.is_empty() || !removed.is_empty() {
            payload["links"] = json!({ "added": added, "removed": removed });
        }
        let (from, to) = (merged_into(&card), merged_into(&decided.card));
        if from != to {
            payload["merged_into"] = json!({ "from": from, "to": to });
        }
        // An unmerge can move the card back to the start.
        let state = |c: &cardplan_core::card::Card| {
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
        Ok(Ok(Decision {
            changes: vec![
                Change::UpdateCard {
                    id: head.id,
                    title,
                    fields: Value::Object(decided.card.fields),
                    indexed,
                },
                Change::Event(EventRow {
                    kind: "content".into(),
                    project_id: Some(head.project_id),
                    plan_id: Some(head.plan_id),
                    card: Some(CardRef::Id(head.id)),
                    versions: Some(Value::Object(versions)),
                    payload: Some(payload),
                    from_state: moved.then_some(from_state).flatten(),
                    to_state: moved.then_some(to_state).flatten(),
                    ..EventRow::default()
                }),
            ],
            status: 200,
            response,
            claim_hash: None,
        }))
    }
}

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
        let Ok(body) = parse(&request.body) else {
            return ReadPlan::default();
        };
        let Ok(card) = card_of(head) else {
            return ReadPlan::default();
        };
        ReadPlan {
            cards: links_of(&card).iter().map(|l| l.to).collect(),
            codes: target_codes(&body.fields)
                .unwrap_or_default()
                .into_iter()
                .map(|(_, c)| c)
                .collect(),
            // The cycle path is only needed when links are written.
            codes_reachable: body.fields.get("links").is_some(),
            incoming: vec![head.id],
            card_plans: true,
            workflow: true,
            plan_settings: true,
            decisions: true,
            decision_history: true,
            merge_code: merge_code(&body.fields).ok().flatten(),
            ..ReadPlan::default()
        }
    }

    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        self.decide_inner(snapshot, request)
            .unwrap_or_else(|m| Err(bug(m)))
    }
}
