use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::def::{check_keywords, issue_at, option_fits, token};
use super::{FieldDef, FieldType, Format, Options, Role, ScalarType, SchemaDef};
use crate::error::{Error, Incompatibility, IncompatibleReason};

/// A data schema after merging the project layer with a plan's extension.
#[derive(Debug, Clone, PartialEq)]
pub struct DataSchema {
    pub name: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub fields: BTreeMap<String, Field>,
    pub required: BTreeSet<String>,
}

/// A merged field; unlike [`super::FieldDef`] it always has a type.
#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub ty: FieldType,
    pub enum_values: Option<Vec<Value>>,
    pub format: Option<Format>,
    /// What each element of an array must meet.
    pub items: Options,
    pub max_length: Option<u64>,
    pub max_items: Option<u64>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub indexed: bool,
    pub role: Option<Role>,
}

/// Merges the layers of one data schema.
pub fn merge(
    name: &str,
    project: Option<&SchemaDef>,
    plan: Option<&SchemaDef>,
) -> Result<DataSchema, Error> {
    let Some(project) = project else {
        return Err(incompatible(vec![issue_at(
            String::new(),
            IncompatibleReason::NoProjectSchema,
        )]));
    };
    let empty = SchemaDef::default();
    let plan = plan.unwrap_or(&empty);
    let mut issues = Vec::new();
    let mut fields = BTreeMap::new();
    let names: BTreeSet<&String> = project
        .properties
        .keys()
        .chain(plan.properties.keys())
        .collect();
    let mut roles = BTreeSet::new();
    for field_name in names {
        let path = format!("/properties/{}", token(field_name));
        let before = issues.len();
        let p = project.properties.get(field_name);
        let q = plan.properties.get(field_name);
        let Some(def) = merge_field(p, q, &path, &mut issues) else {
            continue;
        };
        check_keywords(&def, &path, &mut issues);
        if issues.len() > before {
            continue;
        }
        if let Some(role) = def.role.clone()
            && !roles.insert(role.clone())
        {
            issues.push(issue_at(
                format!("{path}/x-role"),
                IncompatibleReason::DuplicateRole(role),
            ));
        }
        let Some(ty) = def.ty else {
            issues.push(issue_at(path, IncompatibleReason::MissingType));
            continue;
        };
        fields.insert(
            field_name.clone(),
            Field {
                ty,
                enum_values: def.enum_values,
                format: def.format,
                items: def.items,
                max_length: def.max_length,
                max_items: def.max_items,
                title: def.title,
                description: def.description,
                indexed: def.indexed,
                role: def.role,
            },
        );
    }
    let required: BTreeSet<String> = project.required.union(&plan.required).cloned().collect();
    let declared =
        |r: &String| project.properties.contains_key(r) || plan.properties.contains_key(r);
    if !required.iter().all(declared) {
        issues.push(issue_at(
            "/required".into(),
            IncompatibleReason::RequiredUnknown,
        ));
    }
    if !issues.is_empty() {
        return Err(incompatible(issues));
    }
    Ok(DataSchema {
        name: name.to_owned(),
        title: project.title.clone(),
        description: project.description.clone(),
        fields,
        required,
    })
}

fn merge_field(
    p: Option<&FieldDef>,
    q: Option<&FieldDef>,
    path: &str,
    issues: &mut Vec<Incompatibility>,
) -> Option<FieldDef> {
    let (p, q) = match (p, q) {
        (Some(p), None) => return Some(p.clone()),
        (None, Some(q)) => {
            if q.ty.is_none() {
                issues.push(issue_at(path.into(), IncompatibleReason::MissingType));
                return None;
            }
            return Some(q.clone());
        }
        (Some(p), Some(q)) => (p, q),
        (None, None) => return None,
    };
    if q.ty.is_some() && q.ty != p.ty {
        issues.push(issue_at(
            format!("{path}/type"),
            IncompatibleReason::TypeChanged,
        ));
        return None;
    }
    let (scalar, element) = match p.ty {
        Some(FieldType::Scalar(s)) => (Some(s), None),
        Some(FieldType::Array(s)) => (None, Some(s)),
        None => (None, None),
    };
    let own = merge_options(
        scalar,
        (&p.enum_values, p.format),
        (&q.enum_values, q.format),
        path,
        issues,
    );
    let items = merge_options(
        element,
        (&p.items.enum_values, p.items.format),
        (&q.items.enum_values, q.items.format),
        &format!("{path}/items"),
        issues,
    );
    let (Some(own), Some(items)) = (own, items) else {
        return None;
    };
    let role = match (p.role.clone(), q.role.clone()) {
        (Some(a), Some(b)) if a != b => {
            issues.push(issue_at(
                format!("{path}/x-role"),
                IncompatibleReason::RoleConflict,
            ));
            None
        }
        (a, b) => a.or(b),
    };
    Some(FieldDef {
        ty: p.ty,
        enum_values: own.enum_values,
        format: own.format,
        items,
        max_length: min_limit(p.max_length, q.max_length),
        max_items: min_limit(p.max_items, q.max_items),
        // Only the project layer sets display text.
        title: p.title.clone(),
        description: p.description.clone(),
        indexed: p.indexed || q.indexed,
        role,
    })
}

