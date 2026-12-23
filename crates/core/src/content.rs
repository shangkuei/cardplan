//! Content writes: creating a card, and what such a write changes.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use crate::card::{Card, VERSION_KEY};
use crate::error::{Error, FieldError, FieldReason};
use crate::module::{
    Caller, CardHead, Effect, Group, HookError, InboxItem, IndexRow, LinkGraph, LinkKind,
    Operation, PlanDecision, PlanSettings, RECORD_DECISION, RefReads, Registry, Reject, Source,
    TypeConfig, Write, Writer, builtin_schema,
};
use crate::schema::{DataSchema, token};
use crate::workflow::{PlanWorkflows, StateClass, Workflow};

const WORKFLOW_KEY: &str = "workflow";

/// Built-in schemas a new card's request may not carry: the server writes them.
const SERVER_WRITTEN: [&str; 4] = ["code", "workflow", "lifecycle", "audit"];

/// A new card as the client sent it, card references already turned into ids.
#[derive(Debug, Clone, PartialEq)]
pub struct CreateRequest {
    pub code: String,
    pub title: String,
    /// The request's values by schema: `plan` (lane, phase, order), `type`, `links`, and
    /// the data schemas and plugins the type uses.
    pub fields: Map<String, Value>,
}

/// Everything [`create`] looks at.
#[derive(Debug, Clone, Copy)]
pub struct CreateInput<'a> {
    /// Only the owner writes content.
    pub writer: Writer<'a>,
    pub project_id: i64,
    pub plan_id: i64,
    /// The plan's workflows; the type picks the one the card follows.
    pub workflows: &'a PlanWorkflows,
    /// The plan's effective type settings.
    pub types: &'a TypeConfig,
    /// The plan's lanes and phases.
    pub plan: &'a PlanSettings,
    /// The plan's current decisions, when a module asked for them.
    pub decisions: Option<&'a [PlanDecision]>,
    /// The groups open to the card's project, when a module asked for them.
    pub groups: Option<&'a [Group]>,
    /// The cards the request links to, as [`LinkGraph::ends`] (cards of other projects
    /// left out), and the edges reachable from them.
    pub links: &'a LinkGraph,
    /// The card reference reads the modules asked for.
    pub refs: &'a RefReads,
    /// The plan's merged data schemas; the type picks the ones it applies.
    pub schemas: &'a [DataSchema],
}

/// An accepted content write.
#[derive(Debug, Clone, PartialEq)]
pub struct ContentDecision {
    /// The card to commit.
    pub card: Card,
    pub index_rows: Vec<IndexRow>,
    /// The items the modules add to the inbox. They go with the write's event, and make
    /// one of a write that changes nothing else.
    pub inbox: Vec<InboxItem>,
    /// The version keys this write set or bumped, with their new versions.
    pub versions: BTreeMap<String, u64>,
    /// Whether the owner's force let an active card merge.
    pub forced: bool,
}

/// A refused content write.
#[derive(Debug, Clone, PartialEq)]
pub enum ContentError {
    OutOfScope,
    /// `field_invalid`, or an `ifVersion` refusal.
    Invalid(Error),
    /// Refused by a module, such as `card_archived` or `link_cycle`.
    Rejected(Reject),
    /// The input or a module broke a rule of the write path (500).
    Bug(String),
}

impl ContentError {
    /// The API error code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::OutOfScope => "out_of_scope",
            Self::Invalid(e) => e.code(),
            Self::Rejected(r) => r.code,
            Self::Bug(_) => "internal",
        }
    }

    /// The HTTP status that goes with [`ContentError::code`].
    pub fn status(&self) -> u16 {
        match self {
            Self::OutOfScope => 403,
            Self::Invalid(e) => e.status(),
            Self::Rejected(r) if r.code == "conflict" => 409,
            Self::Bug(_) => 500,
            Self::Rejected(_) => 422,
        }
    }
}

impl From<HookError> for ContentError {
    fn from(e: HookError) -> ContentError {
        match e {
            HookError::Reject(r) => ContentError::Rejected(r),
            HookError::Invalid(e) => ContentError::Invalid(e),
            HookError::Bug(s) => ContentError::Bug(s),
        }
    }
}

