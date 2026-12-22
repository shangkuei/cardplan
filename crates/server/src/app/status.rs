//! Status and note writes: the core decision run inside the store's transaction.

use super::hooks::{add_inbox, decisions_of, groups_of, writer_of};
use super::refs;
use super::schema::undefined_refusal;
use super::secret::{claim_hash, hex};
use super::write::App;
use crate::store::{
    Base, CardHead, Change, Decision, Edge, EventRow, Outcome, PlanWorkflowRows, ReadPlan, Reject,
    SchemaRow, Scope, Snapshot, StoreError, WorkflowRows, WriteLogic, WriteRequest, WriteStore,
};
use cardplan_core::card::Card;
use cardplan_core::error::{Error, FieldReason};
use cardplan_core::module::{
    self, Effect, LinkEnd, LinkGraph, LinkKind, LinkedCard, NOTE_MAX_LENGTH, Operation,
    PlanSettings, ReadSpec, Registry, TypeConfig,
};
use cardplan_core::schema::{DataSchema, Layer, SchemaDef, merge};
use cardplan_core::status::{
    self, Auth, ClaimKeys, StatusDecision, StatusError, StatusInput, StatusRequest,
};
use cardplan_core::workflow::{
    PlanWorkflows, RuleDef, StateClass, StateDef, TransitionDef, Workflow, WorkflowDef,
};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// Runs a status or note write on the route's card: body `{to?, note?, pr?, todo?, ask?,
/// ifVersion, claimId?, force?, ignoreGates?}`. Answers `{versions}` with the card's
/// versions after the write, plus the claim id when it issued one.
pub async fn write<S: WriteStore>(
    app: &App<S>,
    registry: &Registry,
    request: &WriteRequest,
) -> Result<Outcome, StoreError> {
    let issue_id = app.secret().claim_id(&request.write_id);
    let logic = StatusLogic {
        registry,
        issue_hash: hex(&claim_hash(&issue_id)),
        issue_id,
    };
    app.write(request, &logic).await
}

/// A request body as sent.
struct Body {
    request: StatusRequest,
    claim_id: Option<String>,
}

/// `field_invalid` at `path`, in the shape of the core's field errors: `{path, errors}`.
pub(super) fn refused_at(path: &str, mut error: Value) -> Reject {
    error["path"] = Value::from(path);
    Reject {
        status: 422,
        code: "field_invalid".into(),
        detail: json!({ "path": path, "errors": [error] }),
    }
}

/// `field_invalid` at `path` for a value of the wrong shape.
pub(super) fn field_invalid(path: &str) -> Reject {
    refused_at(path, json!({ "reason": "invalid" }))
}

/// `field_invalid` at `path` with the core's reason for it.
pub(super) fn field_refused(path: &str, reason: &FieldReason) -> Reject {
    refused_at(path, reason_of(reason))
}

