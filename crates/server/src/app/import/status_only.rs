//! `POST /api/v1/import/artifact/{project}?statusOnly=1&plan=PLAN`: the states and notes
//! of a plan's cards from an artifact snapshot, written into cards that are untouched.

use super::super::hooks::{decisions_of, groups_of, reads_decisions, reads_groups, writer_of};
use super::super::refs;
use super::super::schema::undefined_refusal;
use super::super::status::{
    bug, card_of, data_schemas, end_of, error_detail, field_invalid, indexed_paths, types_of,
    workflows_of,
};
use super::super::write::App;
use super::{ACTOR, issue, refused, reject};
use crate::store::{
    Base, CardHead, CardRef, Change, Decision, EventRow, Outcome, ReadPlan, Reject, SchemaRow,
    Scope, Snapshot, StoreError, WriteLogic, WriteRequest, WriteStore,
};
use cardplan_core::import::{self, Import, PlanImport};
use cardplan_core::module::{
    Edge, Effect, InboxKind, LinkGraph, LinkKind, Operation, PlanSettings, Registry,
};
use cardplan_core::schema::DataSchema;
use cardplan_core::status::{self, Auth, ClaimKeys, ImportedStatus, StatusError, StatusInput};
use serde_json::{Map, Value, json};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

/// Writes the states and notes of the route plan's cards from the snapshot plan of the
/// same slug. Every card of the plan must still be in its initial state, unclaimed,
/// with no status event and no recorded decision (422 `not_clean` otherwise); no
/// transition, readiness, gate or PR rule is checked, and a decision card finished in
/// the source needs a note and records its decision. Answers 200 with the counts and
/// the mapping's review list for the plan.
pub async fn status_only<S: WriteStore>(
    app: &App<S>,
    registry: &Registry,
    request: &WriteRequest,
) -> Result<Outcome, StoreError> {
    // Mapped before the write takes the database lock, as for a whole import.
    let checked = check(registry, request);
    let logic = StatusOnly {
        registry,
        checked: &checked,
    };
    app.write(request, &logic).await
}

struct StatusOnly<'a> {
    registry: &'a Registry,
    /// The mapped snapshot and the index of the route plan in it, or the issues.
    checked: &'a Result<(Import, usize), Vec<Value>>,
}

fn check(registry: &Registry, request: &WriteRequest) -> Result<(Import, usize), Vec<Value>> {
    let route = request.route.project.as_deref().unwrap_or_default();
    let plan = request.route.plan.as_deref().unwrap_or_default();
    let Ok(value) = serde_json::from_slice::<Value>(&request.body) else {
        return Err(vec![issue("", "invalid", "a JSON object")]);
    };
    let import = import::map(&value, &registry.plugin_names()).map_err(|issues| {
        issues
            .iter()
            .map(|i| issue(&i.path, i.reason, i.detail.clone()))
            .collect::<Vec<_>>()
    })?;
    if import.project != route {
        return Err(vec![issue(
            "/project",
            "invalid",
            format!("the snapshot is for {}, not {route}", import.project),
        )]);
    }
    let Some(index) = import.plans.iter().position(|p| p.slug == plan) else {
        return Err(vec![issue(
            "/plans",
            "invalid",
            format!("the snapshot has no plan {plan}"),
        )]);
    };
    Ok((import, index))
}