/// Decides a new card: the owner only; the card starts in the workflow's initial state
/// with every built-in schema at version 1 (`audit` is the store's), and its links,
/// lane, phase, type and data are checked as on any write.
pub fn create(
    registry: &Registry,
    input: &CreateInput<'_>,
    request: &CreateRequest,
) -> Result<ContentDecision, ContentError> {
    build(registry, input, request, 0, None)
}

/// Decides a new card as [`create`], with the id it is inserted with, so a batch whose
/// cards link to each other checks its links and cycles with the ids it writes.
pub fn create_as(
    registry: &Registry,
    input: &CreateInput<'_>,
    request: &CreateRequest,
    id: i64,
) -> Result<ContentDecision, ContentError> {
    build(registry, input, request, id, None)
}

/// What an import carries beyond a new card's request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imported {
    /// The id the card is inserted with, so cards of the same import can link to it.
    pub id: i64,
    /// The source's state; `None` starts the card in the workflow's initial state.
    pub state: Option<String>,
    /// The source's note.
    pub note: String,
    /// The card it is merged into.
    pub merged_into: Option<i64>,
}

/// Decides an imported card: as [`create`], with the source's state, note and merge,
/// and no claim. The links module checks the links against `input.links`, which holds
/// the cards of the import (this one included); transitions, gates and readiness are
/// not checked. A note over the workflow note limit, or a merge into the card itself,
/// is `field_invalid`.
pub fn import(
    registry: &Registry,
    input: &CreateInput<'_>,
    request: &CreateRequest,
    imported: &Imported,
) -> Result<ContentDecision, ContentError> {
    build(registry, input, request, imported.id, Some(imported))
}

