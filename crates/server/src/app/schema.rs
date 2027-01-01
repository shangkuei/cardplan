//! Schemas: listing what a project or plan uses, and writing a data schema layer or
//! the type settings of a layer.

use super::plugins;
use super::status::{card_of, data_schemas, indexed_paths, segment, types_of};
use super::token::{Caller, ReadScope};
use super::types;
use super::write::App;
use crate::store::{
    Base, CardHead, Change, Decision, EventRow, Outcome, ReadPlan, ReadStore, Reject, Rejection,
    SchemaRow, Scope, Snapshot, StoreError, WriteLogic, WriteRequest, WriteStore,
};
use cardplan_core::error::{Error, Incompatibility, IncompatibleReason};
use cardplan_core::module::{
    BUILTIN_ORDER, ModuleSchema, ModuleType, Registry, TypeConfig, builtin_schema,
};
use cardplan_core::schema::{
    DataSchema, FieldType, Layer, SchemaDef, check_initial_extension, check_plan_change,
    check_project_change, check_schema_name, merge,
};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::collections::hash_map::Entry;

/// The name the type settings are stored under.
pub const TYPE: &str = "type";

/// The schemas of `project`, or of its plan `plan`, that `caller` may read: merged, or
/// with `raw` the layer's own definitions with their versions. A project or plan the
/// caller cannot reach is [`Rejection::OutOfScope`] for sessions; one that does not exist
/// is [`Rejection::NotFound`] for owners.
pub async fn list<S: ReadStore>(
    store: &S,
    registry: &Registry,
    caller: &Caller,
    project: &str,
    plan: Option<&str>,
    raw: bool,
) -> Result<Result<Value, Rejection>, StoreError> {
    let missing = || {
        Ok(Err(if caller.scope == Scope::Owner {
            Rejection::NotFound
        } else {
            Rejection::OutOfScope
        }))
    };
    let scope = caller.read_scope(project);
    if scope.is_none() {
        return Ok(Err(Rejection::OutOfScope));
    }
    let Some(set) = store.schemas(project).await? else {
        return missing();
    };
    let plan_id = match plan {
        None => None,
        Some(slug) => {
            if let Some(ReadScope::Plans(plans)) = &scope
                && !plans.iter().any(|p| p == slug)
            {
                return Ok(Err(Rejection::OutOfScope));
            }
            match set.plans.iter().find(|(_, s)| s == slug) {
                Some((id, _)) => Some(*id),
                None => return missing(),
            }
        }
    };
    let rows: Vec<&SchemaRow> = set.rows.iter().collect();
    let listed = if raw {
        rows.iter()
            .filter(|r| r.plan_id == plan_id)
            .map(|r| {
                json!({
                    "name": r.name,
                    "kind": if r.name == TYPE { "config" } else { "data" },
                    "version": r.version,
                    "definition": r.body,
                })
            })
            .collect()
    } else {
        merged(registry, &rows, plan_id).map_err(StoreError::Internal)?
    };
    Ok(Ok(json!({ "schemas": listed })))
}

/// The merged schemas in scope: built-in, then those of the plugins a type lists, then
/// the type settings, then data schemas.
fn merged(
    registry: &Registry,
    rows: &[&SchemaRow],
    plan: Option<i64>,
) -> Result<Vec<Value>, String> {
    let mut out: Vec<Value> = BUILTIN_ORDER
        .iter()
        .filter_map(|name| builtin_schema(name))
        .map(|s| json!({"name": s.name, "kind": "builtin", "definition": module_json(s)}))
        .collect();
    if rows
        .iter()
        .any(|r| r.name == TYPE && (r.plan_id.is_none() || r.plan_id == plan))
    {
        let types = types_of(rows, plan)?;
        for plugin in plugins::used(registry, &types) {
            let Some(schema) = plugin.schema() else {
                continue;
            };
            let mut definition = module_json(schema);
            for path in plugin.index_paths() {
                let field = path.split_once('.').map_or("", |(_, f)| f);
                definition["properties"][field]["x-indexed"] = Value::Bool(true);
            }
            out.push(json!({"name": schema.name, "kind": "plugin", "definition": definition}));
        }
        out.push(json!({"name": TYPE, "kind": "config", "definition": config_json(&types)}));
    }
    let names: Vec<String> = rows
        .iter()
        .filter(|r| r.plan_id.is_none() && r.name != TYPE)
        .map(|r| r.name.clone())
        .collect();
    for schema in data_schemas(rows, plan, &names)? {
        out.push(json!({"name": schema.name, "kind": "data", "definition": data_json(&schema)}));
    }
    Ok(out)
}

