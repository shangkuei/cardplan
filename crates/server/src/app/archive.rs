//! Archiving and unarchiving a card: the core decision run inside the store's transaction.

use super::create::refusal;
use super::hooks::{add_inbox, decisions_of, groups_of, reads_decisions, reads_groups, writer_of};
use super::refs;
use super::schema::undefined_refusal;
use super::status::{
    Refs, bug, card_of, data_schemas, edge_of, end_of, field_invalid, field_refused, indexed_paths,
    plan_archived, segment, types_of, workflow_of,
};
use super::write::App;
use crate::store::{
    Base, CardRef, Change, Decision, EventRow, Outcome, ReadPlan, Reject, SchemaRow, Scope,
    Snapshot, StoreError, WriteLogic, WriteRequest, WriteStore,
};
use cardplan_core::card::Card;
use cardplan_core::content::{self, ArchiveInput, ArchiveRequest};
use cardplan_core::error::FieldReason;
use cardplan_core::module::{CardHead, LinkGraph, Operation, PlanSettings, Registry, links_of};
use cardplan_core::workflow::StateClass;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// Archives (`archived`) or unarchives the route's card: body `{ifVersion: {lifecycle},
/// force?}`. Answers `{versions}` with the card's versions after the write.
pub async fn archive<S: WriteStore>(
    app: &App<S>,
    registry: &Registry,
    request: &WriteRequest,
    archived: bool,
) -> Result<Outcome, StoreError> {
    app.write(request, &ArchiveLogic { registry, archived })
        .await
}

struct Body {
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
        .find(|k| !["ifVersion", "force"].contains(&k.as_str()))
    {
        return Err(field_refused(
            &format!("/{}", segment(key)),
            &FieldReason::Unknown,
        ));
    }
    let mut if_version = BTreeMap::new();
    match obj.remove("ifVersion") {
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
        None => false,
        Some(Value::Bool(b)) => b,
        Some(_) => return Err(field_invalid("/force")),
    };
    Ok(Body { if_version, force })
}

struct ArchiveLogic<'a> {
    registry: &'a Registry,
    archived: bool,
}

impl ArchiveLogic<'_> {
    fn op(&self) -> Operation {
        match self.archived {
            true => Operation::Archive,
            false => Operation::Unarchive,
        }
    }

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
        // Only the owner archives; a session learns nothing about the body.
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
        let body = match parse(&request.body) {
            Ok(body) => body,
            Err(reject) => return Ok(Err(reject)),
        };
        let card = card_of(head)?;
        let rows: Vec<&SchemaRow> = base.schemas.iter().chain(&snapshot.schemas).collect();
        let workflow = workflow_of(snapshot, &head.type_name)?;
        let types = types_of(&rows, Some(head.plan_id))?;
        // The card's indexed data paths, so the index keeps them.
        let applied = types
            .get(&head.type_name)
            .map(|d| d.schemas.clone())
            .unwrap_or_default();
        // Stored type settings may list a schema that has no project layer.
        if let Some(reject) = undefined_refusal(&rows, &head.type_name, &applied) {
            return Ok(Err(reject));
        }
        let schemas = data_schemas(&rows, Some(head.plan_id), &applied)?;
        // The cards a link check looks at: archiving checks the sources of incoming
        // links, unarchiving the card's own targets. A closed card (done or merged) stays
        // closed, so no link rule looks at either side and neither is loaded.
        let closed = content::merge_of(&card).is_some()
            || CardHead::of(&card)
                .state
                .and_then(|s| workflow.class_of(&s))
                == Some(StateClass::Done);
        let ends_of: Vec<i64> = match (closed, self.archived) {
            (true, _) => vec![],
            (false, true) => snapshot.incoming.iter().map(|e| e.from).collect(),
            (false, false) => links_of(&card).iter().map(|l| l.to).collect(),
        };
        let links = LinkGraph {
            ends: snapshot
                .cards
                .iter()
                .filter(|c| c.id != head.id && ends_of.contains(&c.id))
                .map(|c| end_of(c, &rows, &snapshot.decided))
                .collect::<Result<_, _>>()?,
            reachable: vec![],
            incoming: snapshot
                .incoming
                .iter()
                .filter(|_| !closed)
                .map(edge_of)
                .collect::<Result<_, _>>()?,
        };
        let plan = PlanSettings {
            lanes: snapshot.lanes.clone(),
            phases: snapshot.phases.clone(),
        };
        let decisions = decisions_of(snapshot);
        let groups = groups_of(snapshot);
        let input = ArchiveInput {
            // Sessions were refused above; the core checks again.
            writer: writer_of(snapshot, request),
            workflow: &workflow,
            types: &types,
            plan: &plan,
            decisions: decisions.as_deref(),
            groups: groups.as_deref(),
            links: &links,
            refs: &refs::answers(self.registry, &[self.op()], snapshot),
            schemas: &schemas,
        };
        let archive = ArchiveRequest {
            archived: self.archived,
            if_version: body.if_version,
            force: body.force,
        };
        let decided = match content::archive(self.registry, &input, &card, &archive) {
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
            // Already as asked: no event, only the receipt.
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
        let op = if self.archived {
            "archive"
        } else {
            "unarchive"
        };
        let mut changes = vec![
            Change::UpdateCard {
                id: head.id,
                title: None,
                fields: Value::Object(decided.card.fields),
                indexed,
            },
            Change::Event(EventRow {
                kind: "content".into(),
                project_id: Some(head.project_id),
                plan_id: Some(head.plan_id),
                card: Some(CardRef::Id(head.id)),
                versions: Some(Value::Object(versions)),
                payload: Some(json!({ "op": op })),
                flags: decided.forced.then(|| json!({ "force": true })),
                from_state: moved.then_some(from_state).flatten(),
                to_state: moved.then_some(to_state).flatten(),
                ..EventRow::default()
            }),
        ];
        add_inbox(&mut changes, CardRef::Id(head.id), decided.inbox);
        Ok(Ok(Decision {
            changes,
            status: 200,
            response,
            claim_hash: None,
        }))
    }
}

impl WriteLogic for ArchiveLogic<'_> {
    fn plan_reads(&self, base: &Base, request: &WriteRequest) -> ReadPlan {
        // A session, or a write into an archived plan, is refused whatever it sends.
        let Some(head) = base.card.as_ref() else {
            return ReadPlan::default();
        };
        if base.auth.scope == Scope::Session || base.plan_archived {
            return ReadPlan::default();
        }
        // A malformed body is refused before anything is read.
        if parse(&request.body).is_err() {
            return ReadPlan::default();
        }
        let Ok(card) = card_of(head) else {
            return ReadPlan::default();
        };
        // Archiving checks who still depends on the card; unarchiving checks its targets.
        let (cards, incoming) = if self.archived {
            (vec![], vec![head.id])
        } else {
            (links_of(&card).iter().map(|l| l.to).collect(), vec![])
        };
        let mut reads = ReadPlan {
            plan_decisions: reads_decisions(self.registry, &[self.op()]),
            groups: reads_groups(self.registry, &[self.op()]),
            cards,
            incoming,
            card_plans: true,
            workflows: true,
            plan_settings: true,
            decisions: true,
            ..ReadPlan::default()
        };
        refs::plan(
            self.registry,
            &[self.op()],
            &Map::new(),
            Some(head),
            &mut reads,
        );
        reads
    }

    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        self.decide_inner(snapshot, request)
            .unwrap_or_else(|m| Err(bug(m)))
    }
}
