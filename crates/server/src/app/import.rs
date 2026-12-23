//! Importing an artifact plan snapshot into an empty project, in one write.

use super::decision::body_of;
use super::hooks::{groups_of, reads_groups, writer_of};
use super::plan::{MAX_LONG_TEXT, long_text, sections_of, short_text};
use super::project::{valid_slug, valid_title};
use super::schema::TYPE;
use super::status::{
    bug, data_schemas, error_detail, field_invalid, indexed_paths, types_of, with_kind,
};
use super::write::App;
use crate::store::{
    Base, CardRef, Change, DEFAULT, Decision, EventRow, Outcome, PlanSettings, ReadPlan, Reject,
    SchemaRow, Scope, Snapshot, StoreError, WorkflowNames, WriteLogic, WriteRequest, WriteStore,
};
use cardplan_core::content::{self, ContentError, CreateInput, CreateRequest, Imported};
use cardplan_core::import::{self, CardImport, Import, PlanImport};
use cardplan_core::module::{
    self, LinkEnd, LinkGraph, Operation, RefReads, Registry, TypeConfig, Writer,
};
use cardplan_core::schema::DataSchema;
use cardplan_core::workflow::{PlanWorkflows, Workflow};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

/// Who an import's events and audit name.
pub const ACTOR: &str = "artifact";

/// The board heading of the lanes a new plan gets.
const LANE_LABEL: &str = "波次";

/// Imports the snapshot in the body into the route's project (owner), which must hold
/// no plans, schemas or cards yet. Answers 201 with what was written and the review
/// list; a snapshot the mapping refuses is 422 `field_invalid` with every issue.
pub async fn artifact<S: WriteStore>(
    app: &App<S>,
    registry: &Registry,
    request: &WriteRequest,
) -> Result<Outcome, StoreError> {
    // Parsing, mapping and checking the texts need nothing stored: they run before the
    // write takes the database lock, and the write uses their outcome.
    let checked = check(registry, request);
    let logic = ImportLogic {
        registry,
        checked: &checked,
    };
    app.write(request, &logic).await
}

mod status_only;
pub use status_only::status_only;

struct ImportLogic<'a> {
    registry: &'a Registry,
    /// The mapped snapshot, or the issues that refuse it.
    checked: &'a Result<Import, Vec<Value>>,
}