/// `key` as one JSON pointer segment.
pub(super) fn segment(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

/// Parses the body. Unknown keys and wrong types are `field_invalid` at their path.
fn parse(body: &[u8]) -> Result<Body, Reject> {
    let value: Value = serde_json::from_slice(body).map_err(|_| field_invalid(""))?;
    let obj = value.as_object().ok_or_else(|| field_invalid(""))?;
    let text = |key: &str| -> Result<Option<String>, Reject> {
        match obj.get(key) {
            None => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(field_invalid(&format!("/{}", segment(key)))),
        }
    };
    let texts = |key: &str| -> Result<Vec<String>, Reject> {
        match obj.get(key) {
            None => Ok(vec![]),
            Some(Value::Array(items)) => items
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    let path = format!("/{}/{i}", segment(key));
                    let text = v.as_str().ok_or_else(|| field_invalid(&path))?;
                    if text.trim().is_empty() {
                        return Err(field_refused(&path, &FieldReason::Required));
                    }
                    if text.chars().count() as u64 > NOTE_MAX_LENGTH {
                        let max = NOTE_MAX_LENGTH;
                        return Err(field_refused(&path, &FieldReason::TooLong { max }));
                    }
                    Ok(text.to_owned())
                })
                .collect(),
            Some(_) => Err(field_invalid(&format!("/{}", segment(key)))),
        }
    };
    let flag = |key: &str| -> Result<bool, Reject> {
        match obj.get(key) {
            None => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(_) => Err(field_invalid(&format!("/{}", segment(key)))),
        }
    };
    for key in obj.keys() {
        let known = [
            "to",
            "note",
            "pr",
            "todo",
            "ask",
            "ifVersion",
            "claimId",
            "force",
            "ignoreGates",
        ];
        if !known.contains(&key.as_str()) {
            return Err(field_refused(
                &format!("/{}", segment(key)),
                &FieldReason::Unknown,
            ));
        }
    }
    let pr = match obj.get("pr") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(v) => Some(Some(
            v.as_i64()
                .filter(|n| *n >= 1)
                .ok_or_else(|| field_invalid("/pr"))?,
        )),
    };
    let mut if_version = BTreeMap::new();
    match obj.get("ifVersion") {
        None => {}
        Some(Value::Object(map)) => {
            for (key, v) in map {
                let v = v
                    .as_u64()
                    .ok_or_else(|| field_invalid(&format!("/ifVersion/{}", segment(key))))?;
                if_version.insert(key.clone(), v);
            }
        }
        Some(_) => return Err(field_invalid("/ifVersion")),
    }
    Ok(Body {
        request: StatusRequest {
            to: text("to")?,
            note: text("note")?,
            pr,
            todo: texts("todo")?,
            ask: texts("ask")?,
            if_version,
            force: flag("force")?,
            ignore_gates: flag("ignoreGates")?,
        },
        claim_id: text("claimId")?,
    })
}

/// A store card head as a core card.
pub(super) fn card_of(head: &CardHead) -> Result<Card, String> {
    let fields = head
        .fields
        .as_object()
        .ok_or_else(|| format!("card {} fields are not an object", head.id))?;
    let title_v = u64::try_from(head.title_v).map_err(|e| e.to_string())?;
    let card = Card {
        id: head.id,
        title: head.title.clone(),
        title_v,
        fields: fields.clone(),
    };
    // So in a database whose migrations have not run.
    if card.code() != head.code {
        return Err(format!("card {} fields do not hold its code", head.id));
    }
    Ok(card)
}

pub(super) fn bug(message: impl Into<String>) -> Reject {
    Reject {
        status: 500,
        code: "internal".into(),
        detail: json!({ "message": message.into() }),
    }
}

/// The effective type settings of `plan`: the project layer with the plan's own; the
/// project layer alone for `None`.
pub(super) fn types_of(rows: &[&SchemaRow], plan: Option<i64>) -> Result<TypeConfig, String> {
    let project = match rows
        .iter()
        .find(|r| r.name == "type" && r.plan_id.is_none())
    {
        Some(row) => TypeConfig::parse(&row.body, &[]).map_err(|e| e.to_string())?,
        None => TypeConfig::default(),
    };
    let Some(plan) = plan else {
        return Ok(project);
    };
    match rows
        .iter()
        .find(|r| r.name == "type" && r.plan_id == Some(plan))
    {
        None => Ok(project),
        Some(row) => {
            let outer = project.type_names();
            let layer = TypeConfig::parse(&row.body, &outer).map_err(|e| e.to_string())?;
            project
                .with_plan(&plan.to_string(), &layer)
                .map_err(|e| e.to_string())
        }
    }
}