fn build(
    registry: &Registry,
    input: &CreateInput<'_>,
    request: &CreateRequest,
    id: i64,
    imported: Option<&Imported>,
) -> Result<ContentDecision, ContentError> {
    if input.writer.caller != Caller::Owner {
        return Err(ContentError::OutOfScope);
    }
    let invalid = |path: String, reason| {
        ContentError::Invalid(Error::FieldInvalid(vec![FieldError { path, reason }]))
    };
    if let Some(name) = SERVER_WRITTEN
        .iter()
        .find(|name| request.fields.contains_key(**name))
    {
        return Err(invalid(
            format!("/fields/{name}"),
            FieldReason::ServerManaged,
        ));
    }

    let mut draft = Card::new(id, &request.code, &request.title);
    let field = |name: &str| request.fields.get(name).cloned();
    let write = |draft: &mut Card, name: &str, value: Value| {
        builtin_schema(name)
            .ok_or_else(|| ContentError::Bug(format!("{name} is not a built-in schema")))?
            .write(draft, &value, false)
            .map_err(ContentError::Invalid)
    };
    let object = |v: Option<Value>| {
        v.filter(|v| !v.is_null())
            .unwrap_or(Value::Object(Map::new()))
    };
    write(&mut draft, "plan", object(field("plan")))?;
    write(&mut draft, "type", object(field("type")))?;
    let links = match field("links") {
        Some(Value::Object(l)) if !l.contains_key("items") => {
            let mut l = l;
            l.insert("items".into(), Value::Array(vec![]));
            Value::Object(l)
        }
        Some(v) if !v.is_null() => v,
        _ => serde_json::json!({ "items": [] }),
    };
    write(&mut draft, "links", links)?;

    // What only the server writes: where the card belongs, its state, its lifecycle.
    let plan = draft
        .fields
        .entry("plan")
        .or_insert_with(|| serde_json::json!({ VERSION_KEY: 1 }));
    plan["project_id"] = Value::from(input.project_id);
    plan["plan_id"] = Value::from(input.plan_id);
    let type_name = CardHead::of(&draft).type_name;
    let follows = input.workflows.of(type_name.as_deref());
    let mut workflow = serde_json::json!({ VERSION_KEY: 1, "state": follows.initial() });
    let mut lifecycle = serde_json::json!({ VERSION_KEY: 1 });
    if let Some(imported) = imported {
        let chars = imported.note.chars().count();
        if u64::try_from(chars).map_or(true, |n| n > crate::module::NOTE_MAX_LENGTH) {
            return Err(invalid(
                "/fields/workflow/note".into(),
                FieldReason::TooLong {
                    max: crate::module::NOTE_MAX_LENGTH,
                },
            ));
        }
        // A merge names another card of the import, which `input.links` holds.
        if imported
            .merged_into
            .is_some_and(|to| to == imported.id || !input.links.ends.iter().any(|e| e.id == to))
        {
            return Err(invalid(
                "/fields/lifecycle/merged_into".into(),
                FieldReason::NotInEnum,
            ));
        }
        if let Some(state) = &imported.state {
            if follows.class_of(state).is_none() {
                return Err(invalid(
                    "/fields/workflow/state".into(),
                    FieldReason::NotInEnum,
                ));
            }
            workflow["state"] = Value::from(state.as_str());
        }
        if !imported.note.is_empty() {
            workflow["note"] = Value::from(imported.note.as_str());
        }
        if let Some(to) = imported.merged_into {
            lifecycle["merged_into"] = Value::from(to);
        }
    }
    draft.fields.insert("workflow".into(), workflow);
    draft.fields.insert("lifecycle".into(), lifecycle);

    let def = type_name.as_deref().and_then(|t| input.types.get(t));
    let applied: Vec<&str> = def.map(|d| d.field_keys()).unwrap_or_default();
    // With no known type the type module refuses the card: data is not looked at first.
    for (name, value) in request.fields.iter().filter(|_| def.is_some()) {
        if builtin_schema(name).is_some() {
            continue;
        }
        let path = format!("/fields/{}", token(name));
        if !applied.contains(&name.as_str()) {
            return Err(invalid(path, FieldReason::Unknown));
        }
        if def.is_some_and(|d| d.uses(name)) {
            write_plugin(registry, &mut draft, name, value)?;
            continue;
        }
        let schema = input
            .schemas
            .iter()
            .find(|s| s.name == *name)
            .ok_or_else(|| ContentError::Bug(format!("schema {name} is applied but not given")))?;
        let value = &schema.stored_form(value);
        schema
            .validate_request(value, &path)
            .map_err(ContentError::Invalid)?;
        // `null`, `{}` and only `null`s are no value: the card is created without it.
        let empty = value
            .as_object()
            .is_some_and(|o| o.values().all(Value::is_null));
        if value.is_null() || empty {
            continue;
        }
        draft
            .write_data_schema(name, value)
            .map_err(ContentError::Invalid)?;
    }
    let data: Vec<&DataSchema> = input
        .schemas
        .iter()
        .filter(|s| applied.contains(&s.name.as_str()))
        .collect();

    let before = Card::new(0, "", "");
    let write = Write {
        op: Operation::Create,
        source: if imported.is_some() {
            Source::Import
        } else {
            Source::Normal
        },
        force: false,
        sent: &[],
        stored: &before,
        writer: input.writer,
        workflow: follows,
        stored_workflow: follows,
        types: input.types,
        data: &data,
        plan: Some(input.plan),
        decisions: input.decisions,
        groups: input.groups,
        links: Some(input.links),
        refs: input.refs,
    };
    let decided = registry.run(&write, draft, || Ok(()))?;
    // An import gives a card its source state at once; the server's snapshot mapping
    // gives no type a workflow with the `record_decision` rule, so none records a
    // decision here.
    Ok(ContentDecision {
        forced: false,
        versions: decided.card.versions(),
        card: decided.card,
        index_rows: decided.index_rows,
        inbox: inbox_of(decided.effects)?,
    })
}

/// A content edit as the client sent it, card references already turned into ids.
#[derive(Debug, Clone, PartialEq)]
pub struct EditRequest {
    /// The new title, when the request sends one.
    pub title: Option<String>,
    /// The request's values by schema: `plan`, `type` and a plugin's fields merge field by
    /// field, `links` replaces its items, a data schema is replaced whole. `null` clears a
    /// data schema or a plugin's data.
    pub fields: Map<String, Value>,
    pub if_version: BTreeMap<String, u64>,
    /// The owner's force: merging an active card clears its claim.
    pub force: bool,
}

