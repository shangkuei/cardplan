//! Workflows: listing the built-in ones and a project's own, and adding one, written out
//! or copied. Built-in workflows never change; a project copies one to adjust it.

mod edit;

pub use edit::edit;
pub(super) use edit::{moves, same_class, state_map};

use super::plan::{reject, short_text};
use super::project::{body, bug, invalid, required, valid_slug};
use super::status::{data_schemas, workflow_from};
use super::token::Caller;
use super::write::App;
use crate::store::{
    Base, Change, Decision, EventRow, Outcome, ReadPlan, ReadStore, Reject, Rejection, SchemaRow,
    Scope, Snapshot, StateRow, StoreError, TransitionRow, WorkflowRows, WriteLogic, WriteRequest,
    WriteStore,
};
use cardplan_core::module::{self, REQUIRE_FIELD, Registry, builtin_schema};
use cardplan_core::workflow::{RuleDef, Workflow};
use serde_json::{Map, Value, json};
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

/// The most states and transitions a workflow may have.
const MAX_STATES: usize = 50;
const MAX_TRANSITIONS: usize = 200;

/// The most rules a state or transition may have.
const MAX_RULES: usize = 10;

/// The most workflows a project may define.
const MAX_WORKFLOWS: usize = 200;

/// The built-in workflows, then those of `project` by name. A project the caller cannot
/// read answers as its schemas do.
pub async fn list<S: ReadStore>(
    store: &S,
    caller: &Caller,
    project: &str,
) -> Result<Result<Value, Rejection>, StoreError> {
    if caller.read_scope(project).is_none() {
        return Ok(Err(Rejection::OutOfScope));
    }
    let projects = store.projects().await?;
    let Some(row) = projects.iter().find(|p| p.slug == project) else {
        return Ok(Err(match caller.scope {
            Scope::Owner => Rejection::NotFound,
            _ => Rejection::OutOfScope,
        }));
    };
    let mut listed: Vec<Value> = Workflow::builtins()
        .iter()
        .map(|w| shown(w, true, 1))
        .collect();
    for rows in store.project_workflows(row.id).await? {
        let workflow = workflow_from(&rows).map_err(StoreError::Internal)?;
        listed.push(shown(&workflow, false, rows.version));
    }
    Ok(Ok(json!({ "workflows": listed })))
}

/// A workflow as clients see it.
fn shown(workflow: &Workflow, builtin: bool, version: i64) -> Value {
    let mut out = workflow.to_json();
    out["name"] = workflow.name().into();
    out["builtin"] = builtin.into();
    out["version"] = version.into();
    out
}

/// Adds a workflow to the route's project (owner): body `{name, initial, states,
/// transitions}`, or `{name, copy_of}` with the name of a built-in workflow or one of the
/// project's. Answers 201 with the workflow; a name the project has is 409 `conflict`
/// (`workflow_name_taken`).
pub async fn add<S: WriteStore>(
    app: &App<S>,
    registry: &Registry,
    request: &WriteRequest,
) -> Result<Outcome, StoreError> {
    app.write(request, &AddLogic { registry }).await
}

struct AddLogic<'a> {
    registry: &'a Registry,
}