/// The merged data schemas `names` in `plan`, or of the project layer alone for `None`.
pub(super) fn data_schemas(
    rows: &[&SchemaRow],
    plan: Option<i64>,
    names: &[String],
) -> Result<Vec<DataSchema>, String> {
    names
        .iter()
        .map(|name| {
            // Plugin names are checked when a layer is written, not when it is read.
            let layer = |plan_id: Option<i64>, kind: Layer| {
                rows.iter()
                    .find(|r| r.name == *name && r.plan_id == plan_id)
                    .map(|r| SchemaDef::parse(&r.body, kind, &[]))
                    .transpose()
                    .map_err(|e| e.to_string())
            };
            let project = layer(None, Layer::Project)?;
            let plan = match plan {
                Some(plan) => layer(Some(plan), Layer::Plan)?,
                None => None,
            };
            merge(name, project.as_ref(), plan.as_ref()).map_err(|e| e.to_string())
        })
        .collect()
}

/// The workflow cards of `type_name` follow in the route's plan.
pub(super) fn workflow_of(snapshot: &Snapshot, type_name: &str) -> Result<Workflow, String> {
    workflow_in(stored_workflows(snapshot)?, type_name)
}

/// The workflow cards of `type_name` follow, of a plan's stored ones.
pub(super) fn workflow_in(rows: &PlanWorkflowRows, type_name: &str) -> Result<Workflow, String> {
    let own = rows.types.iter().find(|(ty, _)| ty == type_name);
    workflow_from(own.map_or(&rows.default, |(_, rows)| rows))
}

/// Every workflow of the route's plan.
pub(super) fn workflows_of(snapshot: &Snapshot) -> Result<PlanWorkflows, String> {
    let rows = stored_workflows(snapshot)?;
    let types = rows.types.iter();
    Ok(PlanWorkflows {
        default: workflow_from(&rows.default)?,
        types: types
            .map(|(ty, rows)| Ok((ty.clone(), workflow_from(rows)?)))
            .collect::<Result<_, String>>()?,
    })
}

fn stored_workflows(snapshot: &Snapshot) -> Result<&PlanWorkflowRows, String> {
    let rows = snapshot.workflows.as_ref();
    rows.ok_or_else(|| "no workflows were read".to_owned())
}

/// A stored workflow as the core's.
pub(super) fn workflow_from(rows: &WorkflowRows) -> Result<Workflow, String> {
    let mut states = Vec::new();
    let mut initial = None;
    for s in &rows.states {
        let class = StateClass::parse(&s.class).ok_or_else(|| format!("class {}", s.class))?;
        if s.initial && initial.replace(s.key.clone()).is_some() {
            return Err(format!(
                "workflow {} has more than one initial state",
                rows.name
            ));
        }
        states.push(StateDef {
            key: s.key.clone(),
            label: s.label.clone(),
            class,
            rules: rules(&s.rules).map_err(|e| format!("state {}: {e}", s.key))?,
        });
    }
    let transitions = rows.transitions.iter().map(|t| {
        let session = t.session_ok.then_some(module::Caller::Session);
        let owner = t.owner_ok.then_some(module::Caller::Owner);
        Ok(TransitionDef {
            from: t.from.clone(),
            to: t.to.clone(),
            by: session.into_iter().chain(owner).collect(),
            rules: rules(&t.rules)
                .map_err(|e| format!("transition {} -> {}: {e}", t.from, t.to))?,
        })
    });
    Workflow::new(WorkflowDef {
        name: rows.name.clone(),
        states,
        initial: initial.ok_or("the workflow has no initial state")?,
        transitions: transitions.collect::<Result<_, String>>()?,
    })
    .map_err(|e| e.to_string())
}

/// The rules of a stored state or transition. One that can't be read makes the whole
/// workflow unreadable, as other bad stored data in it does.
fn rules(stored: &str) -> Result<Vec<RuleDef>, String> {
    let list: Vec<Value> =
        serde_json::from_str(stored).map_err(|e| format!("workflow rules: {e}"))?;
    list.iter()
        .map(|rule| RuleDef::from_json(rule).ok_or_else(|| format!("workflow rule {rule}")))
        .collect()
}