fn type_json(ty: FieldType) -> Value {
    match ty {
        FieldType::Scalar(s) => json!({"type": s.as_str()}),
        FieldType::Array(s) => json!({"type": "array", "items": {"type": s.as_str()}}),
    }
}

/// A merged data schema in the subset it was written in.
pub fn data_json(schema: &DataSchema) -> Value {
    let mut properties = Map::new();
    for (name, f) in &schema.fields {
        let mut field = type_json(f.ty);
        let obj = field.as_object_mut().expect("type_json gives an object");
        if let Some(items) = obj.get_mut("items").and_then(Value::as_object_mut) {
            if let Some(values) = &f.items.enum_values {
                items.insert("enum".to_owned(), Value::from(values.clone()));
            }
            if let Some(format) = f.items.format {
                items.insert("format".to_owned(), format.as_str().into());
            }
        }
        let mut set = |key: &str, value: Option<Value>| {
            if let Some(v) = value {
                obj.insert(key.to_owned(), v);
            }
        };
        set("enum", f.enum_values.clone().map(Value::from));
        set("format", f.format.map(|x| x.as_str().into()));
        set("maxLength", f.max_length.map(Value::from));
        set("maxItems", f.max_items.map(Value::from));
        set("title", f.title.clone().map(Value::from));
        set("description", f.description.clone().map(Value::from));
        set("x-indexed", f.indexed.then_some(Value::Bool(true)));
        set("x-role", f.role.as_ref().map(|r| Value::from(r.as_str())));
        properties.insert(name.clone(), field);
    }
    let mut out = json!({"type": "object", "properties": properties});
    if !schema.required.is_empty() {
        out["required"] = schema.required.iter().cloned().collect();
    }
    for (key, value) in [
        ("title", &schema.title),
        ("description", &schema.description),
    ] {
        if let Some(v) = value {
            out[key] = Value::from(v.as_str());
        }
    }
    out
}

/// A module's schema: its fields, with which are nullable and which only the server
/// writes. Link targets and card references are card codes.
pub fn module_json(schema: &ModuleSchema) -> Value {
    let mut properties = Map::new();
    for f in schema.fields {
        let mut field = match f.ty {
            ModuleType::Plain(ty) => type_json(ty),
            ModuleType::CardRef => json!({"type": "string"}),
            ModuleType::LinkItems => json!({
                "type": "array",
                "items": {"type": "object", "properties": {
                    "to": {"type": "string"},
                    "kind": {"type": "string", "enum": ["start", "finish"]},
                }},
            }),
        };
        if f.nullable {
            field["nullable"] = Value::Bool(true);
        }
        if f.server_managed {
            field["x-server-managed"] = Value::Bool(true);
        }
        if let Some(max) = f.max_length {
            field["maxLength"] = Value::from(max);
        }
        properties.insert(f.name.to_owned(), field);
    }
    json!({"type": "object", "properties": properties})
}

/// Type settings in the form they are written in.
pub fn config_json(types: &TypeConfig) -> Value {
    let types: Map<String, Value> = types
        .iter()
        .map(|(name, def)| {
            let preamble = def.preamble.map(|p| match p {
                cardplan_core::module::Preamble::Preamble => "preamble",
                cardplan_core::module::Preamble::OpPreamble => "op_preamble",
            });
            (
                name.to_owned(),
                json!({
                    "schemas": def.schemas,
                    "modules": def.modules,
                    "preamble": preamble,
                    "handled_by": def.handled_by.as_str(),
                    "finish_targets": def.finish_targets,
                }),
            )
        })
        .collect();
    json!({ "types": types })
}

