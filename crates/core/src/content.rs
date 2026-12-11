//! Content writes: creating a card, and what such a write changes.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::card::{Card, VERSION_KEY};
use crate::error::{Error, FieldError, FieldReason};
use crate::module::{
    CardChange, CardHead, HookError, IndexRow, LinkGraph, Operation, PlanSettings, Registry,
    Reject, Snapshot, Source, TypeConfig, builtin_schema,
};
use crate::schema::{DataSchema, token};
use crate::workflow::Workflow;

/// Built-in schemas a new card's request may not carry: the server writes them.
const SERVER_WRITTEN: [&str; 3] = ["workflow", "lifecycle", "audit"];

/// A new card as the client sent it, card references already turned into ids.
#[derive(Debug, Clone, PartialEq)]
pub struct CreateRequest {
    pub code: String,
    pub title: String,
    /// The request's values by schema: `plan` (lane, phase, order), `type`, `links` and
    /// the data schemas the type applies.
    pub fields: Map<String, Value>,
}

/// Everything [`create`] looks at.
#[derive(Debug, Clone, Copy)]
pub struct CreateInput<'a> {
    /// Whether the caller is the owner; only the owner writes content.
    pub owner: bool,
    pub project_id: i64,
    pub plan_id: i64,
    /// The plan's workflow.
    pub workflow: &'a Workflow,
    /// The plan's effective type settings.
    pub types: &'a TypeConfig,
    /// The plan's lanes and phases.
    pub plan: &'a PlanSettings,
    /// The cards the request links to, as [`LinkGraph::ends`] (cards of other projects
    /// left out), and the edges reachable from them.
    pub links: &'a LinkGraph,
    /// The plan's merged data schemas; the type picks the ones it applies.
    pub schemas: &'a [DataSchema],
}

/// An accepted content write.
#[derive(Debug, Clone, PartialEq)]
pub struct ContentDecision {
    /// The card to commit.
    pub card: Card,
    pub index_rows: Vec<IndexRow>,
    /// The version keys this write set or bumped, with their new versions.
    pub versions: BTreeMap<String, u64>,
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
    if !input.owner {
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

    let mut draft = Card::new(0, &request.code, &request.title);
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
    draft.fields.insert(
        "workflow".into(),
        serde_json::json!({ VERSION_KEY: 1, "state": input.workflow.initial() }),
    );
    draft
        .fields
        .insert("lifecycle".into(), serde_json::json!({ VERSION_KEY: 1 }));

    let def = CardHead::of(&draft)
        .type_name
        .as_deref()
        .and_then(|t| input.types.get(t));
    let applied: Vec<&str> = def
        .map(|d| d.schemas.iter().map(String::as_str).collect())
        .unwrap_or_default();
    // With no known type the type module refuses the card: data is not looked at first.
    for (name, value) in request.fields.iter().filter(|_| def.is_some()) {
        if builtin_schema(name).is_some() {
            continue;
        }
        let path = format!("/fields/{}", token(name));
        if !applied.contains(&name.as_str()) {
            return Err(invalid(path, FieldReason::Unknown));
        }
        let schema = input
            .schemas
            .iter()
            .find(|s| s.name == *name)
            .ok_or_else(|| ContentError::Bug(format!("schema {name} is applied but not given")))?;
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
    let snap = Snapshot {
        card: &before,
        workflow: input.workflow,
        types: input.types,
        plan: Some(input.plan),
        links: Some(input.links),
    };
    let change = CardChange {
        op: Operation::Create,
        source: Source::Normal,
        force: false,
        pr_in_request: false,
        old: CardHead::of(&before),
        new: CardHead::of(&draft),
    };
    let decided = registry.run(&snap, &change, draft, &data, || Ok(()))?;
    if !decided.effects.is_empty() {
        return Err(ContentError::Bug(
            "a module asked for effects on create".into(),
        ));
    }
    Ok(ContentDecision {
        versions: decided.card.versions(),
        card: decided.card,
        index_rows: decided.index_rows,
    })
}
