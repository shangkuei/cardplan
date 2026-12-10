use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::def::{check_keywords, issue_at, scalar_matches, token};
use super::{FieldDef, FieldType, Role, SchemaDef};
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
        if let Some(role) = def.role
            && !roles.insert(role)
        {
            issues.push(issue_at(
                format!("{path}/x-role"),
                IncompatibleReason::DuplicateRole(role),
            ));
        }
        let Some(ty) = def.ty else { continue };
        fields.insert(
            field_name.clone(),
            Field {
                ty,
                enum_values: def.enum_values,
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
    // Check the plan's own values before intersecting hides them.
    if let (Some(FieldType::Scalar(ty)), Some(values)) = (p.ty, &q.enum_values) {
        let before = issues.len();
        for (i, v) in values.iter().enumerate() {
            if !scalar_matches(ty, v) {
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
    let enum_values = match (&p.enum_values, &q.enum_values) {
        (Some(a), Some(b)) => {
            // An empty intersection is reported by `check_keywords`.
            let both: Vec<Value> = a.iter().filter(|v| contains(b, v)).cloned().collect();
            Some(both)
        }
        (a, b) => a.clone().or_else(|| b.clone()),
    };
    let role = match (p.role, q.role) {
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
        enum_values,
        max_length: min_limit(p.max_length, q.max_length),
        max_items: min_limit(p.max_items, q.max_items),
        // Only the project layer sets display text.
        title: p.title.clone(),
        description: p.description.clone(),
        indexed: p.indexed || q.indexed,
        role,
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

fn incompatible(issues: Vec<Incompatibility>) -> Error {
    Error::SchemaIncompatible(issues)
}

/// Checks that each role appears at most once across the schemas one type applies.
pub fn check_type_roles(schemas: &[&DataSchema]) -> Result<(), Error> {
    let mut seen = BTreeSet::new();
    let mut issues = Vec::new();
    for schema in schemas {
        for (field_name, field) in &schema.fields {
            if let Some(role) = field.role
                && !seen.insert(role)
            {
                issues.push(issue_at(
                    format!(
                        "/{}/properties/{}/x-role",
                        token(&schema.name),
                        token(field_name)
                    ),
                    IncompatibleReason::DuplicateRole(role),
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

/// Checks that `new` is a compatible change of `old` within one layer. Only
/// new optional fields, new enum values and `x-indexed` or `x-role` changes
/// are allowed.
/// Use it for the project layer; a plan's extension is checked on the merged
/// result with [`check_plan_change`].
pub fn check_compatible_change(old: &SchemaDef, new: &SchemaDef) -> Result<(), Error> {
    let issues = compat_issues(old, new);
    if issues.is_empty() {
        Ok(())
    } else {
        Err(incompatible(issues))
    }
}

fn compat_issues(old: &SchemaDef, new: &SchemaDef) -> Vec<Incompatibility> {
    let mut issues = Vec::new();
    for (key, a, b) in [
        ("title", &old.title, &new.title),
        ("description", &old.description, &new.description),
    ] {
        if a != b {
            issues.push(issue_at(
                format!("/{key}"),
                IncompatibleReason::ChangeNotAllowed(key.into()),
            ));
        }
    }
    for (field_name, before) in &old.properties {
        let path = format!("/properties/{}", token(field_name));
        let Some(after) = new.properties.get(field_name) else {
            issues.push(issue_at(path, IncompatibleReason::FieldRemoved));
            continue;
        };
        if before.ty != after.ty {
            issues.push(issue_at(
                format!("{path}/type"),
                IncompatibleReason::TypeChanged,
            ));
            continue;
        }
        match (&before.enum_values, &after.enum_values) {
            (None, Some(_)) => issues.push(issue_at(
                format!("{path}/enum"),
                IncompatibleReason::EnumNarrowed,
            )),
            (Some(a), Some(b)) if !a.iter().all(|v| contains(b, v)) => issues.push(issue_at(
                format!("{path}/enum"),
                IncompatibleReason::EnumNarrowed,
            )),
            (Some(_), None) => issues.push(issue_at(
                format!("{path}/enum"),
                IncompatibleReason::ChangeNotAllowed("enum".into()),
            )),
            _ => {}
        }
        for (key, a, b) in [
            ("maxItems", before.max_items, after.max_items),
            ("maxLength", before.max_length, after.max_length),
        ] {
            if a != b {
                issues.push(issue_at(
                    format!("{path}/{key}"),
                    IncompatibleReason::LimitChanged(key.into()),
                ));
            }
        }
        for (key, a, b) in [
            ("title", &before.title, &after.title),
            ("description", &before.description, &after.description),
        ] {
            if a != b {
                issues.push(issue_at(
                    format!("{path}/{key}"),
                    IncompatibleReason::ChangeNotAllowed(key.into()),
                ));
            }
        }
    }
    for removed in old.required.difference(&new.required) {
        issues.push(issue_at(
            format!("/required/{}", token(removed)),
            IncompatibleReason::ChangeNotAllowed("required".into()),
        ));
    }
    for added in new.required.difference(&old.required) {
        issues.push(issue_at(
            format!("/required/{}", token(added)),
            IncompatibleReason::RequiredAdded,
        ));
    }
    issues
}

/// Checks a later change of a plan's extension by comparing the merged
/// schemas before and after, so a plan cannot narrow a project field it did
/// not override before. Returns the new merged schema. `old` is expected to
/// merge cleanly, which [`check_project_change`] keeps true.
pub fn check_plan_change(
    name: &str,
    project: &SchemaDef,
    old: &SchemaDef,
    new: &SchemaDef,
) -> Result<DataSchema, Error> {
    let before = merge(name, Some(project), Some(old))?;
    let after = merge(name, Some(project), Some(new))?;
    let issues = compat_issues(&before.to_def(), &after.to_def());
    if issues.is_empty() {
        Ok(after)
    } else {
        Err(incompatible(issues))
    }
}

impl DataSchema {
    fn to_def(&self) -> SchemaDef {
        let properties = self
            .fields
            .iter()
            .map(|(name, f)| {
                let def = FieldDef {
                    ty: Some(f.ty),
                    enum_values: f.enum_values.clone(),
                    max_length: f.max_length,
                    max_items: f.max_items,
                    title: f.title.clone(),
                    description: f.description.clone(),
                    indexed: f.indexed,
                    role: f.role,
                };
                (name.clone(), def)
            })
            .collect();
        SchemaDef {
            title: self.title.clone(),
            description: self.description.clone(),
            properties,
            required: self.required.clone(),
        }
    }
}

/// Checks a project layer change against its old version (`None` for a new
/// schema) and against every plan's extension of it. Whether each role is
/// still used once per type is the caller's check, with [`check_type_roles`].
pub fn check_project_change(
    name: &str,
    old: Option<&SchemaDef>,
    new: &SchemaDef,
    plans: &[(&str, &SchemaDef)],
) -> Result<(), Error> {
    let mut issues = old.map(|old| compat_issues(old, new)).unwrap_or_default();
    let project_issues = issues.clone();
    for (plan, ext) in plans {
        let found = match (old, merge(name, Some(new), Some(ext))) {
            // A plan extends an existing project schema, so a new project
            // schema with extensions already in place is refused.
            (None, _) => vec![issue_at(String::new(), IncompatibleReason::NoProjectSchema)],
            (_, Err(Error::SchemaIncompatible(found))) => found,
            (_, Err(_)) => Vec::new(),
            // The plan's merged schema must change compatibly too, so the
            // project cannot tighten a field the plan defines itself.
            (Some(old), Ok(after)) => match merge(name, Some(old), Some(ext)) {
                Ok(before) => {
                    let mut before = before.to_def();
                    let mut after = after.to_def();
                    // Only the project sets display text, so it cannot clash
                    // with a plan; the project-layer check covers it.
                    for def in [&mut before, &mut after] {
                        strip_display_text(def);
                    }
                    compat_issues(&before, &after)
                }
                // Fail closed if the stored extension no longer merges.
                Err(Error::SchemaIncompatible(found)) => found,
                Err(_) => Vec::new(),
            },
        };
        issues.extend(
            found
                .into_iter()
                .filter(|i| {
                    !project_issues
                        .iter()
                        .any(|p| p.path == i.path && p.reason == i.reason)
                })
                .map(|i| Incompatibility {
                    plan: Some((*plan).to_owned()),
                    ..i
                }),
        );
    }
    if issues.is_empty() {
        Ok(())
    } else {
        Err(incompatible(issues))
    }
}

fn strip_display_text(def: &mut SchemaDef) {
    def.title = None;
    def.description = None;
    for field in def.properties.values_mut() {
        field.title = None;
        field.description = None;
    }
}

/// Checks a plan's first extension of a project schema. It may narrow `enum`
/// or add `required`, but every card the schema applies to (`(code, value)`,
/// `None` when the card has no live value) must satisfy the merged schema.
pub fn check_initial_extension(
    name: &str,
    project: &SchemaDef,
    plan: &SchemaDef,
    cards: &[(&str, Option<&Value>)],
) -> Result<DataSchema, Error> {
    let merged = merge(name, Some(project), Some(plan))?;
    let failing: Vec<String> = cards
        .iter()
        .filter(|(_, value)| merged.validate_value(*value, "").is_err())
        .map(|(code, _)| (*code).to_owned())
        .collect();
    if failing.is_empty() {
        Ok(merged)
    } else {
        Err(incompatible(vec![issue_at(
            String::new(),
            IncompatibleReason::CardsDoNotConform(failing),
        )]))
    }
}
