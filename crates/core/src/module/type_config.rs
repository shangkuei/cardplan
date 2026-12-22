use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

use super::{Registry, valid_name};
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
    /// The plugins cards of this type use.
    pub modules: Vec<String>,
    /// The shared preamble, if any.
    pub preamble: Option<Preamble>,
    /// The behaviours turned on, each name once.
    pub behaviours: Vec<Behaviour>,
    /// The types a finish link may point at; `None` allows any type.
    pub finish_targets: Option<Vec<String>>,
}

impl TypeDef {
    /// The keys of `fields` cards of this type may hold besides the built-in ones: its
    /// data schemas, then its plugins.
    pub fn field_keys(&self) -> Vec<&str> {
        let keys = self.schemas.iter().chain(&self.modules);
        keys.map(String::as_str).collect()
    }

    /// Whether the type lists the plugin `name`.
    pub fn uses(&self, name: &str) -> bool {
        self.modules.iter().any(|m| m == name)
    }

    /// Whether the type turns on the behaviour `name`.
    pub fn turns_on(&self, name: &str) -> bool {
        self.behaviours.iter().any(|b| b.name == name)
    }

    /// The names of the behaviours turned on.
    pub fn behaviour_names(&self) -> Vec<&str> {
        self.behaviours.iter().map(|b| b.name.as_str()).collect()
    }

    /// Whether both types turn on the same behaviours with the same settings, in any
    /// order.
    pub fn same_behaviours(&self, other: &TypeDef) -> bool {
        self.behaviours.len() == other.behaviours.len()
            && self.behaviours.iter().all(|b| other.behaviours.contains(b))
    }
}

/// A behaviour a type turns on. Written as its name alone when it has no settings, or as
/// `{"name": …, "settings": {…}}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Behaviour {
    pub name: String,
    /// The settings its module gives a meaning; empty when none are written.
    pub settings: Map<String, Value>,
}

impl Behaviour {
    /// The form it is written in: the name alone when there are no settings.
    pub fn to_json(&self) -> Value {
        if self.settings.is_empty() {
            Value::from(self.name.as_str())
        } else {
            json!({"name": self.name, "settings": self.settings})
        }
    }
}

/// A setting of a behaviour that its module refuses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsIssue {
    /// The key of the refused setting.
    pub key: String,
    /// What is wrong with it.
    pub detail: String,
}

/// What existing cards hold that a change of type settings must keep valid.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TypeUse {
    /// The types that have cards, archived ones included.
    pub in_use: Vec<String>,
    /// The existing finish links out of cards of these types.
    pub finish_links: Vec<FinishLink>,
}