impl WriteLogic for AddLogic<'_> {
    fn plan_reads(&self, base: &Base, _: &WriteRequest) -> ReadPlan {
        ReadPlan {
            project_workflows: base.auth.scope != Scope::Session,
            ..ReadPlan::default()
        }
    }

    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        let base = &snapshot.base;
        if base.auth.scope == Scope::Session {
            return Err(reject(403, "out_of_scope", Value::Null));
        }
        let Some(project) = base.auth.project_id else {
            return Err(bug("a workflow write without a project route"));
        };
        let keys = ["name", "copy_of", "initial", "states", "transitions"];
        let mut b = body(request, &keys)?;
        let name = required(&b, "name")?.to_owned();
        if !valid_slug(&name) {
            let reason = "expected lowercase letters and digits in words joined by hyphens";
            return Err(invalid("/name", reason));
        }
        let builtins = Workflow::builtins();
        if builtins.iter().any(|w| w.name() == name) {
            return Err(invalid("/name", "a built-in workflow has this name"));
        }
        let own = &snapshot.project_workflows;
        if own.len() >= MAX_WORKFLOWS {
            let reason = format!("a project has at most {MAX_WORKFLOWS} workflows");
            return Err(invalid("/name", &reason));
        }
        b.remove("name");
        let copied = b.remove("copy_of");
        let workflow = match &copied {
            None => written(&name, b)?,
            Some(source) => {
                if let Some(key) = b.keys().next() {
                    let reason = "a copy takes the states and transitions of its source";
                    return Err(invalid(&format!("/{key}"), reason));
                }
                copy(&name, source, &builtins, own)?
            }
        };
        self.check_rules(&workflow, &base.schemas)?;
        let workflow = stored_order(&workflow)?;
        let mut payload = json!({"op": "add", "name": name});
        if let Some(source) = copied {
            payload["copy_of"] = source;
        }
        Ok(Decision {
            changes: vec![
                Change::InsertWorkflow(rows_of(&workflow)),
                Change::Event(EventRow {
                    kind: "workflow".into(),
                    project_id: Some(project),
                    payload: Some(payload),
                    ..EventRow::default()
                }),
            ],
            status: 201,
            response: shown(&workflow, false, 1),
            claim_hash: None,
        })
    }
}

impl AddLogic<'_> {
    /// Refuses a rule no module provides or whose settings it does not take, and a
    /// required field that no schema of the project has. A field only one plan adds does
    /// not count, since every plan of the project may use the workflow.
    fn check_rules(&self, workflow: &Workflow, schemas: &[SchemaRow]) -> Result<(), Reject> {
        if let Err(issues) = self.registry.check_rules(workflow) {
            let first = issues
                .first()
                .ok_or_else(|| bug("a refusal without an issue"))?;
            return Err(invalid(&first.path, &first.detail));
        }
        let states = workflow.states().iter().enumerate();
        let states = states.map(|(i, s)| (format!("/states/{i}"), &s.rules));
        let moves = workflow.transitions().iter().enumerate();
        let moves = moves.map(|(i, t)| (format!("/transitions/{i}"), &t.rules));
        // Each schema is read once, however many rules name its fields.
        let mut known: HashMap<&str, HashSet<String>> = HashMap::new();
        for (at, rules) in states.chain(moves) {
            for (i, rule) in rules.iter().enumerate() {
                let field = rule.settings.get("field").and_then(Value::as_str);
                let Some((schema, field)) = field.and_then(|f| f.split_once('.')) else {
                    continue;
                };
                // The rule's own check covers the built-in fields.
                if rule.rule != REQUIRE_FIELD || builtin_schema(schema).is_some() {
                    continue;
                }
                let fields = match known.entry(schema) {
                    Entry::Occupied(e) => e.into_mut(),
                    Entry::Vacant(e) => e.insert(self.fields_of(schema, schemas)?),
                };
                if !fields.contains(field) {
                    let path = format!("{at}/rules/{i}/field");
                    return Err(invalid(&path, "no project schema has this field"));
                }
            }
        }
        Ok(())
    }

    /// The fields clients may write in a plugin's or the project's schema `name`; none when
    /// there is no such schema.
    fn fields_of(&self, name: &str, schemas: &[SchemaRow]) -> Result<HashSet<String>, Reject> {
        if let Some(plugin) = self.registry.plugin(name) {
            let fields = plugin.schema().into_iter().flat_map(|s| s.fields);
            let sent = fields.filter(|f| !f.server_managed);
            return Ok(sent.map(|f| f.name.to_string()).collect());
        }
        let own = |r: &&SchemaRow| r.plan_id.is_none() && r.name == name;
        let rows: Vec<&SchemaRow> = schemas.iter().filter(own).collect();
        if rows.is_empty() {
            return Ok(HashSet::new());
        }
        let read = data_schemas(&rows, None, &[name.to_owned()]).map_err(|m| bug(&m))?;
        let fields = read.into_iter().flat_map(|s| s.fields);
        Ok(fields.map(|(name, _)| name).collect())
    }
}