/// Everything [`edit`] looks at besides the card.
#[derive(Debug, Clone, Copy)]
pub struct EditInput<'a> {
    /// Only the owner writes content.
    pub writer: Writer<'a>,
    /// The plan's workflows; the card's type picks the one it follows.
    pub workflows: &'a PlanWorkflows,
    /// The effective type settings of the card's plan.
    pub types: &'a TypeConfig,
    /// The plan's lanes and phases.
    pub plan: &'a PlanSettings,
    /// The plan's current decisions, when a module asked for them.
    pub decisions: Option<&'a [PlanDecision]>,
    /// The groups open to the card's project, when a module asked for them.
    pub groups: Option<&'a [Group]>,
    /// The cards the card links to before and after the write and the sources of its
    /// incoming links, the edges reachable from the new targets, and the incoming edges.
    pub links: &'a LinkGraph,
    /// The card reference reads the modules asked for.
    pub refs: &'a RefReads,
    /// The plan's merged data schemas, at least those the old and the new type apply.
    pub schemas: &'a [DataSchema],
    /// Whether the card ever recorded a decision.
    pub decision_history: bool,
    /// The card the request merges into, when it names one of the project.
    pub merge_target: Option<MergeTarget>,
    /// Stored merges `(card, merged into)` followed from the merge target.
    pub merge_chain: &'a [(i64, i64)],
}

/// A merge target as the merge rules see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MergeTarget {
    pub id: i64,
    pub archived: bool,
    /// Whether the target's plan is archived.
    pub plan_archived: bool,
}

/// Refused keys of an edit: the server writes these.
const NOT_EDITABLE: [&str; 3] = ["code", "workflow", "audit"];

