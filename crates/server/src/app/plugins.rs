//! Plugin registration at server start, checked against the data schemas already stored.

use super::schema::TYPE;
use crate::store::{ReadStore, StoreError};
use cardplan_core::module::{CardModule, Registry, RegistryError, StoredSchema};
use std::collections::BTreeSet;
use std::fmt;

/// Why the server cannot register its plugins.
#[derive(Debug)]
pub enum PluginError {
    /// Reading the stored data schemas failed.
    Store(StoreError),
    /// The plugins conflict with each other, with the built-ins, or with stored names.
    Conflicts(Vec<RegistryError>),
}

impl fmt::Display for PluginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(e) => write!(f, "reading data schemas: {e}"),
            Self::Conflicts(conflicts) => {
                write!(f, "plugins cannot be registered:")?;
                for conflict in conflicts {
                    write!(f, "\n  - {}", describe(conflict))?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for PluginError {}

fn describe(conflict: &RegistryError) -> String {
    match conflict {
        RegistryError::BadName(n) => format!("plugin name {n} is not [a-z][a-z0-9_]*"),
        RegistryError::ReservedName(n) => {
            format!("plugin {n} is named like a built-in or reserved key")
        }
        RegistryError::DuplicateName(n) => format!("two plugins are named {n}"),
        RegistryError::DuplicateBehaviour(b) => format!("two modules provide the behaviour {b}"),
        RegistryError::SchemaNameClash(n) => {
            format!("plugin {n} is named like the data schema {n}")
        }
        RegistryError::FieldNameClash { plugin, schema } => {
            format!("plugin {plugin} is named like a field of the data schema {schema}")
        }
        RegistryError::SchemaNotOwn(n) => format!("plugin {n} owns a schema not named {n}"),
        RegistryError::IndexPathOutsideNamespace { module, path } => {
            format!("plugin {module} declares the index path {path} outside {module}.")
        }
        RegistryError::UnknownBehaviour {
            type_name,
            behaviour,
        } => format!("type {type_name} turns on {behaviour}, which no module provides"),
    }
}

/// The plugins compiled into this server. None exist yet; each will come from a cargo
/// feature.
pub fn enabled() -> Vec<Box<dyn CardModule>> {
    vec![]
}

/// Builds the registry of `plugins`, refusing a plugin named like any data schema stored
/// in any project, or like a field any layer of one defines.
pub async fn registry<S: ReadStore>(
    store: &S,
    plugins: Vec<Box<dyn CardModule>>,
) -> Result<Registry, PluginError> {
    let mut names: Vec<(String, BTreeSet<String>)> = Vec::new();
    for project in store.projects().await.map_err(PluginError::Store)? {
        let Some(schemas) = store
            .schemas(&project.slug)
            .await
            .map_err(PluginError::Store)?
        else {
            continue;
        };
        for row in schemas.rows.into_iter().filter(|r| r.name != TYPE) {
            let fields = row
                .body
                .get("properties")
                .and_then(|p| p.as_object())
                .map(|p| p.keys().cloned().collect())
                .unwrap_or_default();
            names.push((row.name, fields));
        }
    }
    let stored: Vec<StoredSchema<'_>> = names
        .iter()
        .map(|(name, fields)| StoredSchema {
            name,
            fields: fields.iter().map(String::as_str).collect(),
        })
        .collect();
    Registry::new(plugins, &stored).map_err(PluginError::Conflicts)
}