/// One existing finish link, by the types at both ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinishLink {
    /// The code of the source card.
    pub from: String,
    /// The type of the source card.
    pub from_type: String,
    /// The type of the target card.
    pub to_type: String,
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

    /// Checks a change of one layer of type settings from these to `new`. A type
    /// that has cards stays, keeps its behaviours and their settings, and keeps every plugin
    /// it lists and every schema it applies; a schema it adds must fit the values its cards
    /// already hold
    /// (`nonconforming(type, schema)` names the cards that don't, and the refusal
    /// lists them). A changed `finish_targets` must still hold every existing
    /// finish link out of the type that the old targets held. A type with cards
    /// that these settings lack counts as defined empty. Issues name `plan`.
    pub fn check_change(
        &self,
        new: &TypeConfig,
        plan: Option<&str>,
        used: &TypeUse,
        nonconforming: &dyn Fn(&str, &str) -> Vec<String>,
    ) -> Result<(), Error> {
        let mut issues = Vec::new();
        let empty = TypeDef::default();
        let names: BTreeSet<&String> = self
            .types
            .keys()
            .chain(new.types.keys().filter(|n| used.in_use.contains(n)))
            .collect();
        for name in names {
            let old = self.types.get(name).unwrap_or(&empty);
            let at = format!("/types/{}", token(name));
            let in_use = used.in_use.contains(name);
            let Some(def) = new.types.get(name) else {
                if in_use {
                    issues.push(issue(&at, IncompatibleReason::TypeInUse));
                }
                continue;
            };
            if in_use {
                if !old.same_behaviours(def) {
                    issues.push(issue(
                        &format!("{at}/behaviours"),
                        IncompatibleReason::BehavioursChanged,
                    ));
                }
                for schema in old.schemas.iter().filter(|s| !def.schemas.contains(s)) {
                    issues.push(issue(
                        &format!("{at}/schemas"),
                        IncompatibleReason::SchemaRemoved(schema.clone()),
                    ));
                }
                for module in old.modules.iter().filter(|m| !def.uses(m)) {
                    issues.push(issue(
                        &format!("{at}/modules"),
                        IncompatibleReason::ModuleRemoved(module.clone()),
                    ));
                }
                for (i, schema) in def.schemas.iter().enumerate() {
                    if old.schemas.contains(schema) {
                        continue;
                    }
                    let failing = nonconforming(name, schema);
                    if !failing.is_empty() {
                        issues.push(issue(
                            &format!("{at}/schemas/{i}"),
                            IncompatibleReason::CardsDoNotConform(failing),
                        ));
                    }
                }
            }
            if let Some(targets) = &def.finish_targets
                && def.finish_targets != old.finish_targets
            {
                let mut failing: Vec<String> = used
                    .finish_links
                    .iter()
                    // Only links the change turns away; ones that already missed the
                    // old targets are not this write's doing.
                    .filter(|l| l.from_type == *name && !targets.contains(&l.to_type))
                    .filter(|l| {
                        old.finish_targets
                            .as_ref()
                            .is_none_or(|o| o.contains(&l.to_type))
                    })
                    .map(|l| l.from.clone())
                    .collect();
                failing.sort();
                failing.dedup();
                if !failing.is_empty() {
                    issues.push(issue(
                        &format!("{at}/finish_targets"),
                        IncompatibleReason::LinksDoNotConform(failing),
                    ));
                }
            }
        }
        if issues.is_empty() {
            Ok(())
        } else {
            Err(incompatible(plan, issues))
        }
    }

    /// Checks that `registry` has every plugin this layer lists, and that each behaviour
    /// it turns on comes from a built-in module or a listed plugin that accepts its
    /// settings. Issues name `plan`.
    pub fn check_modules(&self, plan: Option<&str>, registry: &Registry) -> Result<(), Error> {
        let mut issues = Vec::new();
        for (name, def) in &self.types {
            for (i, module) in def.modules.iter().enumerate() {
                if registry.plugin(module).is_none() {
                    issues.push(issue(
                        &format!("/types/{}/modules/{i}", token(name)),
                        IncompatibleReason::UnknownModule(module.clone()),
                    ));
                }
            }
            for (i, behaviour) in def.behaviours.iter().enumerate() {
                let at = format!("/types/{}/behaviours/{i}", token(name));
                match registry.provider(&behaviour.name) {
                    None => issues.push(issue(
                        &at,
                        IncompatibleReason::UnknownBehaviour(behaviour.name.clone()),
                    )),
                    Some(module)
                        if registry.plugin(module.name()).is_some() && !def.uses(module.name()) =>
                    {
                        issues.push(issue(
                            &at,
                            IncompatibleReason::ModuleNotListed(module.name().to_owned()),
                        ));
                    }
                    Some(module) => {
                        if let Err(found) =
                            module.check_settings(&behaviour.name, &behaviour.settings)
                        {
                            issues.push(issue(
                                &format!("{at}/settings/{}", token(&found.key)),
                                IncompatibleReason::BadSetting(found.detail),
                            ));
                        }
                    }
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
            "modules" => def.modules = names(value, &here, issues),
            "behaviours" => def.behaviours = behaviours(value, &here, issues),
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

/// A list of behaviours, each a name or a name with settings, no name twice.
fn behaviours(value: &Value, at: &str, issues: &mut Vec<Incompatibility>) -> Vec<Behaviour> {
    let Some(items) = value.as_array() else {
        issues.push(issue(at, IncompatibleReason::Malformed));
        return vec![];
    };
    let mut out: Vec<Behaviour> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let at = format!("{at}/{i}");
        match behaviour(item, &at, issues) {
            Some(b) if out.iter().any(|o| o.name == b.name) => {
                issues.push(issue(&at, IncompatibleReason::Malformed));
            }
            Some(b) => out.push(b),
            None => {}
        }
    }
    out
}

fn behaviour(value: &Value, at: &str, issues: &mut Vec<Incompatibility>) -> Option<Behaviour> {
    let obj = match value {
        Value::String(name) => {
            return Some(Behaviour {
                name: name.clone(),
                settings: Map::new(),
            });
        }
        Value::Object(obj) => obj,
        _ => {
            issues.push(issue(at, IncompatibleReason::Malformed));
            return None;
        }
    };
    let before = issues.len();
    for key in obj.keys().filter(|k| *k != "name" && *k != "settings") {
        issues.push(issue(
            &format!("{at}/{}", token(key)),
            IncompatibleReason::UnsupportedKeyword(key.clone()),
        ));
    }
    let name = obj.get("name").and_then(Value::as_str);
    if name.is_none() {
        issues.push(issue(&format!("{at}/name"), IncompatibleReason::Malformed));
    }
    let settings = match obj.get("settings") {
        None => Map::new(),
        Some(Value::Object(settings)) => settings.clone(),
        Some(_) => {
            issues.push(issue(
                &format!("{at}/settings"),
                IncompatibleReason::Malformed,
            ));
            return None;
        }
    };
    (issues.len() == before).then_some(Behaviour {
        name: name?.to_owned(),
        settings,
    })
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