impl StatusOnly<'_> {
    fn decide_inner(
        &self,
        snapshot: &Snapshot,
        request: &WriteRequest,
    ) -> Result<Result<Decision, Reject>, String> {
        let base = &snapshot.base;
        if base.auth.scope == Scope::Session {
            return Ok(Err(reject(403, "out_of_scope", Value::Null)));
        }
        if base.plan_archived {
            return Ok(Err(super::super::status::plan_archived()));
        }
        let (import, index) = match self.checked {
            Ok(checked) => checked,
            Err(issues) => return Ok(Err(refused(issues.clone()))),
        };
        let plan = &import.plans[*index];
        let plan_id = base.plan.ok_or("a status-only import without a plan")?;
        let project_id = base.auth.project_id.ok_or("an import without a project")?;
        let at = format!("/plans/{index}/collections/cards");

        // Every source card names a card of the plan.
        let heads: BTreeMap<&str, _> = snapshot
            .cards
            .iter()
            .filter(|c| c.plan_id == plan_id)
            .map(|c| (c.code.as_str(), c))
            .collect();
        let unknown: Vec<Value> = plan
            .cards
            .iter()
            .filter(|c| !heads.contains_key(c.code.as_str()))
            .map(|c| {
                issue(
                    &format!("{at}/{}/id", c.index),
                    "unknown_card",
                    format!("no card {} in plan {}", c.code, plan.slug),
                )
            })
            .collect();
        if !unknown.is_empty() {
            return Ok(Err(refused(unknown)));
        }

        // Only untouched cards take a source status: in the initial state with no note,
        // no claim, no status event and no recorded decision. Listed in id order.
        let workflows = workflows_of(snapshot)?;
        let set = |h: &CardHead, key: &str| {
            h.fields
                .pointer(&format!("/workflow/{key}"))
                .is_some_and(|v| !v.is_null() && v != "")
        };
        let touched: Vec<&str> = snapshot
            .cards
            .iter()
            .filter(|c| c.plan_id == plan_id)
            .filter(|h| {
                h.state != workflows.of(Some(&h.type_name)).initial()
                    || set(h, "claim_hash")
                    || set(h, "note")
                    || snapshot.plan_history.contains(&h.id)
            })
            .map(|h| h.code.as_str())
            .collect();
        if !touched.is_empty() {
            return Ok(Err(reject(422, "not_clean", json!({ "cards": touched }))));
        }

        let rows: Vec<&SchemaRow> = base.schemas.iter().chain(&snapshot.schemas).collect();
        let types = types_of(&rows, Some(plan_id))?;
        // The links of the plan's cards, both ways, from the stored links of the project's
        // cards; no gate or readiness is checked, so no other card is needed.
        let ids: BTreeSet<i64> = heads.values().map(|h| h.id).collect();
        let mut incoming = Vec::new();
        let mut linked = BTreeSet::new();
        for c in &snapshot.cards {
            let items = c.fields.pointer("/links/items").and_then(Value::as_array);
            for item in items.into_iter().flatten() {
                let to = item.get("to").and_then(Value::as_i64);
                let kind = item.get("kind").and_then(Value::as_str);
                // Items that do not parse are left out, as a card's own links read them.
                let (Some(to), Some(kind)) = (to, kind.and_then(LinkKind::parse)) else {
                    continue;
                };
                if ids.contains(&c.id) {
                    linked.insert(to);
                }
                if ids.contains(&to) {
                    incoming.push(Edge {
                        from: c.id,
                        to,
                        kind,
                    });
                    linked.insert(c.id);
                }
            }
        }
        incoming.sort();
        incoming.dedup();
        let ends = snapshot
            .cards
            .iter()
            .filter(|c| linked.contains(&c.id))
            .map(|c| end_of(c, &rows, &snapshot.decided))
            .collect::<Result<_, _>>()?;
        let links = LinkGraph {
            ends,
            reachable: vec![],
            incoming,
        };
        let auth = Auth {
            token_valid: true,
            project_in_scope: true,
            plans: None,
        };
        // The import issues no claim; the core never reads these.
        let claims = ClaimKeys {
            presented: None,
            issue_id: String::new(),
            issue_hash: String::new(),
        };
        let settings = PlanSettings {
            lanes: snapshot.lanes.clone(),
            phases: snapshot.phases.clone(),
        };
        let decisions = decisions_of(snapshot);
        let groups = groups_of(snapshot);
        let mut references = refs::Graph::new(
            self.registry,
            &[Operation::Status],
            &rows,
            &snapshot.cards.iter().collect::<Vec<_>>(),
            &BTreeMap::new(),
        );
        // Each card is checked with the others in their source states. One the workflow
        // lacks refuses its own card below.
        for card in &plan.cards {
            if let Some(to) = card.state.as_deref() {
                let head = &heads[card.code.as_str()];
                let workflow = workflows.of(Some(&head.type_name));
                references.moves(head.id, to, workflow.class_of(to));
            }
        }
        let mut changes = Vec::new();
        let mut refusals = Vec::new();
        let (mut written, mut events) = (0, 0_usize);
        let mut recorded = Vec::new();
        // The merged data schemas of each type, read once.
        let mut type_schemas: BTreeMap<&str, Result<Vec<DataSchema>, Reject>> = BTreeMap::new();
        for card in &plan.cards {
            let Some(to) = &card.state else { continue };
            let head = heads[card.code.as_str()];
            let stored = card_of(head)?;
            let schemas = match type_schemas.entry(head.type_name.as_str()) {
                Entry::Occupied(e) => e.into_mut(),
                Entry::Vacant(e) => {
                    let applied: Vec<String> = types
                        .get(&head.type_name)
                        .map(|d| d.schemas.clone())
                        .unwrap_or_default();
                    // Stored type settings may list a schema with no project layer.
                    let schemas = match undefined_refusal(&rows, &head.type_name, &applied) {
                        Some(refusal) => Err(refusal),
                        None => Ok(data_schemas(&rows, Some(plan_id), &applied)?),
                    };
                    e.insert(schemas)
                }
            };
            let schemas = match schemas {
                Ok(schemas) => &*schemas,
                Err(refusal) => {
                    refusals.push(issue(
                        &format!("{at}/{}", card.index),
                        &refusal.code,
                        refusal.detail.clone(),
                    ));
                    continue;
                }
            };
            let data: Vec<&DataSchema> = schemas.iter().collect();
            let input = StatusInput {
                auth: &auth,
                writer: writer_of(snapshot, request),
                card: Some(&stored),
                workflow: workflows.of(Some(&head.type_name)),
                types: &types,
                links: &links,
                refs: &references.answers(head.id),
                plan: Some(&settings),
                decisions: decisions.as_deref(),
                groups: groups.as_deref(),
                data: &data,
                claims: &claims,
            };
            let source = ImportedStatus {
                to: to.clone(),
                note: card.note.clone(),
            };
            let mut decided = match status::import(self.registry, &input, &source) {
                Ok(decided) => decided,
                Err(StatusError::Bug(m)) => return Err(format!("card {}: {m}", card.code)),
                Err(e) => {
                    refusals.push(issue(
                        &format!("{at}/{}", card.index),
                        e.code(),
                        detail(&e, snapshot),
                    ));
                    continue;
                }
            };
            let Some(event) = decided.event.take() else {
                continue;
            };
            let mut fields = decided.card.fields.clone();
            if let Some(time) = &card.at {
                fields.insert(
                    "audit".into(),
                    json!({"updated_at": time, "updated_by": ACTOR}),
                );
            }
            let mut indexed = indexed_paths(schemas);
            indexed.extend(decided.index_rows.iter().map(|r| r.path.clone()));
            indexed.sort();
            indexed.dedup();
            // Effects alone leave the card and its audit as they are.
            if decided.card != stored {
                changes.push(Change::UpdateCard {
                    id: head.id,
                    title: None,
                    fields: Value::Object(fields),
                    indexed,
                });
            }
            let versions: Map<String, Value> = decided
                .card
                .versions()
                .iter()
                .map(|(k, v)| (k.clone(), Value::from(*v)))
                .collect();
            let event_index = events;
            events += 1;
            changes.push(Change::Event(EventRow {
                seq: i64::try_from(event_index).map_err(|e| e.to_string())?,
                kind: "status".into(),
                project_id: Some(project_id),
                plan_id: Some(plan_id),
                card: Some(CardRef::Id(head.id)),
                versions: Some(Value::Object(versions)),
                from_state: Some(event.from_state),
                to_state: Some(event.to_state),
                note: event.note,
                pr_number: event.pr,
                payload: Some(json!({"op": "import"})),
                at: card.at.clone(),
                ..EventRow::default()
            }));
            let mut inbox_seq = 0;
            for effect in decided.effects {
                match effect {
                    Effect::RecordDecision { title, body } => {
                        recorded.push(Change::RecordDecision {
                            card: head.id,
                            title,
                            body,
                            at: card.at.clone(),
                        });
                    }
                    // A module's inbox items, as on a status write.
                    Effect::AddInbox { kind, text } => {
                        changes.push(Change::Inbox {
                            event: event_index,
                            card: CardRef::Id(head.id),
                            seq: inbox_seq,
                            kind: match kind {
                                InboxKind::Todo => "todo",
                                InboxKind::Ask => "ask",
                            }
                            .into(),
                            text,
                        });
                        inbox_seq += 1;
                    }
                    // A clean card has recorded no decision to reopen.
                    Effect::ReopenDecisions => {}
                    Effect::SetOwnFields(_) => {
                        return Err(format!("card {}: an unapplied field effect", card.code));
                    }
                }
            }
            written += 1;
        }
        if !refusals.is_empty() {
            return Ok(Err(refused(refusals)));
        }
        // Decisions are numbered in the plan's log as they are recorded: in the order they
        // were decided in the source (a card without a time was decided now), then in the
        // plan's card order. Times compare as text: source times and the write's time are
        // all UTC with milliseconds.
        let now = base.auth.now.as_str();
        recorded.sort_by_key(|c| match c {
            Change::RecordDecision { at, .. } => at.clone().unwrap_or_else(|| now.to_owned()),
            _ => String::new(),
        });
        let decisions = recorded.len();
        changes.extend(recorded);
        Ok(Ok(Decision {
            changes,
            status: 200,
            response: json!({
                "project": import.project,
                "plan": plan.slug,
                "cards": written,
                "decisions": decisions,
                "review": review(import, plan),
            }),
            claim_hash: None,
        }))
    }
}