/// A loaded card as a link end, with its own plan's type settings.
pub(super) fn end_of(
    head: &CardHead,
    rows: &[&SchemaRow],
    decided: &[i64],
) -> Result<LinkEnd, String> {
    let types = types_of(rows, Some(head.plan_id))?;
    end_with(head, &types, decided)
}

/// [`end_of`] with the type settings of the card's plan already read.
pub(super) fn end_with(
    head: &CardHead,
    types: &TypeConfig,
    decided: &[i64],
) -> Result<LinkEnd, String> {
    let class = head
        .class
        .as_deref()
        .and_then(StateClass::parse)
        .ok_or_else(|| format!("card {} has no state class", head.id))?;
    let def = types.get(&head.type_name);
    let records = head.decides;
    let merged = head
        .fields
        .pointer("/lifecycle/merged_into")
        .is_some_and(|v| !v.is_null());
    Ok(LinkEnd {
        id: head.id,
        state: head.state.clone(),
        class,
        archived: head.archived,
        merged,
        type_name: Some(head.type_name.clone()),
        finish_targets: def.and_then(|d| d.finish_targets.clone()),
        valid_decision: records.then(|| decided.contains(&head.id)),
    })
}

pub(super) fn edge_of(e: &Edge) -> Result<module::Edge, String> {
    Ok(module::Edge {
        from: e.from,
        to: e.to,
        kind: LinkKind::parse(&e.kind).ok_or_else(|| format!("link kind {}", e.kind))?,
    })
}

/// `shown`, a card a refusal names, with the kind of the link that ties it in, if any.
pub(super) fn with_kind(mut shown: Value, card: &LinkedCard) -> Value {
    if let Some(kind) = card.kind {
        shown["kind"] = Value::from(kind.as_str());
    }
    shown
}

/// Card ids as `project/CODE` references, from the loaded cards. Cards in plans the
/// caller cannot read show only that they are hidden and how they are linked.
pub(super) struct Refs<'a> {
    pub(super) project: &'a str,
    pub(super) cards: &'a [CardHead],
    pub(super) plans: Option<&'a [i64]>,
}

impl Refs<'_> {
    /// Card ids as bare `project/CODE` strings, in order; a card in a plan the caller
    /// cannot read is `{hidden: true}`.
    pub(super) fn path(&self, ids: &[i64]) -> Result<Value, String> {
        ids.iter()
            .map(|id| {
                let head = self
                    .cards
                    .iter()
                    .find(|h| h.id == *id)
                    .ok_or_else(|| format!("refusal names card {id} that is not loaded"))?;
                Ok(match self.plans {
                    Some(plans) if !plans.contains(&head.plan_id) => json!({"hidden": true}),
                    _ => Value::from(format!("{}/{}", self.project, head.code)),
                })
            })
            .collect()
    }

    pub(super) fn cards(&self, cards: &[LinkedCard]) -> Result<Value, String> {
        cards
            .iter()
            .map(|c| {
                let head =
                    self.cards.iter().find(|h| h.id == c.card).ok_or_else(|| {
                        format!("refusal names card {} that is not loaded", c.card)
                    })?;
                let shown = match self.plans {
                    Some(plans) if !plans.contains(&head.plan_id) => json!({"hidden": true}),
                    _ => json!({
                        "ref": format!("{}/{}", self.project, head.code),
                        "state": c.state,
                    }),
                };
                Ok(with_kind(shown, c))
            })
            .collect()
    }
}