/// Writes one data schema layer of the route's project: body `{definition, ifVersion}`,
/// where `ifVersion` is the layer's current version (0 when it does not exist yet). Only
/// compatible changes are accepted; adding or removing `x-indexed` rewrites the index
/// of the cards it applies to in the same write. The name `type` writes the layer's type
/// settings instead, under the type rules (see `types`). Owners only. Answers `{name,
/// plan, version}`, 201 when the layer is new.
pub async fn put<S: WriteStore>(
    app: &App<S>,
    registry: &Registry,
    request: &WriteRequest,
    plan: Option<String>,
    name: String,
) -> Result<Outcome, StoreError> {
    let logic = PutLogic {
        registry,
        plan,
        name,
    };
    app.write(request, &logic).await
}

/// What writing `definition` as the plan `plan`'s layer `name`, over its stored version,
/// decides: the changes and schema event of `PUT /api/v1/schemas/{project}/plans/{plan}/{name}`
/// for `request`'s caller, as part of a larger write.
pub(super) fn plan_layer(
    registry: &Registry,
    snapshot: &Snapshot,
    request: &WriteRequest,
    plan: &str,
    name: &str,
    definition: &Value,
) -> Result<Decision, Reject> {
    let current = snapshot
        .plans
        .iter()
        .find(|(_, slug)| slug == plan)
        .and_then(|(id, _)| {
            snapshot
                .schemas
                .iter()
                .find(|r| r.name == name && r.plan_id == Some(*id))
        })
        .map_or(0, |r| r.version);
    let mut put = request.clone();
    put.body = json!({"definition": definition, "ifVersion": current})
        .to_string()
        .into_bytes();
    let logic = PutLogic {
        registry,
        plan: Some(plan.to_owned()),
        name: name.to_owned(),
    };
    logic.decide(snapshot, &put)
}

struct PutLogic<'a> {
    registry: &'a Registry,
    plan: Option<String>,
    name: String,
}

fn reject(status: u16, code: &str, detail: Value) -> Reject {
    Reject {
        status,
        code: code.into(),
        detail,
    }
}

fn invalid(path: &str, reason: &str) -> Reject {
    reject(
        422,
        "field_invalid",
        json!({"path": path, "reason": reason}),
    )
}

fn bug(message: impl Into<String>) -> Reject {
    reject(500, "internal", json!({ "message": message.into() }))
}

/// The reason of an incompatibility as a word, with its argument when it has one.
fn reason_json(reason: &IncompatibleReason) -> Value {
    use IncompatibleReason as R;
    let (word, arg): (&str, Option<Value>) = match reason {
        R::Malformed => ("malformed", None),
        R::UnsupportedKeyword(k) => ("unsupported_keyword", Some(k.as_str().into())),
        R::BadName => ("bad_name", None),
        R::ReservedName => ("reserved_name", None),
        R::BadType => ("bad_type", None),
        R::KeywordNotForType(k) => ("keyword_not_for_type", Some(k.as_str().into())),
        R::BadEnumValue => ("bad_enum_value", None),
        R::KeywordNotForLayer(k) => ("keyword_not_for_layer", Some(k.as_str().into())),
        R::UnknownRole(r) => ("unknown_role", Some(r.as_str().into())),
        R::UnknownFormat(f) => ("unknown_format", Some(f.as_str().into())),
        R::FormatConflict => ("format_conflict", None),
        R::RoleTypeMismatch { role, .. } => ("role_type_mismatch", Some(role.as_str().into())),
        R::DuplicateRole(role) => ("duplicate_role", Some(role.as_str().into())),
        R::RoleConflict => ("role_conflict", None),
        R::RequiredUnknown => ("required_unknown", None),
        R::NoProjectSchema => ("no_project_schema", None),
        R::MissingType => ("missing_type", None),
        R::TypeChanged => ("type_changed", None),
        R::FieldRemoved => ("field_removed", None),
        R::RequiredAdded => ("required_added", None),
        R::EnumNarrowed => ("enum_narrowed", None),
        R::EmptyEnum => ("empty_enum", None),
        R::LimitChanged(k) => ("limit_changed", Some(k.as_str().into())),
        R::ChangeNotAllowed(k) => ("change_not_allowed", Some(k.as_str().into())),
        R::UnknownType(t) => ("unknown_type", Some(t.as_str().into())),
        R::TypeExists => ("type_exists", None),
        R::UnknownSchema(s) => ("unknown_schema", Some(s.as_str().into())),
        R::CardsDoNotConform(codes) => ("cards_do_not_conform", Some(codes.clone().into())),
        R::TypeInUse => ("type_in_use", None),
        R::SchemaRemoved(s) => ("schema_removed", Some(s.as_str().into())),
        R::LinksDoNotConform(codes) => ("links_do_not_conform", Some(codes.clone().into())),
        R::UnknownModule(m) => ("unknown_module", Some(m.as_str().into())),
        R::ModuleNotListed(m) => ("module_not_listed", Some(m.as_str().into())),
        R::RoleNotProvided(role) => ("role_not_provided", Some(role.as_str().into())),
        R::ModuleRemoved(m) => ("module_removed", Some(m.as_str().into())),
    };
    match arg {
        Some(arg) => json!({"reason": word, "detail": arg}),
        None => json!({ "reason": word }),
    }
}