/// The snapshot mapped and its texts checked, or every issue that refuses it.
fn check(registry: &Registry, request: &WriteRequest) -> Result<Import, Vec<Value>> {
    let route = request.route.project.as_deref().unwrap_or_default();
    let Ok(value) = serde_json::from_slice::<Value>(&request.body) else {
        return Err(vec![issue("", "invalid", "a JSON object")]);
    };
    let plugins = registry.plugin_names();
    let import = import::map(&value, &plugins).map_err(|issues| {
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
    let issues = check_texts(&import, &value);
    if !issues.is_empty() {
        return Err(issues);
    }
    Ok(import)
}

fn reject(status: u16, code: &str, detail: Value) -> Reject {
    Reject {
        status,
        code: code.into(),
        detail,
    }
}

/// Refusals as one 422 `field_invalid`: the first issue's path and reason, and all of
/// them under `issues`.
fn refused(issues: Vec<Value>) -> Reject {
    let first = issues.first().cloned().unwrap_or(Value::Null);
    reject(
        422,
        "field_invalid",
        json!({"path": first["path"], "reason": first["reason"], "issues": issues}),
    )
}

fn issue(path: &str, reason: &str, detail: impl Into<Value>) -> Value {
    json!({"path": path, "reason": reason, "detail": detail.into()})
}

/// The slugs, titles, keys and texts the mapping leaves to the server, checked with the
/// rules of the server's own writes. Each issue names where the snapshot holds the
/// text: `snapshot` is the snapshot as sent.
fn check_texts(import: &Import, snapshot: &Value) -> Vec<Value> {
    let mut issues = Vec::new();
    for (i, plan) in import.plans.iter().enumerate() {
        let at = format!("/plans/{i}");
        let sent = &snapshot["plans"][i];
        if !valid_slug(&plan.slug) {
            issues.push(issue(
                &format!("{at}/slug"),
                "invalid",
                "1 to 64 lowercase letters, digits and inner hyphens",
            ));
        }
        if !valid_title(&plan.title) {
            issues.push(issue(
                &format!("{at}/title"),
                "invalid",
                "1 to 200 characters that show and hide nothing",
            ));
        }
        // The opening texts come from the page's shared settings document.
        let common = sent["collections"]["meta"]
            .as_array()
            .and_then(|docs| docs.iter().position(|d| d["id"] == "common"))
            .map_or_else(
                || format!("{at}/collections/meta"),
                |k| format!("{at}/collections/meta/{k}/data"),
            );
        let texts = [
            (
                format!("{at}/revision"),
                "revision",
                given(&plan.revision),
                None,
            ),
            (
                format!("{common}/text"),
                "preamble",
                given(&plan.preamble),
                Some(MAX_LONG_TEXT),
            ),
            (
                format!("{common}/opText"),
                "op_preamble",
                given(&plan.op_preamble),
                Some(MAX_LONG_TEXT),
            ),
        ];
        for (path, key, text, max) in texts {
            let Some(text) = text else { continue };
            let value = Value::from(text);
            let checked = match max {
                None => short_text(&value, key, true).map(|_| ()),
                Some(max) => long_text(&value, key, max).map(|_| ()),
            };
            if let Err(r) = checked {
                issues.push(issue(&path, "invalid", r.detail["reason"].clone()));
            }
        }
        for (key, list, source) in [
            ("lanes", &plan.lanes, "category"),
            ("phases", &plan.phases, "phase"),
        ] {
            check_sections(&mut issues, plan, sent, &at, key, list, source);
        }
        for (n, d) in plan.decisions.iter().enumerate() {
            let at = format!("{at}/decisions/{n}");
            if !valid_title(&d.title) {
                issues.push(issue(
                    &format!("{at}/title"),
                    "invalid",
                    "1 to 200 characters that show and hide nothing",
                ));
            }
            if body_of(Some(&Value::from(d.body.as_str()))).is_err() {
                issues.push(issue(
                    &format!("{at}/body"),
                    "invalid",
                    format!("text that is not blank, of at most {MAX_LONG_TEXT} characters"),
                ));
            }
        }
        for card in &plan.cards {
            if !valid_title(&card.title) {
                issues.push(issue(
                    &format!("{at}/collections/cards/{}/data/title", card.index),
                    "invalid",
                    "1 to 200 characters that show and hide nothing",
                ));
            }
        }
    }
    issues
}

/// Checks a plan's lanes or phases one by one, so that every bad one is listed. A
/// section the snapshot lists is named at its place there; one the mapping added for a
/// card's `source` field is named at the first card that uses it.
fn check_sections(
    issues: &mut Vec<Value>,
    plan: &PlanImport,
    sent: &Value,
    at: &str,
    key: &str,
    list: &[import::Section],
    source: &str,
) {
    let listed = sent[key].as_array().map_or(0, Vec::len);
    let place = |n: usize, section: &import::Section| -> String {
        if n < listed {
            return format!("{at}/{key}/{n}");
        }
        let used = |c: &&CardImport| {
            let field = if source == "category" {
                &c.lane
            } else {
                &c.phase
            };
            field.as_deref() == Some(section.key.as_str())
        };
        plan.cards
            .iter()
            .filter(used)
            .map(|c| c.index)
            .min()
            .map_or_else(
                || format!("{at}/{key}/{n}"),
                |index| format!("{at}/collections/cards/{index}/data/{source}"),
            )
    };
    let before = issues.len();
    for (n, section) in list.iter().enumerate() {
        let one = std::slice::from_ref(section);
        if let Err(r) = sections_of(&sections_json(one), "", &[]) {
            let place = place(n, section);
            // A listed section keeps the field part of the path (`/0/key` → `/key`).
            let rest = r.detail["path"].as_str().unwrap_or_default();
            let path = if n < listed {
                format!("{place}{}", rest.strip_prefix("/0").unwrap_or(rest))
            } else {
                place
            };
            issues.push(issue(&path, "invalid", r.detail["reason"].clone()));
        }
    }
    // The list as a whole (its length, a key given twice), once each section passes.
    if issues.len() == before
        && let Err(r) = sections_of(&sections_json(list), &format!("{at}/{key}"), &[])
    {
        issues.push(issue(
            r.detail["path"].as_str().unwrap_or_default(),
            "invalid",
            r.detail["reason"].clone(),
        ));
    }
}

/// An optional text that is given and not blank: a blank one means none.
fn given(text: &Option<String>) -> Option<&str> {
    text.as_deref().filter(|t| !t.trim().is_empty())
}

fn sections_json(list: &[import::Section]) -> Value {
    list.iter()
        .map(|s| {
            let mut v = json!({"key": s.key, "title": s.title});
            if let Some(note) = &s.note {
                v["note"] = Value::from(note.as_str());
            }
            v
        })
        .collect()
}

fn sections(list: &[import::Section]) -> Vec<crate::store::Section> {
    list.iter()
        .map(|s| crate::store::Section {
            key: s.key.clone(),
            title: s.title.trim().to_owned(),
            note: s.note.clone(),
        })
        .collect()
}

/// A new card as the links module sees it.
fn end_of(id: i64, card: &CardImport, workflow: &Workflow) -> Result<LinkEnd, String> {
    let state = card
        .state
        .clone()
        .unwrap_or_else(|| workflow.initial().to_owned());
    let class = workflow
        .class_of(&state)
        .ok_or_else(|| format!("card {}: state {state} not in the workflow", card.code))?;
    Ok(LinkEnd {
        id,
        state,
        class,
        archived: false,
        merged: card.merged_into.is_some(),
        type_name: Some(card.type_name.clone()),
        finish_targets: None,
        valid_decision: None,
    })
}

impl ImportLogic<'_> {
    fn decide_inner(
        &self,
        snapshot: &Snapshot,
        request: &WriteRequest,
    ) -> Result<Result<Decision, Reject>, String> {
        let base = &snapshot.base;
        if base.auth.scope == Scope::Session {
            return Ok(Err(reject(403, "out_of_scope", Value::Null)));
        }
        let project_id = base.auth.project_id.ok_or("an import without a project")?;
        let import = match self.checked {
            Ok(import) => import,
            Err(issues) => return Ok(Err(refused(issues.clone()))),
        };
        // Only an empty project takes an import: a second import starts from a wipe.
        if !snapshot.plans.is_empty() || !snapshot.schemas.is_empty() || !snapshot.cards.is_empty()
        {
            return Ok(Err(reject(
                422,
                "not_clean",
                json!({
                    "plans": snapshot.plans.len(),
                    "schemas": snapshot.schemas.len(),
                    "cards": snapshot.cards.len(),
                }),
            )));
        }
        self.changes(snapshot, writer_of(snapshot, request), project_id, import)
    }

    fn changes(
        &self,
        snapshot: &Snapshot,
        writer: Writer<'_>,
        project_id: i64,
        import: &Import,
    ) -> Result<Result<Decision, Reject>, String> {
        let next_plan = snapshot.next_plan_id.ok_or("no plan id read")?;
        let next_card = snapshot.next_card_id.ok_or("no card id read")?;
        let next_decision = snapshot.next_decision_id.ok_or("no decision id read")?;
        let workflow = Workflow::deferrable();
        // The mapping gives every plan the deferrable workflow; the states are checked
        // against it.
        if let Some(plan) = import.plans.iter().find(|p| p.workflow != workflow.name()) {
            return Err(format!("plan {} has workflow {}", plan.slug, plan.workflow));
        }

        // The settings first: the data schema, then the type settings that apply it.
        let rows = [
            SchemaRow {
                name: import.schema.clone(),
                plan_id: None,
                body: import.definition.clone(),
                version: 1,
            },
            SchemaRow {
                name: TYPE.into(),
                plan_id: None,
                body: import.types.clone(),
                version: 1,
            },
        ];
        let types = TypeConfig::parse(&import.types, &[]).map_err(|e| e.to_string())?;
        let plugins = self.registry.plugin_names();
        types
            .check_schemas(None, &[import.schema.as_str()], &plugins)
            .map_err(|e| e.to_string())?;
        types
            .check_modules(None, self.registry)
            .map_err(|e| e.to_string())?;
        let mut changes = Vec::new();
        for row in &rows {
            changes.push(Change::PutSchema {
                plan_id: None,
                name: row.name.clone(),
                body: row.body.clone(),
                version: 1,
            });
            changes.push(Change::Event(EventRow {
                kind: "schema".into(),
                project_id: Some(project_id),
                payload: Some(json!({"name": row.name, "version": 1, "plan": null})),
                ..EventRow::default()
            }));
        }

        // Card ids in plan order, then in the page's code order the mapping gives (S2
        // before S10), since lists break ties by id. Codes are unique in the project (the
        // mapping refuses a repeat), so links and merges can name cards of the import.
        let order: Vec<(usize, &CardImport)> = import
            .plans
            .iter()
            .enumerate()
            .flat_map(|(i, p)| p.cards.iter().map(move |c| (i, c)))
            .collect();
        let ids: BTreeMap<&str, i64> = (next_card..)
            .zip(&order)
            .map(|(id, (_, c))| (c.code.as_str(), id))
            .collect();
        let codes: BTreeMap<i64, &str> = ids.iter().map(|(c, id)| (*id, *c)).collect();
        let mut ends = Vec::new();
        for (_, card) in &order {
            ends.push(end_of(ids[card.code.as_str()], card, &workflow)?);
        }
        let no_refs = RefReads::none(&self.registry.reads(Operation::Create));
        let graph = LinkGraph {
            ends,
            // The mapping refused cycles; nothing stored is reachable in an empty project.
            reachable: vec![],
            incoming: vec![],
        };
        let refs: Vec<&SchemaRow> = rows.iter().collect();

        let mut plan_ids = Vec::new();
        let mut next_decision = next_decision;
        for (i, plan) in import.plans.iter().enumerate() {
            let id = next_plan + i64::try_from(i).map_err(|e| e.to_string())?;
            plan_ids.push(id);
            changes.extend(plan_changes(project_id, id, plan, &mut next_decision));
        }

        let groups = groups_of(snapshot);
        let mut written = 0;
        let mut refusals = Vec::new();
        // The settings and schemas a card sees depend only on its plan and type.
        let plan_types: Vec<TypeConfig> = plan_ids
            .iter()
            .map(|id| types_of(&refs, Some(*id)))
            .collect::<Result<_, _>>()?;
        let mut type_schemas: BTreeMap<(i64, String), Vec<DataSchema>> = BTreeMap::new();
        let follows = PlanWorkflows::from(workflow.clone());
        for (n, (i, card)) in order.iter().enumerate() {
            let plan_id = plan_ids[*i];
            let plan = &import.plans[*i];
            let id = ids[card.code.as_str()];
            let types = &plan_types[*i];
            let schemas = match type_schemas.entry((plan_id, card.type_name.clone())) {
                Entry::Occupied(e) => e.into_mut(),
                Entry::Vacant(e) => {
                    let applied = types
                        .get(&card.type_name)
                        .map(|d| d.schemas.clone())
                        .unwrap_or_default();
                    e.insert(data_schemas(&refs, Some(plan_id), &applied)?)
                }
            };
            let settings = module::PlanSettings {
                lanes: plan.lanes.iter().map(|s| s.key.clone()).collect(),
                phases: plan.phases.iter().map(|s| s.key.clone()).collect(),
            };
            let input = CreateInput {
                writer,
                project_id,
                plan_id,
                workflows: &follows,
                types,
                plan: &settings,
                // The project is empty: no decision is stored yet.
                decisions: Some(&[]),
                groups: groups.as_deref(),
                links: &graph,
                // The mapping writes no plugin's fields.
                refs: &no_refs,
                schemas,
            };
            let request = CreateRequest {
                code: card.code.clone(),
                title: card.title.trim().to_owned(),
                fields: card_fields(card, &import.schema, &ids)?,
            };
            let imported = Imported {
                id,
                state: card.state.clone(),
                note: card.note.clone(),
                merged_into: card
                    .merged_into
                    .as_deref()
                    .map(|m| id_of(&ids, m))
                    .transpose()?,
            };
            let decided = match content::import(self.registry, &input, &request, &imported) {
                Ok(decided) => decided,
                Err(ContentError::Bug(m)) => return Err(format!("card {}: {m}", card.code)),
                Err(e) => {
                    // A rule of the core the mapping does not mirror: the card's document
                    // is named, with the core's own detail.
                    let detail = match &e {
                        ContentError::Invalid(inner) => error_detail(inner, &BTreeMap::new()),
                        // A module's field refusal reads as on a create: `{path, reason}`.
                        ContentError::Rejected(r) if r.code == "field_invalid" => {
                            field_invalid(r.detail.as_deref().unwrap_or_default()).detail
                        }
                        ContentError::Rejected(r) => {
                            let code = |id: &i64| codes.get(id).copied().unwrap_or_default();
                            let cards: Vec<Value> = r
                                .cards
                                .iter()
                                .map(|c| {
                                    with_kind(json!({"ref": code(&c.card), "state": c.state}), c)
                                })
                                .collect();
                            let path: Vec<&str> = r.path.iter().map(code).collect();
                            json!({"code": r.code, "message": r.detail, "cards": cards, "path": path})
                        }
                        _ => Value::Null,
                    };
                    refusals.push(issue(
                        &format!("/plans/{i}/collections/cards/{}", card.index),
                        e.code(),
                        detail,
                    ));
                    continue;
                }
            };
            let mut indexed = indexed_paths(schemas);
            indexed.extend(decided.index_rows.iter().map(|r| r.path.clone()));
            indexed.sort();
            indexed.dedup();
            let mut fields = decided.card.fields;
            if let Some(at) = &card.at {
                fields.insert(
                    "audit".into(),
                    json!({"updated_at": at, "updated_by": ACTOR}),
                );
            }
            let versions: Map<String, Value> = decided
                .versions
                .iter()
                .map(|(k, v)| (k.clone(), Value::from(*v)))
                .collect();
            let state = card
                .state
                .clone()
                .unwrap_or_else(|| workflow.initial().to_owned());
            changes.push(Change::InsertCard {
                id: Some(id),
                code: card.code.clone(),
                title: request.title,
                fields: Value::Object(fields),
                indexed,
            });
            changes.push(Change::Event(EventRow {
                kind: "status".into(),
                project_id: Some(project_id),
                plan_id: Some(plan_id),
                card: Some(CardRef::New(n)),
                versions: Some(Value::Object(versions)),
                to_state: Some(state),
                note: (!card.note.is_empty()).then(|| card.note.clone()),
                payload: Some(json!({"op": "import"})),
                at: card.at.clone(),
                ..EventRow::default()
            }));
            written += 1;
        }

        if !refusals.is_empty() {
            return Ok(Err(refused(refusals)));
        }
        // Every event of the write shares its write id; `seq` tells them apart.
        let mut seq = 0;
        for change in &mut changes {
            if let Change::Event(e) = change {
                e.seq = seq;
                seq += 1;
            }
        }
        let plans: Vec<Value> = import
            .plans
            .iter()
            .map(|p| {
                json!({
                    "slug": p.slug,
                    "cards": p.cards.len(),
                    "decisions": p.decisions.len(),
                })
            })
            .collect();
        let review: Vec<Value> = import
            .review
            .iter()
            .map(|r| {
                json!({
                    "path": r.path, "plan": r.plan, "card": r.card,
                    "reason": r.reason, "detail": r.detail,
                })
            })
            .collect();
        Ok(Ok(Decision {
            changes,
            status: 201,
            response: json!({
                "project": import.project,
                "schema": import.schema,
                "plans": plans,
                "cards": written,
                "review": review,
            }),
            claim_hash: None,
        }))
    }
}

/// A plan's insert, settings, decisions and event.
fn plan_changes(
    project_id: i64,
    id: i64,
    plan: &PlanImport,
    next_decision: &mut i64,
) -> Vec<Change> {
    let workflows = WorkflowNames::from([(DEFAULT.to_owned(), plan.workflow.to_owned())]);
    let mut changes = vec![
        Change::InsertPlan {
            id,
            slug: plan.slug.clone(),
            title: plan.title.trim().to_owned(),
            workflows: workflows.clone(),
        },
        Change::EditPlan {
            id,
            settings: PlanSettings {
                title: plan.title.trim().to_owned(),
                kicker: None,
                lede: None,
                revision: given(&plan.revision).map(|r| r.trim().to_owned()),
                workflows: workflows.clone(),
                lane_label: LANE_LABEL.into(),
                preamble: given(&plan.preamble).map(str::to_owned),
                op_preamble: given(&plan.op_preamble).map(str::to_owned),
                lanes: Some(sections(&plan.lanes)),
                phases: Some(sections(&plan.phases)),
                links: None,
            },
        },
        Change::Event(EventRow {
            kind: "plan".into(),
            project_id: Some(project_id),
            plan_id: Some(id),
            payload: Some(json!({
                "op": "import", "slug": plan.slug, "title": plan.title.trim(),
                "workflows": workflows,
            })),
            ..EventRow::default()
        }),
    ];
    for (ord, d) in (1..).zip(&plan.decisions) {
        changes.push(Change::AddDecision {
            id: *next_decision,
            plan_id: id,
            ord,
            title: d.title.trim().to_owned(),
            body: d.body.clone(),
            reference: None,
            supersedes: None,
        });
        changes.push(Change::Event(EventRow {
            kind: "plan".into(),
            project_id: Some(project_id),
            plan_id: Some(id),
            payload: Some(json!({"op": "decision_add", "id": *next_decision, "ord": ord})),
            ..EventRow::default()
        }));
        *next_decision += 1;
    }
    changes
}

/// The new id of a card the import holds; the mapping refuses a name outside it.
fn id_of(ids: &BTreeMap<&str, i64>, code: &str) -> Result<i64, String> {
    ids.get(code)
        .copied()
        .ok_or_else(|| format!("card {code} is not in the import"))
}

/// The request fields of an imported card: links name cards by their new ids.
fn card_fields(
    card: &CardImport,
    schema: &str,
    ids: &BTreeMap<&str, i64>,
) -> Result<Map<String, Value>, String> {
    let mut plan = json!({"order": card.order});
    if let Some(lane) = &card.lane {
        plan["lane"] = Value::from(lane.as_str());
    }
    if let Some(phase) = &card.phase {
        plan["phase"] = Value::from(phase.as_str());
    }
    let mut fields = Map::new();
    fields.insert("type".into(), json!({"name": card.type_name}));
    fields.insert("plan".into(), plan);
    if !card.deps.is_empty() {
        let items = card
            .deps
            .iter()
            .map(|d| Ok(json!({"to": id_of(ids, d)?, "kind": "start"})))
            .collect::<Result<Vec<Value>, String>>()?;
        fields.insert("links".into(), json!({ "items": items }));
    }
    if !card.data.is_empty() {
        fields.insert(schema.into(), Value::Object(card.data.clone()));
    }
    Ok(fields)
}

impl WriteLogic for ImportLogic<'_> {
    fn plan_reads(&self, base: &Base, _: &WriteRequest) -> ReadPlan {
        if base.auth.scope == Scope::Session {
            return ReadPlan::default();
        }
        ReadPlan {
            project_plans: true,
            project_cards: true,
            next_plan_id: true,
            next_card_id: true,
            next_decision_id: true,
            groups: reads_groups(self.registry, &[Operation::Create]),
            ..ReadPlan::default()
        }
    }

    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        self.decide_inner(snapshot, request)
            .unwrap_or_else(|m| Err(bug(m)))
    }
}