fn reason_of(reason: &FieldReason) -> Value {
    match reason {
        FieldReason::NotAnObject => json!({"reason": "not_an_object"}),
        FieldReason::NotAnArray => json!({"reason": "not_an_array"}),
        FieldReason::Unknown => json!({"reason": "unknown"}),
        FieldReason::VersionNotWritable => json!({"reason": "version_not_writable"}),
        FieldReason::ServerManaged => json!({"reason": "server_managed"}),
        FieldReason::Required => json!({"reason": "required"}),
        FieldReason::WrongType { expected } => {
            json!({"reason": "wrong_type", "expected": expected.to_string()})
        }
        FieldReason::NotInEnum => json!({"reason": "not_in_enum"}),
        FieldReason::BadFormat { expected } => {
            json!({"reason": "bad_format", "expected": expected.as_str()})
        }
        FieldReason::TooLong { max } => json!({"reason": "too_long", "max": max}),
        FieldReason::TooManyItems { max } => json!({"reason": "too_many_items", "max": max}),
    }
}

pub(super) fn error_detail(error: &Error, current: &BTreeMap<String, u64>) -> Value {
    match error {
        Error::FieldInvalid(errors) => {
            let errors: Vec<Value> = errors
                .iter()
                .map(|e| {
                    let mut d = reason_of(&e.reason);
                    d["path"] = Value::from(e.path.as_str());
                    d
                })
                .collect();
            let first = errors
                .first()
                .map_or(Value::from(""), |e| e["path"].clone());
            json!({ "path": first, "errors": errors })
        }
        Error::SchemaIncompatible(found) => {
            let paths: Vec<&str> = found.iter().map(|i| i.path.as_str()).collect();
            json!({ "paths": paths })
        }
        Error::IfVersionMissing(keys) | Error::IfVersionUnknown(keys) => json!({ "keys": keys }),
        Error::VersionConflict(found) => {
            let mismatches: Vec<Value> = found
                .iter()
                .map(|m| json!({"key": m.key, "expected": m.expected, "actual": m.actual}))
                .collect();
            json!({ "mismatches": mismatches, "versions": current })
        }
    }
}

fn refusal(
    error: StatusError,
    refs: &Refs,
    current: &BTreeMap<String, u64>,
) -> Result<Reject, String> {
    let detail = match &error {
        StatusError::NotReady { cards } | StatusError::GateOpen { cards } => {
            json!({ "cards": refs.cards(cards)? })
        }
        StatusError::BadTransition { from, to } => json!({"from": from, "to": to}),
        StatusError::Invalid(e) => error_detail(e, current),
        StatusError::Rejected(r) if r.code == "field_invalid" => {
            field_invalid(r.detail.as_deref().unwrap_or_default()).detail
        }
        StatusError::Rejected(r) => {
            let mut d = json!({ "cards": refs.cards(&r.cards)? });
            if !r.path.is_empty() {
                d["path"] = refs.path(&r.path)?;
            }
            if let Some(text) = &r.detail {
                d["message"] = Value::from(text.as_str());
            }
            d
        }
        StatusError::Bug(message) => return Ok(bug(message.as_str())),
        _ => Value::Null,
    };
    Ok(Reject {
        status: error.status(),
        code: error.code().into(),
        detail,
    })
}

struct StatusLogic<'a> {
    registry: &'a Registry,
    issue_id: String,
    issue_hash: String,
}