/// A core refusal of a schema change as a rejection; plan ids in issues become slugs.
pub(super) fn refused(error: Error, plans: &[(i64, String)]) -> Reject {
    match error {
        Error::SchemaIncompatible(issues) => {
            let issues: Vec<Value> = issues
                .iter()
                .map(|i| {
                    let mut v = reason_json(&i.reason);
                    v["path"] = Value::from(i.path.as_str());
                    if let Some(plan) = &i.plan {
                        // Plans are named by id inside the server.
                        let slug = plan
                            .parse::<i64>()
                            .ok()
                            .and_then(|id| plans.iter().find(|(p, _)| *p == id))
                            .map_or(plan.as_str(), |(_, s)| s.as_str());
                        v["plan"] = Value::from(slug);
                    }
                    v
                })
                .collect();
            reject(422, "schema_incompatible", json!({ "issues": issues }))
        }
        other => reject(other.status(), other.code(), Value::Null),
    }
}

impl PutLogic<'_> {
    /// The answer to a write of a new version over `current`, with its event.
    fn applied(
        &self,
        snapshot: &Snapshot,
        plan_id: Option<i64>,
        current: i64,
        mut changes: Vec<Change>,
    ) -> Decision {
        let version = current + 1;
        changes.push(Change::Event(EventRow {
            kind: "schema".into(),
            project_id: snapshot.base.auth.project_id,
            plan_id,
            payload: Some(json!({
                "name": self.name, "version": version, "plan": self.plan,
            })),
            ..EventRow::default()
        }));
        let status = if current == 0 { 201 } else { 200 };
        answer(status, &self.name, self.plan.as_deref(), version, changes)
    }

    fn decide_inner(
        &self,
        snapshot: &Snapshot,
        request: &WriteRequest,
    ) -> Result<Result<Decision, Reject>, String> {
        let plans = &snapshot.plans;
        let refuse = |e| Ok(Err(refused(e, plans)));
        let plan_id = match &self.plan {
            None => None,
            Some(slug) => match plans.iter().find(|(_, s)| s == slug) {
                Some((id, _)) => Some(*id),
                None => return Ok(Err(reject(404, "not_found", Value::Null))),
            },
        };
        let body = match parse(&request.body) {
            Ok(body) => body,
            Err(r) => return Ok(Err(r)),
        };
        let plugins = self.registry.plugin_names();
        if self.name != TYPE
            && let Err(e) = check_schema_name(&self.name, &plugins)
        {
            return refuse(e);
        }
        let rows = &snapshot.schemas;
        let find = |plan: Option<i64>| {
            rows.iter()
                .find(|r| r.name == self.name && r.plan_id == plan)
        };
        let old = find(plan_id);
        let current = old.map_or(0, |r| r.version);
        let Some(if_version) = body.if_version else {
            return Ok(Err(reject(
                400,
                "if_version_missing",
                json!({"keys": [self.name]}),
            )));
        };
        if if_version != current {
            return Ok(Err(reject(
                409,
                "version_conflict",
                json!({
                    "mismatches": [{"key": self.name, "expected": if_version, "actual": current}],
                    "versions": Map::from_iter([(self.name.clone(), Value::from(current))]),
                }),
            )));
        }
        if old.is_some_and(|r| r.body == body.definition) {
            // Nothing changes: no version, no event, only the receipt.
            return Ok(Ok(answer(
                200,
                &self.name,
                self.plan.as_deref(),
                current,
                vec![],
            )));
        }
        if self.name == TYPE {
            let version = current + 1;
            return Ok(
                types::decide(self.registry, snapshot, plan_id, &body.definition, version)?
                    .map(|changes| self.applied(snapshot, plan_id, current, changes)),
            );
        }
        // Only the new definition is checked against the plugin names: stored layers
        // were checked when written, and against the plugins at start.
        let parse_incoming = |v: &Value, layer| SchemaDef::parse(v, layer, &plugins);
        let parse_stored = |v: &Value, layer| SchemaDef::parse(v, layer, &[]);
        let written = match plan_id {
            None => {
                let new = match parse_incoming(&body.definition, Layer::Project) {
                    Ok(def) => def,
                    Err(e) => return refuse(e),
                };
                let old = old
                    .map(|r| parse_stored(&r.body, Layer::Project))
                    .transpose()
                    .map_err(|e| format!("stored schema {}: {e}", self.name))?;
                let mut exts = Vec::new();
                for row in rows.iter().filter(|r| r.name == self.name) {
                    if let Some(plan) = row.plan_id {
                        let def = parse_stored(&row.body, Layer::Plan)
                            .map_err(|e| format!("stored schema {}: {e}", self.name))?;
                        exts.push((plan.to_string(), def));
                    }
                }
                let exts: Vec<(&str, &SchemaDef)> =
                    exts.iter().map(|(p, d)| (p.as_str(), d)).collect();
                if let Err(e) = check_project_change(&self.name, old.as_ref(), &new, &exts) {
                    return refuse(e);
                }
                new
            }
            Some(plan) => {
                let new = match parse_incoming(&body.definition, Layer::Plan) {
                    Ok(def) => def,
                    Err(e) => return refuse(with_plan(e, Some(plan))),
                };
                let project = match find(None) {
                    Some(row) => parse_stored(&row.body, Layer::Project)
                        .map_err(|e| format!("stored schema {}: {e}", self.name))?,
                    // Merging reports the missing project layer.
                    None => match merge(&self.name, None, Some(&new)) {
                        Err(e) => return refuse(with_plan(e, Some(plan))),
                        Ok(_) => return Err("a plan layer merged without a project".into()),
                    },
                };
                let checked = match old {
                    None => {
                        let types = types_of(&rows.iter().collect::<Vec<_>>(), Some(plan))?;
                        let mut cards = Vec::new();
                        for head in snapshot.cards.iter().filter(|c| c.plan_id == plan) {
                            let applies = types
                                .get(&head.type_name)
                                .is_some_and(|t| t.schemas.contains(&self.name));
                            if applies {
                                cards.push((head.code.as_str(), card_of(head)?));
                            }
                        }
                        let values: Vec<(&str, Option<&Value>)> = cards
                            .iter()
                            .map(|(code, card)| (*code, card.live(&self.name)))
                            .collect();
                        check_initial_extension(&self.name, &project, &new, &values)
                    }
                    Some(row) => {
                        let old = parse_stored(&row.body, Layer::Plan)
                            .map_err(|e| format!("stored schema {}: {e}", self.name))?;
                        check_plan_change(&self.name, &project, &old, &new)
                    }
                };
                if let Err(e) = checked {
                    return refuse(with_plan(e, Some(plan)));
                }
                new
            }
        };

        // The rows as they will be, for the checks that span types and cards.
        let version = current + 1;
        let mut after: Vec<SchemaRow> = rows
            .iter()
            .filter(|r| !(r.name == self.name && r.plan_id == plan_id))
            .cloned()
            .collect();
        after.push(SchemaRow {
            name: self.name.clone(),
            plan_id,
            body: body.definition.clone(),
            version,
        });
        let before: Vec<&SchemaRow> = rows.iter().collect();
        let after: Vec<&SchemaRow> = after.iter().collect();
        let scopes: Vec<Option<i64>> = match plan_id {
            Some(plan) => vec![Some(plan)],
            None => std::iter::once(None)
                .chain(plans.iter().map(|(id, _)| Some(*id)))
                .collect(),
        };
        let merged = data_schemas(&after, plan_id, std::slice::from_ref(&self.name))?;
        if let Err(e) = self.registry.check_plugin_roles(&written, &merged[0]) {
            return Ok(Err(refused(with_plan(e, plan_id), plans)));
        }
        for scope in &scopes {
            let types = types_of(&after, *scope)?;
            for (_, def) in types.iter() {
                if !def.schemas.contains(&self.name) {
                    continue;
                }
                let merged = data_schemas(&after, *scope, &defined(&after, &def.schemas))?;
                if let Err(e) = self.registry.check_role_providers(def, &merged) {
                    return Ok(Err(refused(with_plan(e, *scope), plans)));
                }
            }
        }

        // A new project layer applies at once to the cards whose types already list it.
        if plan_id.is_none() && current == 0 {
            let mut failing: Vec<(i64, Vec<String>)> = Vec::new();
            // Per plan: the types that list the schema, and the schema as merged there.
            let mut per_plan: HashMap<i64, (Vec<String>, DataSchema)> = HashMap::new();
            for head in &snapshot.cards {
                if let Entry::Vacant(slot) = per_plan.entry(head.plan_id) {
                    let types = types_of(&after, Some(head.plan_id))?;
                    let listing = types
                        .iter()
                        .filter(|(_, t)| t.schemas.contains(&self.name))
                        .map(|(name, _)| name.to_string())
                        .collect();
                    let mut merged =
                        data_schemas(&after, Some(head.plan_id), std::slice::from_ref(&self.name))?;
                    slot.insert((listing, merged.remove(0)));
                }
                let (listing, merged) = &per_plan[&head.plan_id];
                if !listing.contains(&head.type_name) {
                    continue;
                }
                let card = card_of(head)?;
                if merged.validate_value(card.live(&self.name), "").is_err() {
                    match failing.iter_mut().find(|(p, _)| *p == head.plan_id) {
                        Some((_, codes)) => codes.push(head.code.clone()),
                        None => failing.push((head.plan_id, vec![head.code.clone()])),
                    }
                }
            }
            if !failing.is_empty() {
                let issues = failing
                    .into_iter()
                    .map(|(plan, codes)| Incompatibility {
                        plan: Some(plan.to_string()),
                        path: String::new(),
                        reason: IncompatibleReason::CardsDoNotConform(codes),
                    })
                    .collect();
                return refuse(Error::schema_incompatible(issues));
            }
        }

        let mut changes = vec![Change::PutSchema {
            plan_id,
            name: self.name.clone(),
            body: body.definition.clone(),
            version,
        }];
        changes.extend(reindex(
            self.registry,
            &snapshot.cards,
            plan_id,
            Some(&self.name),
            &before,
            &after,
        )?);
        Ok(Ok(self.applied(snapshot, plan_id, current, changes)))
    }
}