/// Decides a content edit of `card`: the owner only; the keys the request names must be
/// in `ifVersion` and match, then the title, built-in, plugin and data values are written, a
/// type change and a merge or unmerge are checked (`force` lets an active card merge),
/// and the modules check the result.
pub fn edit(
    registry: &Registry,
    input: &EditInput<'_>,
    card: &Card,
    request: &EditRequest,
) -> Result<ContentDecision, ContentError> {
    if input.writer.caller != Caller::Owner {
        return Err(ContentError::OutOfScope);
    }
    let invalid = |path: String, reason| {
        ContentError::Invalid(Error::FieldInvalid(vec![FieldError { path, reason }]))
    };
    let old_type = CardHead::of(card).type_name;
    let new_type = match request.fields.get("type").and_then(|t| t.get("name")) {
        Some(Value::String(name)) => Some(name.clone()),
        _ => old_type.clone(),
    };
    // An unknown new type is what is wrong, whatever else the write sends or misses.
    if new_type != old_type
        && !new_type
            .as_deref()
            .is_some_and(|t| input.types.get(t).is_some())
    {
        return Err(ContentError::Rejected(
            Reject::new("type", "field_invalid").with_detail("/fields/type/name"),
        ));
    }
    if let Some(name) = NOT_EDITABLE
        .iter()
        .find(|name| request.fields.contains_key(**name))
    {
        return Err(invalid(
            format!("/fields/{name}"),
            FieldReason::ServerManaged,
        ));
    }
    let new_applied = new_type
        .as_deref()
        .and_then(|t| input.types.get(t))
        .map(|d| d.field_keys())
        .unwrap_or_default();
    for (name, value) in &request.fields {
        if builtin_schema(name).is_some() {
            continue;
        }
        let path = format!("/fields/{}", token(name));
        // A plugin's fields merge, so only `null` clears them.
        let empty = match registry.plugin(name) {
            Some(_) => value.is_null(),
            None => no_value(value),
        };
        // Clearing is how a type change drops data. It changes nothing where there is
        // none, so it may be sent again: only a name no type lists is refused.
        let known = || {
            card.fields.contains_key(name)
                || input
                    .types
                    .iter()
                    .any(|(_, d)| d.field_keys().contains(&name.as_str()))
        };
        let clears = empty && known();
        if !new_applied.contains(&name.as_str()) && !clears {
            return Err(invalid(path, FieldReason::Unknown));
        }
    }

    let mut named: BTreeSet<String> = request.fields.keys().cloned().collect();
    if request.title.is_some() {
        named.insert(crate::card::TITLE_KEY.to_owned());
    }
    // A merge, an unmerge or a new type can move the workflow too: a workflow version sent
    // with it is checked.
    let moves = ["lifecycle", "type"]
        .iter()
        .any(|n| request.fields.contains_key(*n));
    if moves && request.if_version.contains_key(WORKFLOW_KEY) {
        named.insert(WORKFLOW_KEY.to_owned());
    }
    card.check_if_version(&new_applied, &named, &request.if_version)
        .map_err(ContentError::Invalid)?;

    let mut draft = card.clone();
    if let Some(title) = &request.title
        && *title != card.title
    {
        draft.set_title(title).map_err(ContentError::Invalid)?;
    }
    for name in ["plan", "type", "links", "lifecycle"] {
        if let Some(value) = request.fields.get(name) {
            builtin_schema(name)
                .ok_or_else(|| ContentError::Bug(format!("{name} is not a built-in schema")))?
                .write(&mut draft, value, false)
                .map_err(ContentError::Invalid)?;
        }
    }
    let listed = new_type.as_deref().and_then(|t| input.types.get(t));
    for (name, value) in &request.fields {
        if builtin_schema(name).is_some() {
            continue;
        }
        if registry.plugin(name).is_some() || listed.is_some_and(|d| d.uses(name)) {
            write_plugin(registry, &mut draft, name, value)?;
            continue;
        }
        let path = format!("/fields/{}", token(name));
        let schema = input.schemas.iter().find(|s| s.name == *name);
        let value = &schema.map_or_else(|| value.clone(), |s| s.stored_form(value));
        if let Some(schema) = schema {
            schema
                .validate_request(value, &path)
                .map_err(ContentError::Invalid)?;
        } else if !no_value(value) {
            return Err(ContentError::Bug(format!(
                "schema {name} is applied but not given"
            )));
        }
        // Only a schema the write changes gets a new version.
        let wanted: Map<String, Value> = value
            .as_object()
            .map(|o| {
                o.iter()
                    .filter(|(_, v)| !v.is_null())
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let current: Map<String, Value> = card
            .live(name)
            .and_then(Value::as_object)
            .map(|o| {
                o.iter()
                    .filter(|(k, _)| *k != VERSION_KEY)
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .unwrap_or_default();
        if wanted == current {
            continue;
        }
        draft
            .write_data_schema(name, value)
            .map_err(ContentError::Invalid)?;
    }

    let from = input.workflows.of(old_type.as_deref());
    let follows = input.workflows.of(new_type.as_deref());
    let type_changed = CardHead::of(&draft).type_name != old_type;
    if type_changed {
        check_type_change(input, card, &draft)?;
        // Only an open card gets here. It keeps its state where the new workflow has it in
        // the same class, else it starts again.
        let state = CardHead::of(card).state;
        let kept = state.is_some_and(|s| follows.class_of(&s) == from.class_of(&s));
        if !kept {
            release(card, &mut draft, Some(follows.initial()))?;
        }
        // What the new type no longer applies must be cleared in the same request.
        // Any data the card still holds counts, also what no type applies any more.
        if let Some(name) = draft.fields.keys().find(|n| {
            builtin_schema(n).is_none()
                && !new_applied.contains(&n.as_str())
                && draft.live(n).is_some()
        }) {
            return Err(invalid(
                format!("/fields/{}", token(name)),
                FieldReason::Unknown,
            ));
        }
    }

    let merge = check_merge(input, card, &mut draft, request.force)?;
    let forced = merge.is_some_and(|(_, forced)| forced);
    let merge = merge.map(|(merge, _)| merge);

    let data: Vec<&DataSchema> = input
        .schemas
        .iter()
        .filter(|s| new_applied.contains(&s.name.as_str()))
        .collect();
    let op = match merge {
        _ if type_changed => Operation::ChangeType,
        Some(Merge::Into) => Operation::Merge,
        Some(Merge::Out) => Operation::Unmerge,
        None => Operation::Content,
    };
    let write = Write {
        op,
        source: Source::Normal,
        // Force only means something when it let an active card merge.
        force: forced && op == Operation::Merge,
        sent: &[],
        stored: card,
        writer: input.writer,
        workflow: follows,
        stored_workflow: from,
        types: input.types,
        data: &data,
        plan: Some(input.plan),
        decisions: input.decisions,
        groups: input.groups,
        links: Some(input.links),
        refs: input.refs,
    };
    let decided = registry.run(&write, draft, || Ok(()))?;
    let before = card.versions();
    let versions = decided
        .card
        .versions()
        .into_iter()
        .filter(|(k, v)| before.get(k) != Some(v))
        .collect();
    Ok(ContentDecision {
        forced,
        versions,
        card: decided.card,
        index_rows: decided.index_rows,
        inbox: inbox_of(decided.effects)?,
    })
}

/// The inbox items among the effects of a content write, which has no others.
fn inbox_of(effects: Vec<Effect>) -> Result<Vec<InboxItem>, ContentError> {
    let item = |effect| match effect {
        Effect::AddInbox { kind, text } => Ok((kind, text)),
        other => Err(ContentError::Bug(format!(
            "a module asked for {other:?} outside a status write"
        ))),
    };
    effects.into_iter().map(item).collect()
}

/// A card's type changes only while it is in the open class with no decision history; a
/// card that records decisions keeps doing so while finish links point at it, and a
/// merged card never becomes one.
fn check_type_change(input: &EditInput<'_>, card: &Card, draft: &Card) -> Result<(), ContentError> {
    let locked = || ContentError::Rejected(Reject::new("type", "type_locked"));
    let open = CardHead::of(card)
        .state
        .and_then(|s| workflow_of(input, card).class_of(&s))
        == Some(StateClass::Open);
    if !open || input.decision_history {
        return Err(locked());
    }
    let records = |c: &Card| records_decision(input, c);
    let pointed_at = input
        .links
        .incoming
        .iter()
        .any(|e| e.to == card.id && e.kind == LinkKind::Finish);
    if records(card) && !records(draft) && pointed_at {
        return Err(locked());
    }
    // As the write leaves it: unmerging in the same write lifts the rule.
    if merge_of(draft).is_some() && records(draft) {
        return Err(locked());
    }
    Ok(())
}

/// Whether finishing `card` records a decision, by its workflow's rule.
fn records_decision(input: &EditInput<'_>, card: &Card) -> bool {
    workflow_of(input, card).has_state_rule(RECORD_DECISION)
}

/// The workflow `card` follows by its type.
fn workflow_of<'a>(input: &EditInput<'a>, card: &Card) -> &'a Workflow {
    let type_name = CardHead::of(card).type_name;
    input.workflows.of(type_name.as_deref())
}

/// How a write changes the card's merge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Merge {
    /// Merged into a card, or into another one.
    Into,
    Out,
}

/// The card's `lifecycle.merged_into` as stored, when it is not null: the card counts
/// as merged whatever number it holds.
pub fn merge_of(card: &Card) -> Option<&Value> {
    card.live("lifecycle")
        .and_then(|l| l.get("merged_into"))
        .filter(|v| !v.is_null())
}

/// Whether two stored merges name the same target: the same target in another number
/// form (`7.0` stored, `7` sent) is no change, and whole numbers compare exactly.
pub fn same_merge(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => match (a.as_i64(), b.as_i64()) {
            (Some(x), Some(y)) => x == y,
            _ => a == b || (a.as_f64().is_some() && a.as_f64() == b.as_f64()),
        },
        _ => false,
    }
}