impl StatusLogic<'_> {
    fn decide_inner(
        &self,
        snapshot: &Snapshot,
        request: &WriteRequest,
    ) -> Result<Result<Decision, Reject>, String> {
        let base = &snapshot.base;
        let Some(head) = base.card.as_ref() else {
            // As the store answers a missing card: a plan-bound session cannot tell it
            // from one outside its plans.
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
        let body = match parse(&request.body) {
            Ok(body) => body,
            Err(reject) => return Ok(Err(reject)),
        };
        // An archived plan takes no card writes. Scope comes first: the store checked the
        // token, the project and the card's plan; a session may not force or skip gates.
        if base.plan_archived {
            let session = base.auth.scope == Scope::Session;
            let forced = body.request.force || body.request.ignore_gates;
            return Ok(Err(if session && forced {
                Reject {
                    status: 403,
                    code: "out_of_scope".into(),
                    detail: Value::Null,
                }
            } else {
                plan_archived()
            }));
        }
        // The store authorized the token and the project before the snapshot was read.
        let auth = Auth {
            token_valid: true,
            project_in_scope: true,
            plans: base.auth.plans.clone(),
        };
        let card = card_of(head)?;
        let reads = status::plan_reads(self.registry, Some(&card));
        let rows: Vec<&SchemaRow> = base.schemas.iter().chain(&snapshot.schemas).collect();
        let workflow = workflow_of(snapshot, &head.type_name)?;
        let types = types_of(&rows, Some(head.plan_id))?;
        let applied: Vec<String> = types
            .get(&head.type_name)
            .map(|d| d.schemas.clone())
            .unwrap_or_default();
        // Stored type settings may list a schema that has no project layer. Scope comes
        // first: a session may not force or skip gates.
        if let Some(reject) = undefined_refusal(&rows, &head.type_name, &applied) {
            let session = base.auth.scope == Scope::Session;
            let forced = body.request.force || body.request.ignore_gates;
            return Ok(Err(if session && forced {
                Reject {
                    status: 403,
                    code: "out_of_scope".into(),
                    detail: Value::Null,
                }
            } else {
                reject
            }));
        }
        let schemas = data_schemas(&rows, Some(head.plan_id), &applied)?;
        let data: Vec<&DataSchema> = schemas.iter().collect();
        // Only the cards a link rule looks at: the targets and the sources of incoming
        // links.
        let linked = |c: &&CardHead| {
            reads.cards.contains(&c.id) || snapshot.incoming.iter().any(|e| e.from == c.id)
        };
        let ends = snapshot
            .cards
            .iter()
            .filter(linked)
            .map(|c| end_of(c, &rows, &snapshot.decided))
            .collect::<Result<_, _>>()?;
        let links = LinkGraph {
            ends,
            reachable: vec![],
            incoming: snapshot
                .incoming
                .iter()
                .map(edge_of)
                .collect::<Result<_, _>>()?,
        };
        let claims = ClaimKeys {
            presented: body.claim_id.as_deref().map(|c| hex(&claim_hash(c))),
            issue_id: self.issue_id.clone(),
            issue_hash: self.issue_hash.clone(),
        };
        let plan = PlanSettings {
            lanes: snapshot.lanes.clone(),
            phases: snapshot.phases.clone(),
        };
        let decisions = decisions_of(snapshot);
        let groups = groups_of(snapshot);
        let input = StatusInput {
            auth: &auth,
            writer: writer_of(snapshot, request),
            card: Some(&card),
            workflow: &workflow,
            types: &types,
            links: &links,
            refs: &refs::answers(self.registry, &[Operation::Status], snapshot),
            plan: reads
                .specs
                .contains(&ReadSpec::PlanSettings)
                .then_some(&plan),
            decisions: decisions.as_deref(),
            groups: groups.as_deref(),
            data: &data,
            claims: &claims,
        };
        let decided = match status::decide(self.registry, &input, &body.request) {
            Ok(decided) => decided,
            Err(e) => {
                let project = request.route.project.as_deref().unwrap_or_default();
                let mut known = snapshot.cards.clone();
                known.push(head.clone());
                let refs = Refs {
                    project,
                    cards: &known,
                    plans: base.auth.plans.as_deref(),
                };
                return Ok(Err(refusal(e, &refs, &card.versions())?));
            }
        };
        // Module index paths come from the core's rows; the store reads their values
        // from the fields like the schema paths.
        let mut indexed = indexed_paths(&schemas);
        indexed.extend(decided.index_rows.iter().map(|r| r.path.clone()));
        indexed.sort();
        indexed.dedup();
        Ok(Ok(self.changes(head, &card, decided, indexed)?))
    }

    fn changes(
        &self,
        head: &CardHead,
        card: &Card,
        decided: StatusDecision,
        indexed: Vec<String>,
    ) -> Result<Decision, String> {
        let versions: Map<String, Value> = decided
            .card
            .versions()
            .iter()
            .map(|(k, v)| (k.clone(), Value::from(*v)))
            .collect();
        let response = json!({ "versions": versions });
        let Some(event) = decided.event else {
            if decided.claim_hash.is_some() {
                return Err("the core issued a claim without an event".into());
            }
            return Ok(Decision {
                changes: vec![],
                status: 200,
                response,
                claim_hash: None,
            });
        };
        let mut changes = Vec::new();
        if decided.card != *card {
            changes.push(Change::UpdateCard {
                id: head.id,
                title: None,
                fields: Value::Object(decided.card.fields.clone()),
                indexed,
            });
        }
        let mut flags = Map::new();
        if event.force {
            flags.insert("force".into(), Value::Bool(true));
        }
        if event.ignore_gates {
            flags.insert("ignoreGates".into(), Value::Bool(true));
            flags.insert(
                "skipped".into(),
                event
                    .skipped_gates
                    .iter()
                    .map(|c| json!({"card": c.card, "state": c.state, "kind": c.kind.map(LinkKind::as_str)}))
                    .collect(),
            );
        }
        changes.push(Change::Event(EventRow {
            seq: 0,
            kind: "status".into(),
            project_id: Some(head.project_id),
            plan_id: Some(head.plan_id),
            card: Some(crate::store::CardRef::Id(head.id)),
            versions: Some(Value::Object(versions)),
            flags: (!flags.is_empty()).then_some(Value::Object(flags)),
            from_state: Some(event.from_state),
            to_state: Some(event.to_state),
            note: event.note,
            pr_number: event.pr,
            payload: None,
            at: None,
        }));
        let mut inbox = Vec::new();
        for effect in decided.effects {
            match effect {
                Effect::RecordDecision { title, body } => changes.push(Change::RecordDecision {
                    card: head.id,
                    title,
                    body,
                    at: None,
                }),
                Effect::ReopenDecisions => changes.push(Change::ReopenDecisions { card: head.id }),
                Effect::AddInbox { kind, text } => inbox.push((kind, text)),
                Effect::SetOwnFields(_) => return Err("an unapplied field effect".into()),
            }
        }
        add_inbox(&mut changes, crate::store::CardRef::Id(head.id), inbox);
        let claim_hash = match decided.claim_hash {
            None => None,
            Some(issued) if issued == self.issue_hash => Some(claim_hash(&self.issue_id)),
            Some(_) => return Err("the core issued another claim".into()),
        };
        Ok(Decision {
            changes,
            status: 200,
            response,
            claim_hash,
        })
    }
}