/// A reindex of every card, of `plan` or of all plans, whose indexed paths differ
/// between the `before` and `after` schema rows; with `schema`, only cards of types that
/// apply it. The paths depend only on the plan and the type, so each pair is worked out
/// once.
pub(super) fn reindex(
    registry: &Registry,
    cards: &[CardHead],
    plan: Option<i64>,
    schema: Option<&str>,
    before: &[&SchemaRow],
    after: &[&SchemaRow],
) -> Result<Vec<Change>, String> {
    let indexed = |rows: &[&SchemaRow], plan: i64, ty: &str| {
        let types = types_of(rows, Some(plan))?;
        let Some(def) = types
            .get(ty)
            .filter(|d| schema.is_none_or(|s| d.schemas.iter().any(|n| n == s)))
        else {
            return Ok::<_, String>(vec![]);
        };
        let data = data_schemas(rows, Some(plan), &defined(rows, &def.schemas))?;
        let mut paths = indexed_paths(&data);
        paths.extend(plugins::index_paths(registry, def));
        paths.sort();
        Ok(paths)
    };
    // Per plan and type: the cards to reindex and their new paths, in first-seen order.
    let mut groups: Vec<(Vec<i64>, Vec<String>)> = Vec::new();
    let mut moved: HashMap<(i64, &str), Option<usize>> = HashMap::new();
    for head in cards {
        if plan.is_some_and(|p| p != head.plan_id) {
            continue;
        }
        let key = (head.plan_id, head.type_name.as_str());
        if let Entry::Vacant(slot) = moved.entry(key) {
            let old = indexed(before, key.0, key.1)?;
            let new = indexed(after, key.0, key.1)?;
            slot.insert((old != new).then(|| {
                groups.push((vec![], new));
                groups.len() - 1
            }));
        }
        if let Some(&Some(n)) = moved.get(&key) {
            groups[n].0.push(head.id);
        }
    }
    Ok(groups
        .into_iter()
        .map(|(ids, indexed)| Change::Reindex { ids, indexed })
        .collect())
}

