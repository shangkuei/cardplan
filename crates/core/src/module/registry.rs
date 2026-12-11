use std::collections::BTreeMap;

use super::{CardHead, CardModule, Operation, ReadSpec, TypeConfig, builtin, valid_name};
use crate::card::VERSION_KEY;
use crate::schema::RESERVED_NAMES;

/// The built-in modules in hook order. `links` keeps its slot here even
/// before the module exists.
pub const BUILTIN_ORDER: [&str; 7] = [
    "plan",
    "type",
    "workflow",
    "lifecycle",
    "links",
    "audit",
    "decision",
];

/// Why the registry cannot start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryError {
    /// A plugin name outside `[a-z][a-z0-9_]*`.
    BadName(String),
    /// A plugin named like a built-in module or a reserved key.
    ReservedName(String),
    /// Two plugins with one name.
    DuplicateName(String),
    /// Two modules provide one behaviour.
    DuplicateBehaviour(String),
    /// A plugin named like a data schema.
    SchemaNameClash(String),
    /// A plugin whose schema has a name other than its own.
    SchemaNotOwn(String),
    /// An index path not under the module's own `<name>.` namespace.
    IndexPathOutsideNamespace { module: String, path: String },
    /// A type turns on a behaviour no module provides.
    UnknownBehaviour {
        type_name: String,
        behaviour: String,
    },
}

/// The modules of a server: the built-ins in fixed order, then the plugins
/// by name. Hooks run in this order.
pub struct Registry {
    modules: Vec<Box<dyn CardModule>>,
    behaviours: BTreeMap<&'static str, &'static str>,
}

impl Registry {
    /// Builds the registry, refusing every conflict at once. `data_schemas`
    /// names the data schemas defined anywhere, which plugins may not share.
    pub fn new(
        mut plugins: Vec<Box<dyn CardModule>>,
        data_schemas: &[&str],
    ) -> Result<Registry, Vec<RegistryError>> {
        plugins.sort_by_key(|p| p.name());
        let mut errors = Vec::new();
        let mut modules = builtin::modules();
        let mut behaviours = BTreeMap::new();
        for module in &modules {
            for b in module.behaviours() {
                behaviours.insert(*b, module.name());
            }
        }
        for plugin in plugins {
            let name = plugin.name();
            if name == VERSION_KEY || !valid_name(name) {
                errors.push(RegistryError::BadName(name.into()));
                continue;
            }
            if BUILTIN_ORDER.contains(&name) || RESERVED_NAMES.contains(&name) {
                errors.push(RegistryError::ReservedName(name.into()));
                continue;
            }
            if modules.iter().any(|m| m.name() == name) {
                if !errors.contains(&RegistryError::DuplicateName(name.into())) {
                    errors.push(RegistryError::DuplicateName(name.into()));
                }
                continue;
            }
            if data_schemas.contains(&name) {
                errors.push(RegistryError::SchemaNameClash(name.into()));
            }
            if plugin.schema().is_some_and(|s| s.name != name) {
                errors.push(RegistryError::SchemaNotOwn(name.into()));
            }
            for b in plugin.behaviours() {
                if behaviours.insert(*b, name).is_some() {
                    errors.push(RegistryError::DuplicateBehaviour((*b).into()));
                }
            }
            let prefix = format!("{name}.");
            for path in plugin.index_paths() {
                if path.len() <= prefix.len() || !path.starts_with(&prefix) {
                    errors.push(RegistryError::IndexPathOutsideNamespace {
                        module: name.into(),
                        path: (*path).into(),
                    });
                }
            }
            modules.push(plugin);
        }
        if errors.is_empty() {
            Ok(Registry {
                modules,
                behaviours,
            })
        } else {
            Err(errors)
        }
    }

    /// A registry of exactly `modules`, unchecked, for tests that need a
    /// module in a built-in's place.
    #[cfg(test)]
    pub(super) fn from_modules(modules: Vec<Box<dyn CardModule>>) -> Registry {
        Registry {
            modules,
            behaviours: BTreeMap::new(),
        }
    }

    /// Every module in hook order.
    pub fn modules(&self) -> impl Iterator<Item = &dyn CardModule> {
        self.modules.iter().map(|m| m.as_ref())
    }

    /// The module that provides `behaviour`.
    pub fn provider(&self, behaviour: &str) -> Option<&'static str> {
        self.behaviours.get(behaviour).copied()
    }

    /// Refuses type settings that turn on behaviours no module provides.
    pub fn check_type_config(&self, config: &TypeConfig) -> Result<(), Vec<RegistryError>> {
        let mut errors = Vec::new();
        for (type_name, def) in config.iter() {
            for b in def.behaviours.iter().filter(|b| self.provider(b).is_none()) {
                errors.push(RegistryError::UnknownBehaviour {
                    type_name: type_name.into(),
                    behaviour: b.clone(),
                });
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    /// The behaviours in `on` that `module` provides.
    pub fn active<'a>(&self, module: &dyn CardModule, on: &'a [String]) -> Vec<&'a str> {
        on.iter()
            .map(String::as_str)
            .filter(|b| module.behaviours().contains(b))
            .collect()
    }

    /// What every module asks to read for this write, without repeats.
    pub fn reads(&self, op: Operation, card: &CardHead) -> Vec<ReadSpec> {
        let mut out = Vec::new();
        for spec in self.modules().flat_map(|m| m.reads(op, card)) {
            if !out.contains(&spec) {
                out.push(spec);
            }
        }
        out
    }
}
