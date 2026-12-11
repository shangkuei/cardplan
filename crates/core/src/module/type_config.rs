use std::collections::BTreeMap;

use serde_json::Value;

use super::valid_name;
use crate::error::{Error, Incompatibility, IncompatibleReason};
use crate::schema::{check_field_name, token};

/// The type settings of a project or plan: which types exist and what each
/// one applies. Not a JSON Schema; a plan layer can only add types.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TypeConfig {
    types: BTreeMap<String, TypeDef>,
}

/// The settings of one type.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TypeDef {
    /// The data schemas cards of this type use.
    pub schemas: Vec<String>,
    /// The shared preamble, if any.
    pub preamble: Option<Preamble>,
    /// The behaviours turned on, by name.
    pub behaviours: Vec<String>,
    /// The types a finish link may point at; `None` allows any type.
    pub finish_targets: Option<Vec<String>>,
}

/// Which shared preamble a type's prompts start with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preamble {
    Preamble,
    OpPreamble,
}

impl TypeConfig {
    /// Parses and checks type settings. For a plan layer, `outer_types` are
    /// the project's types: the plan may point finish links at them but not
    /// redefine them.
    pub fn parse(json: &Value, outer_types: &[&str]) -> Result<TypeConfig, Error> {
        let mut issues = Vec::new();
        let mut types = BTreeMap::new();
        let mut defined: Vec<&str> = outer_types.to_vec();
        match json.as_object() {
            None => issues.push(issue("", IncompatibleReason::Malformed)),
            Some(root) => {
                for key in root.keys().filter(|k| *k != "types") {
                    issues.push(issue(
                        &format!("/{}", token(key)),
                        IncompatibleReason::UnsupportedKeyword(key.clone()),
                    ));
                }
                match root.get("types").and_then(Value::as_object) {
                    None => issues.push(issue("/types", IncompatibleReason::Malformed)),
                    Some(map) => {
                        defined.extend(map.keys().map(String::as_str));
                        for (name, def) in map {
                            let at = format!("/types/{}", token(name));
                            if !valid_name(name) {
                                issues.push(issue(&at, IncompatibleReason::BadName));
                            } else if outer_types.contains(&name.as_str()) {
                                issues.push(issue(&at, IncompatibleReason::TypeExists));
                            } else if let Some(def) = parse_type(def, &at, &mut issues) {
                                types.insert(name.clone(), def);
                            }
                        }
                    }
                }
            }
        }
        for (name, def) in &types {
            for (i, target) in def.finish_targets.iter().flatten().enumerate() {
                if !defined.contains(&target.as_str()) {
                    issues.push(issue(
                        &format!("/types/{}/finish_targets/{i}", token(name)),
                        IncompatibleReason::UnknownType(target.clone()),
                    ));
                }
            }
        }
        if issues.is_empty() {
            Ok(TypeConfig { types })
        } else {
            Err(incompatible(None, issues))
        }
    }

    /// The effective settings of a plan: these project types plus the
    /// plan layer's own. Refuses, naming the plan, a type both layers define
    /// and a plan type's finish target that the merged types lack. It does
    /// not check `schemas`; run [`TypeConfig::check_schemas`] on each layer.
    pub fn with_plan(&self, plan: &str, layer: &TypeConfig) -> Result<TypeConfig, Error> {
        let mut types = self.types.clone();
        let mut issues = Vec::new();
        for (name, def) in &layer.types {
            if types.contains_key(name) {
                issues.push(issue(
                    &format!("/types/{}", token(name)),
                    IncompatibleReason::TypeExists,
                ));
            } else {
                types.insert(name.clone(), def.clone());
            }
        }
        let added = layer
            .types
            .iter()
            .filter(|(name, _)| !self.types.contains_key(*name));
        for (name, def) in added {
            for (i, target) in def.finish_targets.iter().flatten().enumerate() {
                if !types.contains_key(target) {
                    issues.push(issue(
                        &format!("/types/{}/finish_targets/{i}", token(name)),
                        IncompatibleReason::UnknownType(target.clone()),
                    ));
                }
            }
        }
        if issues.is_empty() {
            Ok(TypeConfig { types })
        } else {
            Err(incompatible(Some(plan), issues))
        }
    }