/// The names among `names` that have a project layer in `rows`. Stored type settings
/// (seeded or imported) may list a schema before it is defined; writing that schema must
/// not fail on its own absence.
pub(super) fn defined(rows: &[&SchemaRow], names: &[String]) -> Vec<String> {
    names
        .iter()
        .filter(|n| is_defined(rows, n))
        .cloned()
        .collect()
}

fn is_defined(rows: &[&SchemaRow], name: &str) -> bool {
    rows.iter().any(|r| r.name == name && r.plan_id.is_none())
}

/// The refusal of a write to a card whose type `type_name` lists, in `names`, a data
/// schema with no project layer: 422 `schema_incompatible` with an `unknown_schema` issue
/// for each such name, at its index in the type's list (no `plan` key). `None` when every
/// listed schema is defined.
pub(super) fn undefined_refusal(
    rows: &[&SchemaRow],
    type_name: &str,
    names: &[String],
) -> Option<Reject> {
    undefined_refusal_of(rows, [(type_name, names)])
}

/// [`undefined_refusal`] over several types, their issues in the order given.
pub(super) fn undefined_refusal_of<'a>(
    rows: &[&SchemaRow],
    types: impl IntoIterator<Item = (&'a str, &'a [String])>,
) -> Option<Reject> {
    let issues: Vec<Value> = types
        .into_iter()
        .flat_map(|(type_name, names)| {
            names
                .iter()
                .enumerate()
                .filter(|(_, n)| !is_defined(rows, n))
                .map(move |(i, n)| {
                    json!({"reason": "unknown_schema", "detail": n,
                           "path": format!("/types/{}/schemas/{i}", segment(type_name))})
                })
        })
        .collect();
    (!issues.is_empty()).then(|| reject(422, "schema_incompatible", json!({ "issues": issues })))
}