/// The merge rules, and what a merge or unmerge does to the workflow: merging an active
/// card takes the owner's force and clears its claim; unmerging one returns it to the
/// workflow's initial state. Either way an active card's workflow gets a new version.
fn check_merge(
    input: &EditInput<'_>,
    card: &Card,
    draft: &mut Card,
    force: bool,
) -> Result<Option<(Merge, bool)>, ContentError> {
    if same_merge(merge_of(card), merge_of(draft)) {
        return Ok(None);
    }
    let new = merge_of(draft).map(|v| v.as_i64());
    let path = "/fields/lifecycle/merged_into";
    let invalid =
        || ContentError::Rejected(Reject::new("lifecycle", "field_invalid").with_detail(path));
    // A card merged before holds no claim: moving it to another target needs no force.
    let active = CardHead::of(card)
        .state
        .and_then(|s| workflow_of(input, card).class_of(&s))
        == Some(StateClass::Active)
        && !(merge_of(card).is_some() && new.is_some());
    let merge = match new {
        Some(None) => return Err(invalid()),
        Some(Some(to)) => {
            let Some(target) = input.merge_target.filter(|t| t.id == to) else {
                return Err(invalid());
            };
            if to == card.id || chain_reaches(input.merge_chain, to, card.id) {
                return Err(invalid());
            }
            if records_decision(input, draft) {
                return Err(invalid());
            }
            if target.plan_archived {
                return Err(ContentError::Rejected(Reject::new(
                    "lifecycle",
                    "plan_archived",
                )));
            }
            if target.archived {
                return Err(ContentError::Rejected(
                    Reject::new("lifecycle", "card_archived")
                        .with_detail("the merge target is archived"),
                ));
            }
            if active && !force {
                return Err(ContentError::Rejected(Reject::new(
                    "lifecycle",
                    "card_active",
                )));
            }
            Merge::Into
        }
        None => Merge::Out,
    };
    if active {
        let initial = (merge == Merge::Out).then(|| workflow_of(input, draft).initial());
        release(card, draft, initial)?;
    }
    Ok(Some((merge, active && merge == Merge::Into)))
}

