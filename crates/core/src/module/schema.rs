use serde_json::Value;

use super::LinkKind;
use crate::card::{Card, VERSION_KEY, stored_version};
use crate::error::{Error, FieldError, FieldReason, VersionMismatch};
use crate::schema::{CODE_KEY, FieldType, ScalarType, token};

/// A schema defined in code by a module.
#[derive(Debug, PartialEq, Eq)]
pub struct ModuleSchema {
    pub name: &'static str,
    /// Whether the value carries its own `_v`.
    pub versioned: bool,
    pub fields: &'static [ModuleField],
}

/// One field of a [`ModuleSchema`]. A nullable field that is absent means `null`.
#[derive(Debug, PartialEq, Eq)]
pub struct ModuleField {
    pub name: &'static str,
    pub ty: ModuleType,
    pub nullable: bool,
    /// Written by the server only; a request that carries it is refused.
    pub server_managed: bool,
    /// The most characters a string may have.
    pub max_length: Option<u64>,
}

/// What a module field holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleType {
    /// A scalar or an array of scalars, as in data schemas.
    Plain(FieldType),
    /// An array of `{to, kind}` link objects.
    LinkItems,
    /// The id of another card of the project, in a plugin's schema only. The API shows
    /// and takes its code.
    CardRef,
}

const fn field(
    name: &'static str,
    ty: ScalarType,
    nullable: bool,
    server_managed: bool,
) -> ModuleField {
    ModuleField {
        name,
        ty: ModuleType::Plain(FieldType::Scalar(ty)),
        nullable,
        server_managed,
        max_length: None,
    }
}

use ScalarType::{Integer, Number, String as Str};

pub(super) static CODE: ModuleSchema = ModuleSchema {
    name: CODE_KEY,
    versioned: true,
    fields: &[field("value", Str, false, true)],
};

pub(super) static PLAN: ModuleSchema = ModuleSchema {
    name: "plan",
    versioned: true,
    fields: &[
        field("project_id", Integer, false, true),
        field("plan_id", Integer, false, true),
        field("lane", Str, true, false),
        field("phase", Str, true, false),
        field("order", Number, true, false),
    ],
};

pub(super) static TYPE: ModuleSchema = ModuleSchema {
    name: "type",
    versioned: true,
    fields: &[field("name", Str, false, false)],
};

pub(super) static WORKFLOW: ModuleSchema = ModuleSchema {
    name: "workflow",
    versioned: true,
    fields: &[
        field("state", Str, false, false),
        ModuleField {
            max_length: Some(super::NOTE_MAX_LENGTH),
            ..field("note", Str, true, false)
        },
        field("pr", Integer, true, false),
        field("claim_hash", Str, true, true),
        field("claimed_at", Str, true, true),
    ],
};

pub(super) static LIFECYCLE: ModuleSchema = ModuleSchema {
    name: "lifecycle",
    versioned: true,
    fields: &[
        field("archived_at", Str, true, true),
        field("merged_into", Integer, true, false),
    ],
};

pub(super) static LINKS: ModuleSchema = ModuleSchema {
    name: "links",
    versioned: true,
    fields: &[ModuleField {
        name: "items",
        ty: ModuleType::LinkItems,
        nullable: false,
        server_managed: false,
        max_length: None,
    }],
};

pub(super) static AUDIT: ModuleSchema = ModuleSchema {
    name: "audit",
    versioned: false,
    fields: &[
        field("created_at", Str, false, true),
        field("created_by", Str, false, true),
        field("updated_at", Str, false, true),
        field("updated_by", Str, false, true),
    ],
};

/// The schema of a built-in module, by name.
pub fn builtin_schema(name: &str) -> Option<&'static ModuleSchema> {
    [&CODE, &PLAN, &TYPE, &WORKFLOW, &LIFECYCLE, &LINKS, &AUDIT]
        .into_iter()
        .find(|s| s.name == name)
}