/// Names `scope` as the plan of every issue that names none.
pub(super) fn with_plan(error: Error, scope: Option<i64>) -> Error {
    match (error, scope) {
        (Error::SchemaIncompatible(mut issues), Some(plan)) => {
            for issue in &mut issues {
                issue.plan.get_or_insert_with(|| plan.to_string());
            }
            Error::SchemaIncompatible(issues)
        }
        (error, _) => error,
    }
}

fn answer(
    status: u16,
    name: &str,
    plan: Option<&str>,
    version: i64,
    changes: Vec<Change>,
) -> Decision {
    Decision {
        changes,
        status,
        response: json!({"name": name, "plan": plan, "version": version}),
        claim_hash: None,
    }
}

struct PutBody {
    definition: Value,
    if_version: Option<i64>,
}

fn parse(body: &[u8]) -> Result<PutBody, Reject> {
    let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(body) else {
        return Err(invalid("", "expected a JSON object"));
    };
    if let Some(key) = obj
        .keys()
        .find(|k| !["definition", "ifVersion"].contains(&k.as_str()))
    {
        let path = format!("/{}", key.replace('~', "~0").replace('/', "~1"));
        return Err(invalid(&path, "unknown field"));
    }
    let definition = obj
        .get("definition")
        .cloned()
        .ok_or_else(|| invalid("/definition", "required"))?;
    let if_version = match obj.get("ifVersion") {
        None => None,
        Some(v) => Some(
            v.as_i64()
                .filter(|n| *n >= 0)
                .ok_or_else(|| invalid("/ifVersion", "expected a version"))?,
        ),
    };
    Ok(PutBody {
        definition,
        if_version,
    })
}

impl WriteLogic for PutLogic<'_> {
    fn plan_reads(&self, _: &Base, _: &WriteRequest) -> ReadPlan {
        ReadPlan {
            project_plans: true,
            project_cards: true,
            ..ReadPlan::default()
        }
    }

    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        if snapshot.base.auth.scope == Scope::Session {
            return Err(reject(403, "out_of_scope", Value::Null));
        }
        self.decide_inner(snapshot, request)
            .unwrap_or_else(|m| Err(bug(m)))
    }
}