/// Clears an active card's claim, and moves it to `initial` when given; the workflow
/// always gets a new version.
fn release(card: &Card, draft: &mut Card, initial: Option<&str>) -> Result<(), ContentError> {
    let mut value = serde_json::json!({"claim_hash": null, "claimed_at": null});
    if let Some(state) = initial {
        value["state"] = Value::from(state);
    }
    let before = card.versions().get(WORKFLOW_KEY).copied();
    builtin_schema(WORKFLOW_KEY)
        .ok_or_else(|| ContentError::Bug("workflow is not a built-in schema".into()))?
        .write(draft, &value, true)
        // No request names the workflow: stored data it cannot advance is the server's.
        .map_err(|e| ContentError::Bug(format!("workflow cannot be written: {e:?}")))?;
    if draft.versions().get(WORKFLOW_KEY).copied() == before {
        // A workflow stored without a version is at version 0.
        let v = before
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| ContentError::Bug("workflow version cannot advance".into()))?;
        draft.fields[WORKFLOW_KEY][VERSION_KEY] = Value::from(v);
    }
    Ok(())
}

/// Everything [`archive`] looks at besides the card.
#[derive(Debug, Clone, Copy)]
pub struct ArchiveInput<'a> {
    /// Only the owner archives. The write's time is stored as `lifecycle.archived_at`.
    pub writer: Writer<'a>,
    /// The workflow of the card's plan.
    pub workflow: &'a Workflow,
    /// The effective type settings of the card's plan.
    pub types: &'a TypeConfig,
    /// The plan's lanes and phases.
    pub plan: &'a PlanSettings,
    /// The plan's current decisions, when a module asked for them.
    pub decisions: Option<&'a [PlanDecision]>,
    /// The groups open to the card's project, when a module asked for them.
    pub groups: Option<&'a [Group]>,
    /// The side the links module reads: the sources of incoming links with the incoming
    /// edges when archiving, the card's link targets when unarchiving. Empty for a card
    /// that is done or merged, since it stays closed and no link rule applies.
    pub links: &'a LinkGraph,
    /// The card reference reads the modules asked for.
    pub refs: &'a RefReads,
    /// The plan's merged data schemas, at least those the card's type applies.
    pub schemas: &'a [DataSchema],
}

/// An archive or unarchive request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveRequest {
    /// `true` archives the card, `false` unarchives it.
    pub archived: bool,
    /// The client's `ifVersion`; `lifecycle` must be named, and `workflow` is checked
    /// when sent.
    pub if_version: BTreeMap<String, u64>,
    /// The owner's force: an active, unmerged card archives only with it, and its claim
    /// is cleared.
    pub force: bool,
}