/// Writes a request's value for a module schema into `card`, field by
/// field: fields the request leaves out keep their value, `null` clears a
/// nullable field and an array replaces the whole array. The version goes up
/// only when the value changes. On error nothing changes.
pub fn write_builtin(card: &mut Card, schema: &ModuleSchema, request: &Value) -> Result<(), Error> {
    schema.write(card, request, false)
}

impl ModuleSchema {
    /// Writes a request's value for a plugin's schema into `card`: field by field as
    /// [`write_builtin`], and `null` clears the data and keeps its version. A card may
    /// have no data: `null`, `{}` and only `null`s, for nullable fields, then change
    /// nothing.
    pub(crate) fn write_plugin(&self, card: &mut Card, value: &Value) -> Result<(), Error> {
        let live = card.live(self.name).is_some();
        if value.is_null() {
            return match live {
                true => card.write_data_schema(self.name, value),
                false => Ok(()),
            };
        }
        let no_value = value
            .as_object()
            .is_some_and(|o| o.values().all(Value::is_null));
        match self.write(card, value, false) {
            // The fields sent are fine; only the ones left out are missed.
            Err(Error::FieldInvalid(e))
                if !live && no_value && e.iter().all(|e| e.reason == FieldReason::Required) =>
            {
                Ok(())
            }
            written => written,
        }
    }

    pub(crate) fn write(&self, card: &mut Card, value: &Value, server: bool) -> Result<(), Error> {
        let path = format!("/fields/{}", self.name);
        let Some(request) = value.as_object() else {
            return Err(invalid(vec![FieldError {
                path,
                reason: FieldReason::NotAnObject,
            }]));
        };
        let stored = card.fields.get(self.name);
        // A stored value or version the server could not have written can
        // never advance; it matches no `ifVersion`.
        let stuck = |expected| {
            Error::VersionConflict(vec![VersionMismatch {
                key: self.name.to_owned(),
                expected,
                actual: u64::MAX,
            }])
        };
        let current = stored.and_then(Value::as_object);
        let version = match stored.map(|v| (v.is_object(), stored_version(v))) {
            None => 0,
            Some((true, Ok(v))) => v.unwrap_or(0),
            _ => return Err(stuck(0)),
        };
        let mut next = current.cloned().unwrap_or_default();
        let mut errors = Vec::new();
        for (key, v) in request {
            let at = format!("{path}/{}", token(key));
            let found = match self.fields.iter().find(|f| f.name == key) {
                _ if key == VERSION_KEY => vec![(at, FieldReason::VersionNotWritable)],
                None => vec![(at, FieldReason::Unknown)],
                Some(f) if f.server_managed && !server => vec![(at, FieldReason::ServerManaged)],
                Some(f) => f.check(v, &at),
            };
            if !found.is_empty() {
                errors.extend(
                    found
                        .into_iter()
                        .map(|(path, reason)| FieldError { path, reason }),
                );
                continue;
            }
            if v.is_null() {
                next.remove(key);
            } else {
                next.insert(key.clone(), v.clone());
            }
        }
        if !errors.is_empty() {
            errors.sort_by(|a, b| path_order(&a.path, &b.path));
            return Err(invalid(errors));
        }
        let missing: Vec<FieldError> = self
            .fields
            .iter()
            .filter(|f| !f.nullable && !f.server_managed && !next.contains_key(f.name))
            .map(|f| FieldError {
                path: format!("{path}/{}", token(f.name)),
                reason: FieldReason::Required,
            })
            .collect();
        if !missing.is_empty() {
            return Err(invalid(missing));
        }
        if current == Some(&next) || (current.is_none() && next.is_empty()) {
            return Ok(());
        }
        if self.versioned {
            let v = version.checked_add(1).ok_or_else(|| stuck(version))?;
            next.insert(VERSION_KEY.to_owned(), Value::from(v));
        }
        card.fields
            .insert(self.name.to_owned(), Value::Object(next));
        Ok(())
    }
}