/// The built-in workflow `name`.
fn builtin(name: &str) -> Option<Workflow> {
    Workflow::builtins().into_iter().find(|w| w.name() == name)
}

/// The workflow `name` as the body writes it.
fn written(name: &str, b: Map<String, Value>) -> Result<Workflow, Reject> {
    // Counted before the workflow is read, which compares the rules of one place.
    for (key, max) in [("states", MAX_STATES), ("transitions", MAX_TRANSITIONS)] {
        let items = b.get(key).and_then(Value::as_array);
        if items.is_some_and(|l| l.len() > max) {
            return Err(invalid(&format!("/{key}"), &format!("at most {max}")));
        }
        for (i, item) in items.into_iter().flatten().enumerate() {
            let rules = item.get("rules").and_then(Value::as_array);
            if rules.is_some_and(|r| r.len() > MAX_RULES) {
                let path = format!("/{key}/{i}/rules");
                return Err(invalid(&path, &format!("at most {MAX_RULES}")));
            }
        }
    }
    let read = Workflow::from_json(name, &Value::Object(b));
    let mut def = read.map_err(|e| invalid(&e.path, &e.reason))?.to_def();
    for (i, state) in def.states.iter_mut().enumerate() {
        let label = Value::from(state.label.as_str());
        let path = format!("/states/{i}/label");
        state.label = short_text(&label, &path, false)?.unwrap_or_default();
    }
    Workflow::new(def).map_err(|e| bug(&e.to_string()))
}

/// The workflow `source` names, as `name`.
fn copy(
    name: &str,
    source: &Value,
    builtins: &[Workflow],
    own: &[WorkflowRows],
) -> Result<Workflow, Reject> {
    let stored = own.iter().find(|w| *source == *w.name);
    let mut def = match builtins.iter().find(|w| *source == *w.name()) {
        Some(w) => w.to_def(),
        None => {
            let reason = "expected a built-in workflow or one of the project's";
            let rows = stored.ok_or_else(|| invalid("/copy_of", reason))?;
            workflow_from(rows).map_err(|m| bug(&m))?.to_def()
        }
    };
    def.name = name.to_owned();
    Workflow::new(def).map_err(|e| bug(&e.to_string()))
}

/// `workflow` with its transitions in the order the store reads them, so the answer to a
/// write matches a later read.
fn stored_order(workflow: &Workflow) -> Result<Workflow, Reject> {
    let mut def = workflow.to_def();
    def.transitions
        .sort_by(|a, b| (&a.from, &a.to).cmp(&(&b.from, &b.to)));
    Workflow::new(def).map_err(|e| bug(&e.to_string()))
}

/// A workflow as the store keeps it.
fn rows_of(workflow: &Workflow) -> WorkflowRows {
    let rules =
        |rules: &[RuleDef]| Value::from_iter(rules.iter().map(RuleDef::to_json)).to_string();
    WorkflowRows {
        name: workflow.name().to_owned(),
        version: 1,
        states: (workflow.states().iter())
            .map(|s| StateRow {
                key: s.key.clone(),
                label: s.label.clone(),
                class: s.class.as_str().to_owned(),
                initial: s.key == workflow.initial(),
                rules: rules(&s.rules),
            })
            .collect(),
        transitions: (workflow.transitions().iter())
            .map(|t| TransitionRow {
                from: t.from.clone(),
                to: t.to.clone(),
                session_ok: t.by.contains(&module::Caller::Session),
                owner_ok: t.by.contains(&module::Caller::Owner),
                rules: rules(&t.rules),
            })
            .collect(),
    }
}