/// 422 `plan_archived`: the plan takes no card writes.
pub(super) fn plan_archived() -> Reject {
    Reject {
        status: 422,
        code: "plan_archived".into(),
        detail: Value::Null,
    }
}

/// The x-indexed data field paths of the merged schemas, as `schema.field`.
pub(super) fn indexed_paths(schemas: &[DataSchema]) -> Vec<String> {
    let mut paths: Vec<String> = schemas
        .iter()
        .flat_map(|s| {
            s.fields
                .iter()
                .filter(|(_, f)| f.indexed)
                .map(move |(name, _)| format!("{}.{name}", s.name))
        })
        .collect();
    paths.sort();
    paths
}

impl WriteLogic for StatusLogic<'_> {
    fn plan_reads(&self, base: &Base, request: &WriteRequest) -> ReadPlan {
        // A body that does not parse reads nothing: decide parses it again first and
        // refuses it before it needs any of the reads.
        let (Some(head), Ok(_)) = (base.card.as_ref(), parse(&request.body)) else {
            return ReadPlan::default();
        };
        let Ok(card) = card_of(head) else {
            return ReadPlan::default();
        };
        if base.plan_archived {
            return ReadPlan::default();
        }
        let reads = status::plan_reads(self.registry, Some(&card));
        let sources = reads.specs.contains(&ReadSpec::LinkSources);
        let mut plan = ReadPlan {
            cards: reads.cards,
            incoming: if sources { vec![head.id] } else { vec![] },
            plan_settings: reads.specs.contains(&ReadSpec::PlanSettings),
            plan_decisions: reads.specs.contains(&ReadSpec::PlanDecisions),
            groups: (reads.specs.iter()).any(|s| matches!(s, ReadSpec::Groups { .. })),
            card_plans: true,
            workflows: true,
            decisions: true,
            ..ReadPlan::default()
        };
        refs::plan(
            self.registry,
            &[Operation::Status],
            &Map::new(),
            Some(head),
            &mut plan,
        );
        plan
    }

    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        self.decide_inner(snapshot, request)
            .unwrap_or_else(|m| Err(bug(m)))
    }
}