    /// Checks every `schemas` entry of this layer: the name rule, reserved
    /// and plugin names, and that `defined` holds the data schema. For a plan
    /// layer, pass its plan, and as `defined` the project's data schemas.
    /// Run it on one layer, not on settings from [`TypeConfig::with_plan`],
    /// or project issues would name the plan.
    pub fn check_schemas(
        &self,
        plan: Option<&str>,
        defined: &[&str],
        plugins: &[&str],
    ) -> Result<(), Error> {
        let mut issues = Vec::new();
        for (name, def) in &self.types {
            for (i, schema) in def.schemas.iter().enumerate() {
                let at = format!("/types/{}/schemas/{i}", token(name));
                match check_field_name(schema, plugins) {
                    Err(found) => issues.push(issue(&at, found.reason)),
                    Ok(()) if !defined.contains(&schema.as_str()) => issues.push(issue(
                        &at,
                        IncompatibleReason::UnknownSchema(schema.clone()),
                    )),
                    Ok(()) => {}
                }
            }
        }
        if issues.is_empty() {
            Ok(())
        } else {
            Err(incompatible(plan, issues))
        }
    }

    /// The type names, sorted; for example the project's, as a plan layer's
    /// `outer_types`.
    pub fn type_names(&self) -> Vec<&str> {
        self.types.keys().map(String::as_str).collect()
    }

    /// The settings of `name`.
    pub fn get(&self, name: &str) -> Option<&TypeDef> {
        self.types.get(name)
    }

    /// Every type with its settings, by name.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &TypeDef)> {
        self.types.iter().map(|(k, v)| (k.as_str(), v))
    }
}

fn parse_type(json: &Value, at: &str, issues: &mut Vec<Incompatibility>) -> Option<TypeDef> {
    let Some(obj) = json.as_object() else {
        issues.push(issue(at, IncompatibleReason::Malformed));
        return None;
    };
    let before = issues.len();
    let mut def = TypeDef::default();
    for (key, value) in obj {
        let here = format!("{at}/{}", token(key));
        match key.as_str() {
            "schemas" => def.schemas = names(value, &here, issues),
            "behaviours" => def.behaviours = names(value, &here, issues),
            "finish_targets" if value.is_null() => def.finish_targets = None,
            "finish_targets" => def.finish_targets = Some(names(value, &here, issues)),
            "preamble" => {
                def.preamble = match value {
                    Value::Null => None,
                    Value::String(s) if s == "preamble" => Some(Preamble::Preamble),
                    Value::String(s) if s == "op_preamble" => Some(Preamble::OpPreamble),
                    _ => {
                        issues.push(issue(&here, IncompatibleReason::Malformed));
                        None
                    }
                }
            }
            _ => issues.push(issue(
                &here,
                IncompatibleReason::UnsupportedKeyword(key.clone()),
            )),
        }
    }
    (issues.len() == before).then_some(def)
}

/// A list of distinct strings.
fn names(value: &Value, at: &str, issues: &mut Vec<Incompatibility>) -> Vec<String> {
    let Some(items) = value.as_array() else {
        issues.push(issue(at, IncompatibleReason::Malformed));
        return vec![];
    };
    let mut out: Vec<String> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        match item.as_str() {
            Some(s) if !out.iter().any(|o| o == s) => out.push(s.to_owned()),
            _ => issues.push(issue(&format!("{at}/{i}"), IncompatibleReason::Malformed)),
        }
    }
    out
}

/// The issues sorted by path, array indexes as numbers, each naming `plan`.
fn incompatible(plan: Option<&str>, mut issues: Vec<Incompatibility>) -> Error {
    for issue in &mut issues {
        issue.plan = plan.map(str::to_owned);
    }
    issues.sort_by_cached_key(|issue| {
        issue
            .path
            .split('/')
            .map(|seg| match seg.parse::<u64>() {
                Ok(n) => (0, n, String::new()),
                Err(_) => (1, 0, seg.to_owned()),
            })
            .collect::<Vec<_>>()
    });
    Error::SchemaIncompatible(issues)
}

fn issue(path: &str, reason: IncompatibleReason) -> Incompatibility {
    Incompatibility {
        plan: None,
        path: path.to_owned(),
        reason,
    }
}
