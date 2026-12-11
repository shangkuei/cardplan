use std::collections::BTreeMap;

use serde_json::Value;

use super::valid_name;
use crate::error::{Error, Incompatibility, IncompatibleReason};
use crate::schema::token;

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
    /// Parses and checks type settings. `outer_types` are the types a plan
    /// layer's `finish_targets` may name besides its own (the project's).
    pub fn parse(json: &Value, outer_types: &[&str]) -> Result<TypeConfig, Error> {
        let mut issues = Vec::new();
        let mut types = BTreeMap::new();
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
                        for (name, def) in map {
                            let at = format!("/types/{}", token(name));
                            if !valid_name(name) {
                                issues.push(issue(&at, IncompatibleReason::BadName));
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
                if !types.contains_key(target) && !outer_types.contains(&target.as_str()) {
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
            issues.sort_by(|a, b| a.path.cmp(&b.path));
            Err(Error::SchemaIncompatible(issues))
        }
    }

    /// The settings of `name`.
    pub fn get(&self, name: &str) -> Option<&TypeDef> {
        self.types.get(name)
    }

    /// Every type with its settings, by name.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &TypeDef)> {
        self.types.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Every type name, in order.
    pub fn type_names(&self) -> impl Iterator<Item = &str> {
        self.types.keys().map(String::as_str)
    }

    /// The effective settings of a plan: these types plus the plan layer's
    /// new ones. A plan layer cannot redefine a type.
    pub fn with_plan(&self, plan: &TypeConfig) -> Result<TypeConfig, Error> {
        let clashes: Vec<Incompatibility> = plan
            .types
            .keys()
            .filter(|name| self.types.contains_key(*name))
            .map(|name| {
                issue(
                    &format!("/types/{}", token(name)),
                    IncompatibleReason::TypeExists,
                )
            })
            .collect();
        if !clashes.is_empty() {
            return Err(Error::SchemaIncompatible(clashes));
        }
        let mut types = self.types.clone();
        types.extend(plan.types.clone());
        Ok(TypeConfig { types })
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

fn issue(path: &str, reason: IncompatibleReason) -> Incompatibility {
    Incompatibility {
        plan: None,
        path: path.to_owned(),
        reason,
    }
}
