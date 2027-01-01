use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use super::{FieldType, Format, RESERVED_NAMES, Role, ScalarType};
use crate::error::{Error, Incompatibility, IncompatibleReason};

/// Which layer a definition belongs to. A plan layer only extends the
/// project schema of the same name, so its fields may leave out `type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layer {
    Project,
    Plan,
}

/// One layer's definition of a data schema, as written by `schema put`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SchemaDef {
    pub title: Option<String>,
    pub description: Option<String>,
    pub properties: BTreeMap<String, FieldDef>,
    pub required: BTreeSet<String>,
}

/// What limits a value beyond its type: a field's own keywords, or those in the
/// `items` of an array, which each element must meet.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Options {
    pub enum_values: Option<Vec<Value>>,
    pub format: Option<Format>,
}

/// One field as a layer writes it; unset keywords are `None`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FieldDef {
    pub ty: Option<FieldType>,
    pub enum_values: Option<Vec<Value>>,
    pub format: Option<Format>,
    /// The `enum` and `format` inside an array's `items`.
    pub items: Options,
    pub max_length: Option<u64>,
    pub max_items: Option<u64>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub indexed: bool,
    pub role: Option<Role>,
}

impl SchemaDef {
    /// Parses one layer's definition, refusing anything outside the subset.
    /// `plugins` names the enabled plugins, whose names fields may not use.
    pub fn parse(json: &Value, layer: Layer, plugins: &[&str]) -> Result<SchemaDef, Error> {
        let mut issues = Vec::new();
        let def = parse_schema(json, layer, plugins, &mut issues);
        if issues.is_empty() {
            Ok(def)
        } else {
            Err(Error::schema_incompatible(issues))
        }
    }
}

/// Checks a data schema name: `[a-z][a-z0-9_]*`, not reserved and not a plugin's.
pub fn check_schema_name(name: &str, plugins: &[&str]) -> Result<(), Error> {
    check_field_name(name, plugins).map_err(|issue| Error::schema_incompatible(vec![issue]))
}

/// Checks a field name; the same rule as schema names. The returned issue
/// has an empty path for the caller to fill in.
pub fn check_field_name(name: &str, plugins: &[&str]) -> Result<(), Incompatibility> {
    let mut chars = name.chars();
    let well_formed = chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if !well_formed {
        Err(issue_at(String::new(), IncompatibleReason::BadName))
    } else if RESERVED_NAMES.contains(&name) || plugins.contains(&name) {
        Err(issue_at(String::new(), IncompatibleReason::ReservedName))
    } else {
        Ok(())
    }
}

pub(crate) fn issue_at(path: String, reason: IncompatibleReason) -> Incompatibility {
    Incompatibility {
        plan: None,
        path,
        reason,
    }
}

/// Escapes one JSON Pointer token.
pub(crate) fn token(s: &str) -> String {
    s.replace('~', "~0").replace('/', "~1")
}

fn parse_schema(
    json: &Value,
    layer: Layer,
    plugins: &[&str],
    issues: &mut Vec<Incompatibility>,
) -> SchemaDef {
    let mut def = SchemaDef::default();
    let Some(obj) = json.as_object() else {
        issues.push(issue_at(String::new(), IncompatibleReason::Malformed));
        return def;
    };
    for (key, value) in obj {
        let path = format!("/{}", token(key));
        match key.as_str() {
            "properties" => {}
            "required" => {}
            "title" | "description" if layer == Layer::Plan => issues.push(issue_at(
                path,
                IncompatibleReason::KeywordNotForLayer(key.clone()),
            )),
            "title" | "description" if !value.is_string() => {
                issues.push(issue_at(path, IncompatibleReason::Malformed))
            }
            "title" => def.title = value.as_str().map(str::to_owned),
            "description" => def.description = value.as_str().map(str::to_owned),
            "type" if value == "object" => {}
            "additionalProperties" if value == false => {}
            _ => issues.push(issue_at(
                path,
                IncompatibleReason::UnsupportedKeyword(key.clone()),
            )),
        }
    }
    match obj.get("properties") {
        None => {}
        Some(Value::Object(props)) => {
            let mut roles: BTreeSet<Role> = BTreeSet::new();
            for (name, field) in props {
                let path = format!("/properties/{}", token(name));
                if let Err(issue) = check_field_name(name, plugins) {
                    issues.push(Incompatibility { path, ..issue });
                    continue;
                }
                let field = parse_field(field, &path, layer, issues);
                if let Some(role) = field.role.clone()
                    && !roles.insert(role.clone())
                {
                    issues.push(issue_at(
                        format!("{path}/x-role"),
                        IncompatibleReason::DuplicateRole(role),
                    ));
                }
                def.properties.insert(name.clone(), field);
            }
        }
        Some(_) => issues.push(issue_at(
            "/properties".into(),
            IncompatibleReason::Malformed,
        )),
    }
    match obj.get("required") {
        None => {}
        Some(Value::Array(names)) => {
            for (i, name) in names.iter().enumerate() {
                let path = format!("/required/{i}");
                match name.as_str() {
                    Some(n) if layer == Layer::Plan || def.properties.contains_key(n) => {
                        def.required.insert(n.to_owned());
                    }
                    Some(_) => issues.push(issue_at(path, IncompatibleReason::RequiredUnknown)),
                    None => issues.push(issue_at(path, IncompatibleReason::Malformed)),
                }
            }
        }
        Some(_) => issues.push(issue_at("/required".into(), IncompatibleReason::Malformed)),
    }
    def
}