impl ModuleField {
    /// Why `value`, found at `at`, does not fit this field, each reason with
    /// its path; empty when it fits.
    fn check(&self, value: &Value, at: &str) -> Vec<(String, FieldReason)> {
        let ty = match self.ty {
            ModuleType::Plain(ty) => ty,
            ModuleType::CardRef => FieldType::Scalar(Integer),
            ModuleType::LinkItems => return check_link_items(value, at),
        };
        self.check_plain(ty, value)
            .map(|reason| vec![(at.to_owned(), reason)])
            .unwrap_or_default()
    }

    fn check_plain(&self, ty: FieldType, value: &Value) -> Option<FieldReason> {
        let wrong = || FieldReason::WrongType { expected: ty };
        if value.is_null() {
            return (!self.nullable).then(wrong);
        }
        let fits = match ty {
            FieldType::Scalar(s) => scalar_fits(s, value),
            FieldType::Array(s) => value
                .as_array()
                .is_some_and(|a| a.iter().all(|v| scalar_fits(s, v))),
        };
        if !fits {
            return Some(wrong());
        }
        match (self.max_length, value.as_str()) {
            (Some(max), Some(s)) if s.chars().count() as u64 > max => {
                Some(FieldReason::TooLong { max })
            }
            _ => None,
        }
    }
}

/// Checks `links.items`: an array of `{to, kind}` objects, `to` an integer
/// and `kind` one of the link kinds.
fn check_link_items(value: &Value, at: &str) -> Vec<(String, FieldReason)> {
    let Some(items) = value.as_array() else {
        return vec![(at.to_owned(), FieldReason::NotAnArray)];
    };
    let mut out = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let here = format!("{at}/{i}");
        let Some(item) = item.as_object() else {
            out.push((here, FieldReason::NotAnObject));
            continue;
        };
        for key in item.keys().filter(|k| *k != "to" && *k != "kind") {
            out.push((format!("{here}/{}", token(key)), FieldReason::Unknown));
        }
        let wrong = |s| FieldReason::WrongType {
            expected: FieldType::Scalar(s),
        };
        match item.get("to") {
            None | Some(Value::Null) => out.push((format!("{here}/to"), FieldReason::Required)),
            Some(v) if !v.is_i64() => out.push((format!("{here}/to"), wrong(Integer))),
            Some(_) => {}
        }
        match item.get("kind") {
            None | Some(Value::Null) => {
                out.push((format!("{here}/kind"), FieldReason::Required));
            }
            Some(Value::String(s)) if LinkKind::parse(s).is_none() => {
                out.push((format!("{here}/kind"), FieldReason::NotInEnum));
            }
            Some(Value::String(_)) => {}
            Some(_) => out.push((format!("{here}/kind"), wrong(Str))),
        }
    }
    out
}

/// Orders JSON pointers segment by segment, array indices as numbers.
fn path_order(a: &str, b: &str) -> std::cmp::Ordering {
    let key = |s: &str| -> (Option<u64>, String) { (s.parse().ok(), s.to_owned()) };
    a.split('/').map(key).cmp(b.split('/').map(key))
}

fn scalar_fits(ty: ScalarType, value: &Value) -> bool {
    match ty {
        ScalarType::String => value.is_string(),
        ScalarType::Integer => value.is_i64(),
        ScalarType::Number => value.is_number(),
        ScalarType::Boolean => value.is_boolean(),
    }
}

fn invalid(errors: Vec<FieldError>) -> Error {
    Error::FieldInvalid(errors)
}

/// Whether `names` hold the same values in both, absent and `null` alike.
pub(super) fn same_fields(before: Option<&Value>, after: Option<&Value>, names: &[&str]) -> bool {
    let get =
        |v: Option<&Value>, n: &str| v.and_then(|v| v.get(n)).filter(|v| !v.is_null()).cloned();
    names.iter().all(|n| get(before, n) == get(after, n))
}