/// Merges the `enum` and `format` two layers give one value of type `ty`, or `None`
/// with an issue when they clash.
fn merge_options(
    ty: Option<ScalarType>,
    (p_enum, p_format): (&Option<Vec<Value>>, Option<Format>),
    (q_enum, q_format): (&Option<Vec<Value>>, Option<Format>),
    path: &str,
    issues: &mut Vec<Incompatibility>,
) -> Option<Options> {
    let format = match (p_format, q_format) {
        (Some(a), Some(b)) if a != b => {
            issues.push(issue_at(
                format!("{path}/format"),
                IncompatibleReason::FormatConflict,
            ));
            return None;
        }
        (a, b) => a.or(b),
    };
    // Check the plan's own values before intersecting hides them.
    if let (Some(ty), Some(values)) = (ty, q_enum) {
        let before = issues.len();
        for (i, v) in values.iter().enumerate() {
            if !option_fits(ty, format, v) {
                issues.push(issue_at(
                    format!("{path}/enum/{i}"),
                    IncompatibleReason::BadEnumValue,
                ));
            }
        }
        if issues.len() > before {
            return None;
        }
    }
    let enum_values = match (p_enum, q_enum) {
        (Some(a), Some(b)) => {
            // An empty intersection is reported by `check_keywords`.
            let both: Vec<Value> = a.iter().filter(|v| contains(b, v)).cloned().collect();
            Some(both)
        }
        (a, b) => a.clone().or_else(|| b.clone()),
    };
    Some(Options {
        enum_values,
        format,
    })
}

fn min_limit(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// Enum membership, with numbers compared by value so `1` matches `1.0`.
pub(crate) fn contains(values: &[Value], v: &Value) -> bool {
    values.iter().any(|x| match (x, v) {
        (Value::Number(a), Value::Number(b)) => match (exact_int(a), exact_int(b)) {
            (Some(a), Some(b)) => a == b,
            _ => a.as_f64() == b.as_f64(),
        },
        _ => x == v,
    })
}

/// The exact integer a JSON number stands for, including whole floats.
fn exact_int(n: &serde_json::Number) -> Option<i128> {
    if let Some(i) = n.as_i64() {
        return Some(i.into());
    }
    if let Some(u) = n.as_u64() {
        return Some(u.into());
    }
    let f = n.as_f64()?;
    (f.fract() == 0.0 && f.abs() < 2f64.powi(100)).then_some(f as i128)
}

pub(crate) fn incompatible(issues: Vec<Incompatibility>) -> Error {
    Error::SchemaIncompatible(issues)
}

/// Checks that each role appears at most once across the schemas one type applies.
pub fn check_type_roles(schemas: &[&DataSchema]) -> Result<(), Error> {
    let mut seen = BTreeSet::new();
    let mut issues = Vec::new();
    for schema in schemas {
        for (field_name, field) in &schema.fields {
            if let Some(role) = field.role.as_ref()
                && !seen.insert(role)
            {
                issues.push(issue_at(
                    format!(
                        "/{}/properties/{}/x-role",
                        token(&schema.name),
                        token(field_name)
                    ),
                    IncompatibleReason::DuplicateRole(role.clone()),
                ));
            }
        }
    }
    if issues.is_empty() {
        Ok(())
    } else {
        Err(incompatible(issues))
    }
}