fn parse_field(
    json: &Value,
    path: &str,
    layer: Layer,
    issues: &mut Vec<Incompatibility>,
) -> FieldDef {
    let mut field = FieldDef::default();
    let Some(obj) = json.as_object() else {
        issues.push(issue_at(path.into(), IncompatibleReason::Malformed));
        return field;
    };
    let at = |key: &str| format!("{path}/{}", token(key));
    let mut bad_type = false;
    if let Some(ty) = obj.get("type") {
        field.ty = parse_type(ty, obj.get("items"), path, &mut field.items, issues);
        bad_type = field.ty.is_none();
    } else if layer == Layer::Project {
        issues.push(issue_at(path.into(), IncompatibleReason::MissingType));
    }
    for (key, value) in obj {
        match key.as_str() {
            "type" => {}
            "items" if obj.get("type").is_some_and(|t| t == "array") => {}
            // A plan layer may leave the types out and write only what it changes.
            "items" if layer == Layer::Plan && !obj.contains_key("type") => match value.as_object()
            {
                Some(items) => field.items = parse_items(items, &at(key), issues),
                None => issues.push(issue_at(at(key), IncompatibleReason::Malformed)),
            },
            "enum" => field.enum_values = parse_enum(value, at(key), issues),
            "format" => field.format = parse_format(value, at(key), issues),
            "maxLength" | "maxItems" => match value.as_u64() {
                Some(n) if key == "maxLength" => field.max_length = Some(n),
                Some(n) => field.max_items = Some(n),
                None => issues.push(issue_at(at(key), IncompatibleReason::Malformed)),
            },
            "title" | "description" if layer == Layer::Plan => issues.push(issue_at(
                at(key),
                IncompatibleReason::KeywordNotForLayer(key.clone()),
            )),
            "title" | "description" => match value.as_str() {
                Some(s) if key == "title" => field.title = Some(s.to_owned()),
                Some(s) => field.description = Some(s.to_owned()),
                None => issues.push(issue_at(at(key), IncompatibleReason::Malformed)),
            },
            "x-indexed" => match value.as_bool() {
                Some(b) => field.indexed = b,
                None => issues.push(issue_at(at(key), IncompatibleReason::Malformed)),
            },
            "x-role" => match value.as_str().map(|s| (s, Role::parse(s))) {
                Some((_, Some(role))) => field.role = Some(role),
                Some((s, None)) => issues.push(issue_at(
                    at(key),
                    IncompatibleReason::UnknownRole(s.to_owned()),
                )),
                None => issues.push(issue_at(at(key), IncompatibleReason::Malformed)),
            },
            _ => issues.push(issue_at(
                at(key),
                IncompatibleReason::UnsupportedKeyword(key.clone()),
            )),
        }
    }
    if bad_type {
        return field;
    }
    check_keywords(&field, path, issues);
    field
}

fn parse_enum(
    value: &Value,
    path: String,
    issues: &mut Vec<Incompatibility>,
) -> Option<Vec<Value>> {
    let values = value.as_array().cloned();
    if values.is_none() {
        issues.push(issue_at(path, IncompatibleReason::Malformed));
    }
    values
}

fn parse_format(value: &Value, path: String, issues: &mut Vec<Incompatibility>) -> Option<Format> {
    let format = value.as_str().and_then(Format::parse);
    if format.is_none() {
        let reason = value.as_str().map_or(IncompatibleReason::Malformed, |s| {
            IncompatibleReason::UnknownFormat(s.to_owned())
        });
        issues.push(issue_at(path, reason));
    }
    format
}

/// The keywords in `items` besides the element type, which the caller reads.
fn parse_items(
    items: &Map<String, Value>,
    path: &str,
    issues: &mut Vec<Incompatibility>,
) -> Options {
    let mut options = Options::default();
    for (key, value) in items {
        let at = format!("{path}/{}", token(key));
        match key.as_str() {
            "enum" => options.enum_values = parse_enum(value, at, issues),
            "format" => options.format = parse_format(value, at, issues),
            _ => issues.push(issue_at(
                at,
                IncompatibleReason::UnsupportedKeyword(key.clone()),
            )),
        }
    }
    options
}

