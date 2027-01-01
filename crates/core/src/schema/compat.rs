use serde_json::Value;

use super::def::{issue_at, token};
use super::merge::contains;
use super::{DataSchema, FieldDef, Format, SchemaDef, merge};
use crate::error::{Error, Incompatibility, IncompatibleReason};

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
        Err(Error::schema_incompatible(issues))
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
        options_issues(
            (&before.enum_values, before.format),
            (&after.enum_values, after.format),
            &path,
            &mut issues,
        );
        options_issues(
            (&before.items.enum_values, before.items.format),
            (&after.items.enum_values, after.items.format),
            &format!("{path}/items"),
            &mut issues,
        );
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

/// An `enum` may only grow and a `format` may not change, on a field or its `items`.
fn options_issues(
    (old_enum, old_format): (&Option<Vec<Value>>, Option<Format>),
    (new_enum, new_format): (&Option<Vec<Value>>, Option<Format>),
    path: &str,
    issues: &mut Vec<Incompatibility>,
) {
    let reason = match (old_enum, new_enum) {
        (None, Some(_)) => Some(IncompatibleReason::EnumNarrowed),
        (Some(a), Some(b)) if !a.iter().all(|v| contains(b, v)) => {
            Some(IncompatibleReason::EnumNarrowed)
        }
        (Some(_), None) => Some(IncompatibleReason::ChangeNotAllowed("enum".into())),
        _ => None,
    };
    if let Some(reason) = reason {
        issues.push(issue_at(format!("{path}/enum"), reason));
    }
    if old_format != new_format {
        issues.push(issue_at(
            format!("{path}/format"),
            IncompatibleReason::ChangeNotAllowed("format".into()),
        ));
    }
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
        Err(Error::schema_incompatible(issues))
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
                    format: f.format,
                    items: f.items.clone(),
                    max_length: f.max_length,
                    max_items: f.max_items,
                    title: f.title.clone(),
                    description: f.description.clone(),
                    indexed: f.indexed,
                    role: f.role.clone(),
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
/// still used once per type is the caller's check, with
/// [`Registry::check_role_providers`](crate::module::Registry::check_role_providers).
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
            (_, Err(err)) => merge_issues(err),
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
                Err(err) => merge_issues(err),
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
        Err(Error::schema_incompatible(issues))
    }
}

/// The issues a failed merge reports; any other error still blocks.
fn merge_issues(err: Error) -> Vec<Incompatibility> {
    match err {
        Error::SchemaIncompatible(found) => found,
        _ => vec![issue_at(String::new(), IncompatibleReason::Malformed)],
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

/// Checks a plan's first extension of a project schema. It may narrow `enum`,
/// set a `format` or add `required`, but every card the schema applies to (`(code, value)`,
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
        Err(Error::schema_incompatible(vec![issue_at(
            String::new(),
            IncompatibleReason::CardsDoNotConform(failing),
        )]))
    }
}