/// A refused card's detail: field errors at their paths, a module's refusal with the
/// cards it names by code.
fn detail(error: &StatusError, snapshot: &Snapshot) -> Value {
    let code = |id: i64| {
        snapshot
            .cards
            .iter()
            .find(|c| c.id == id)
            .map_or_else(String::new, |c| c.code.clone())
    };
    match error {
        StatusError::Invalid(e) => error_detail(e, &BTreeMap::new()),
        StatusError::Rejected(r) if r.code == "field_invalid" => {
            field_invalid(r.detail.as_deref().unwrap_or_default()).detail
        }
        StatusError::Rejected(r) => {
            let cards: Vec<Value> = r
                .cards
                .iter()
                .map(|c| json!({"ref": code(c.card), "state": c.state, "kind": c.kind.map(LinkKind::as_str)}))
                .collect();
            let mut out = json!({"code": r.code, "message": r.detail, "cards": cards});
            if !r.path.is_empty() {
                out["path"] = r.path.iter().map(|id| code(*id)).collect();
            }
            out
        }
        _ => Value::Null,
    }
}

/// The mapping's review items about the plan.
fn review(import: &Import, plan: &PlanImport) -> Vec<Value> {
    import
        .review
        .iter()
        .filter(|r| r.plan == plan.slug)
        .map(|r| {
            json!({
                "path": r.path, "plan": r.plan, "card": r.card,
                "reason": r.reason, "detail": r.detail,
            })
        })
        .collect()
}

impl WriteLogic for StatusOnly<'_> {
    fn plan_reads(&self, base: &Base, _: &WriteRequest) -> ReadPlan {
        // A refusal decided before the reads needs none of them.
        if base.auth.scope == Scope::Session || base.plan_archived || self.checked.is_err() {
            return ReadPlan::default();
        }
        ReadPlan {
            project_cards: true,
            card_plans: true,
            workflows: true,
            decisions: true,
            plan_history: true,
            plan_settings: true,
            plan_decisions: reads_decisions(self.registry, &[Operation::Status]),
            groups: reads_groups(self.registry, &[Operation::Status]),
            ..ReadPlan::default()
        }
    }

    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        self.decide_inner(snapshot, request)
            .unwrap_or_else(|m| Err(bug(m)))
    }
}