/// The links an edit added and removed, as an edit's event writes them; `None` when the
/// links only moved.
pub(super) fn link_changes(old: &[module::Link], new: &[module::Link]) -> Option<Value> {
    let item = |l: &module::Link| json!({"to": l.to, "kind": l.kind.as_str()});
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{StateRow, TransitionRow};
    use module::Caller::{Owner, Session};

    fn rows() -> WorkflowRows {
        let state = |key: &str, class: &str, rules: &str| StateRow {
            key: key.into(),
            label: key.into(),
            class: class.into(),
            initial: key == "todo",
            rules: rules.into(),
        };
        let step = |from: &str, to: &str, session_ok, owner_ok| TransitionRow {
            from: from.into(),
            to: to.into(),
            session_ok,
            owner_ok,
            rules: "[]".into(),
        };
        WorkflowRows {
            name: "custom".into(),
            states: vec![
                state("todo", "open", "[]"),
                state("held", "parked", "[]"),
                state("done", "done", r#"[{"rule": "record_decision"}]"#),
            ],
            transitions: vec![
                step("todo", "done", false, true),
                step("done", "todo", true, true),
                step("*", "held", true, false),
            ],
        }
    }

    #[test]
    fn a_stored_transition_says_who_may_take_it() {
        let workflow = workflow_from(&rows()).unwrap();
        let allows = |from, to| [Session, Owner].map(|c| workflow.allows(from, to, c));
        assert_eq!(allows("todo", "done"), [false, true]);
        assert_eq!(allows("done", "todo"), [true, true]);
        assert_eq!(allows("done", "held"), [true, false]);
    }

    #[test]
    fn stored_rules_are_read_and_a_bad_one_is_an_error() {
        let mut rows = rows();
        rows.transitions[0].rules = r#"[{"rule": "a.b", "n": 1}]"#.into();
        let workflow = workflow_from(&rows).unwrap();
        assert!(workflow.has_state_rule("record_decision"));
        let rule = &workflow.transitions()[0].rules[0];
        assert_eq!(
            (rule.rule.as_str(), &rule.settings["n"]),
            ("a.b", &json!(1))
        );
        for bad in ["x", "{}", "[1]", r#"[{"field": "x"}]"#] {
            rows.states[0].rules = bad.into();
            assert!(workflow_from(&rows).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_card_whose_fields_do_not_hold_its_code_is_not_read() {
        let mut head = CardHead {
            id: 1,
            code: "A1".into(),
            title: "First".into(),
            title_v: 1,
            fields: json!({"code": {"_v": 1, "value": "A1"}}),
            project_id: 1,
            plan_id: 1,
            type_name: "code".into(),
            state: "todo".into(),
            class: Some("open".into()),
            archived: false,
        };
        assert_eq!(card_of(&head).unwrap().code(), "A1");
        head.fields = json!({});
        assert!(card_of(&head).is_err());
    }
}