/// Whether `v` may be an option of a field of type `ty` with this `format`.
pub(crate) fn option_fits(ty: ScalarType, format: Option<Format>, v: &Value) -> bool {
    scalar_matches(ty, v)
        && match (format, v.as_str()) {
            (Some(f), Some(s)) => f.is_stored(s),
            _ => true,
        }
}

/// Checks an `enum` and a `format` against the scalar type they limit.
fn check_options(
    ty: ScalarType,
    enum_values: Option<&Vec<Value>>,
    format: Option<Format>,
    path: &str,
    issues: &mut Vec<Incompatibility>,
) {
    if format.is_some() && ty != ScalarType::String {
        issues.push(issue_at(
            format!("{path}/format"),
            IncompatibleReason::KeywordNotForType("format".into()),
        ));
    }
    let Some(values) = enum_values else { return };
    if values.is_empty() {
        issues.push(issue_at(
            format!("{path}/enum"),
            IncompatibleReason::EmptyEnum,
        ));
    }
    for (i, v) in values.iter().enumerate() {
        if !option_fits(ty, format, v) {
            issues.push(issue_at(
                format!("{path}/enum/{i}"),
                IncompatibleReason::BadEnumValue,
            ));
        }
    }
}

/// Checks the keywords a field sets against its type, when the field has one.
/// Plan layer fields without a type are checked after merging.
pub(crate) fn check_keywords(field: &FieldDef, path: &str, issues: &mut Vec<Incompatibility>) {
    let Some(ty) = field.ty else { return };
    let at = |key: &str| format!("{path}/{key}");
    let scalar = match ty {
        FieldType::Scalar(s) => Some(s),
        FieldType::Array(_) => None,
    };
    let not_for = |key: &str| issue_at(at(key), IncompatibleReason::KeywordNotForType(key.into()));
    // A format sets the length of what is stored, so a limit could only make the field
    // impossible to fill.
    if field.max_length.is_some() && (scalar != Some(ScalarType::String) || field.format.is_some())
    {
        issues.push(not_for("maxLength"));
    }
    if field.max_items.is_some() && scalar.is_some() {
        issues.push(not_for("maxItems"));
    }
    match ty {
        FieldType::Scalar(s) => {
            check_options(s, field.enum_values.as_ref(), field.format, path, issues);
            if field.items != Options::default() {
                issues.push(not_for("items"));
            }
        }
        FieldType::Array(s) => {
            if field.enum_values.is_some() {
                issues.push(not_for("enum"));
            }
            if field.format.is_some() {
                issues.push(not_for("format"));
            }
            let items = &field.items;
            check_options(
                s,
                items.enum_values.as_ref(),
                items.format,
                &at("items"),
                issues,
            );
        }
    }
    if let Some(role) = field.role.clone()
        && let Some(expected) = role.field_type()
        && expected != ty
    {
        issues.push(issue_at(
            at("x-role"),
            IncompatibleReason::RoleTypeMismatch { role, expected },
        ));
    }
}

fn parse_type(
    ty: &Value,
    items: Option<&Value>,
    path: &str,
    options: &mut Options,
    issues: &mut Vec<Incompatibility>,
) -> Option<FieldType> {
    let type_path = format!("{path}/type");
    match ty.as_str() {
        Some("array") => {
            let items_path = format!("{path}/items");
            let Some(items) = items.and_then(Value::as_object) else {
                issues.push(issue_at(items_path, IncompatibleReason::BadType));
                return None;
            };
            let mut keywords = items.clone();
            keywords.remove("type");
            *options = parse_items(&keywords, &items_path, issues);
            match items
                .get("type")
                .and_then(Value::as_str)
                .and_then(ScalarType::parse)
            {
                Some(s) => Some(FieldType::Array(s)),
                None => {
                    issues.push(issue_at(
                        format!("{items_path}/type"),
                        IncompatibleReason::BadType,
                    ));
                    None
                }
            }
        }
        Some(s) => match ScalarType::parse(s) {
            Some(s) => Some(FieldType::Scalar(s)),
            None => {
                issues.push(issue_at(type_path, IncompatibleReason::BadType));
                None
            }
        },
        None => {
            issues.push(issue_at(type_path, IncompatibleReason::BadType));
            None
        }
    }
}

/// Whether a JSON value is a valid instance of a scalar type.
pub(crate) fn scalar_matches(ty: ScalarType, value: &Value) -> bool {
    match ty {
        ScalarType::String => value.is_string(),
        ScalarType::Boolean => value.is_boolean(),
        ScalarType::Number => value.is_number(),
        ScalarType::Integer => {
            // Whole floats count when they fit in 64 bits (`1.0` is an integer).
            value.is_i64()
                || value.is_u64()
                || value
                    .as_f64()
                    .is_some_and(|f| f.fract() == 0.0 && f >= -(2f64.powi(63)) && f < 2f64.powi(64))
        }
    }
}