/// Decides archiving or unarchiving `card`: the owner only, with `ifVersion.lifecycle`.
/// Archiving an active card takes force and clears its claim; unarchiving an active card
/// returns it to the workflow's initial state. A card already in the asked state changes
/// nothing. The links module checks the cards waiting on it (archive) and the cards it
/// waits on (unarchive).
pub fn archive(
    registry: &Registry,
    input: &ArchiveInput<'_>,
    card: &Card,
    request: &ArchiveRequest,
) -> Result<ContentDecision, ContentError> {
    if input.writer.caller != Caller::Owner {
        return Err(ContentError::OutOfScope);
    }
    let applied: Vec<&str> = CardHead::of(card)
        .type_name
        .and_then(|t| input.types.get(&t))
        .map(|d| d.field_keys())
        .unwrap_or_default();
    let mut named = BTreeSet::from(["lifecycle".to_owned()]);
    // Archiving can move the workflow too: a workflow version sent with it is checked.
    if request.if_version.contains_key(WORKFLOW_KEY) {
        named.insert(WORKFLOW_KEY.to_owned());
    }
    card.check_if_version(&applied, &named, &request.if_version)
        .map_err(ContentError::Invalid)?;
    let archived = card
        .live("lifecycle")
        .and_then(|l| l.get("archived_at"))
        .is_some_and(|v| !v.is_null());
    let mut draft = card.clone();
    if archived == request.archived {
        return Ok(ContentDecision {
            forced: false,
            versions: BTreeMap::new(),
            card: draft,
            index_rows: vec![],
            inbox: vec![],
        });
    }
    let active = CardHead::of(card)
        .state
        .and_then(|s| input.workflow.class_of(&s))
        == Some(StateClass::Active);
    // A merged card is not worked on: it needs no force and keeps its state.
    let releasable = active && merge_of(card).is_none();
    let forced = request.archived && releasable;
    if forced && !request.force {
        return Err(ContentError::Rejected(Reject::new(
            "lifecycle",
            "card_active",
        )));
    }
    let at = if request.archived {
        Value::from(input.writer.now)
    } else {
        Value::Null
    };
    builtin_schema("lifecycle")
        .ok_or_else(|| ContentError::Bug("lifecycle is not a built-in schema".into()))?
        .write(&mut draft, &serde_json::json!({ "archived_at": at }), true)
        .map_err(|e| ContentError::Bug(format!("lifecycle cannot be written: {e:?}")))?;
    if releasable {
        // Archiving clears the claim; unarchiving also returns the card to the start.
        let initial = (!request.archived).then(|| input.workflow.initial());
        release(card, &mut draft, initial)?;
    }
    let data: Vec<&DataSchema> = input
        .schemas
        .iter()
        .filter(|s| applied.contains(&s.name.as_str()))
        .collect();
    let op = if request.archived {
        Operation::Archive
    } else {
        Operation::Unarchive
    };
    let write = Write {
        op,
        source: Source::Normal,
        force: forced,
        sent: &[],
        stored: card,
        writer: input.writer,
        workflow: input.workflow,
        stored_workflow: input.workflow,
        types: input.types,
        data: &data,
        plan: Some(input.plan),
        decisions: input.decisions,
        groups: input.groups,
        links: Some(input.links),
        refs: input.refs,
    };
    let decided = registry.run(&write, draft, || Ok(()))?;
    let before = card.versions();
    let versions = decided
        .card
        .versions()
        .into_iter()
        .filter(|(k, v)| before.get(k) != Some(v))
        .collect();
    Ok(ContentDecision {
        forced,
        versions,
        card: decided.card,
        index_rows: decided.index_rows,
        inbox: inbox_of(decided.effects)?,
    })
}

/// Whether following stored merges from `from` reaches `to`.
fn chain_reaches(chain: &[(i64, i64)], from: i64, to: i64) -> bool {
    let mut at = from;
    let mut seen = BTreeSet::new();
    while let Some(&(_, next)) = chain.iter().find(|(c, _)| *c == at) {
        if next == to {
            return true;
        }
        if !seen.insert(next) {
            return false;
        }
        at = next;
    }
    false
}

/// Writes a request's value for the plugin `name`. One that owns no schema, or that this
/// server lacks, has no fields to write, but data the card still holds under its name can
/// be cleared.
fn write_plugin(
    registry: &Registry,
    draft: &mut Card,
    name: &str,
    value: &Value,
) -> Result<(), ContentError> {
    let Some(schema) = registry.plugin(name).and_then(|m| m.schema()) else {
        if value.is_null() {
            return match draft.live(name) {
                Some(_) => draft
                    .write_data_schema(name, value)
                    .map_err(ContentError::Invalid),
                None => Ok(()),
            };
        }
        return Err(ContentError::Invalid(Error::FieldInvalid(vec![
            FieldError {
                path: format!("/fields/{}", token(name)),
                reason: FieldReason::Unknown,
            },
        ])));
    };
    schema
        .write_plugin(draft, value)
        .map_err(ContentError::Invalid)
}

/// `null`, `{}` or an object of only `null`s: a data schema value that clears.
fn no_value(value: &Value) -> bool {
    value.is_null()
        || value
            .as_object()
            .is_some_and(|o| o.values().all(Value::is_null))
}
