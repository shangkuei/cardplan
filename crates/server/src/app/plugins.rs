//! Plugin registration at server start, checked against the data schemas already stored.

use super::schema::TYPE;
use crate::store::{ReadStore, StoreError};
use cardplan_core::module::{
    CardModule, ModuleType, Registry, RegistryError, StoredSchema, TypeConfig, TypeDef,
};
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::fmt;

/// Why the server cannot register its plugins.
#[derive(Debug)]
pub enum PluginError {
    /// Listing the projects failed.
    Projects(StoreError),
    /// Reading the stored data schemas of a project failed.
    Store { project: String, error: StoreError },
    /// The plugins conflict with each other, with the built-ins, or with stored names.
    /// `stored` gives where each data schema layer the check read is stored.
    Conflicts(Vec<RegistryError>, Stored),
}

/// The data schema layers stored in every project, as the start check reads them.
#[derive(Debug, Default)]
pub struct Stored(Vec<StoredLayer>);

#[derive(Debug)]
struct StoredLayer {
    /// `project` or `project/plan`.
    at: String,
    name: String,
    fields: BTreeSet<String>,
}

impl Stored {
    /// Where the data schema `name` is stored, holding the field `field` when given.
    fn places(&self, name: &str, field: Option<&str>) -> String {
        let places: BTreeSet<&str> = self
            .0
            .iter()
            .filter(|l| l.name == name && field.is_none_or(|f| l.fields.contains(f)))
            .map(|l| l.at.as_str())
            .collect();
        Vec::from_iter(places).join(", ")
    }

    fn describe(&self, conflict: &RegistryError) -> String {
        match conflict {
            RegistryError::BadName(n) => format!("plugin name {n} is not [a-z][a-z0-9_]*"),
            RegistryError::ReservedName(n) => {
                format!("plugin {n} is named like a built-in or reserved key")
            }
            RegistryError::DuplicateName(n) => format!("two plugins are named {n}"),
            RegistryError::RuleOutsideNamespace { module, rule } => {
                format!("plugin {module} provides the workflow rule {rule}, not {module}.<name>")
            }
            RegistryError::SchemaNameClash(n) => format!(
                "plugin {n} is named like the data schema {n} (in {})",
                self.places(n, None)
            ),
            RegistryError::FieldNameClash { plugin, schema } => format!(
                "plugin {plugin} is named like a field of the data schema {schema} (in {})",
                self.places(schema, Some(plugin))
            ),
            RegistryError::SchemaNotOwn(n) => format!("plugin {n} owns a schema not named {n}"),
            RegistryError::IndexPathOutsideNamespace { module, path } => {
                format!("plugin {module} declares the index path {path} outside {module}.")
            }
            RegistryError::IndexPathNotAField { module, path } => {
                format!(
                    "plugin {module} declares the index path {path}, which is not a field of its schema"
                )
            }
            RegistryError::BadField { module, field } => {
                format!(
                    "plugin {module} has the field {field}, whose name is not [a-z][a-z0-9_]* or whose type is the link list"
                )
            }
            RegistryError::LinkRead(n) => {
                format!("plugin {n} reads the link graph, which only the links module may")
            }
            RegistryError::RefRead { module, path } => {
                format!(
                    "plugin {module} follows card references at {path}, which is not an indexed card reference field of its own"
                )
            }
            RegistryError::RequirementMissing { module, requires } => {
                format!("plugin {module} requires {requires}, which this server does not have")
            }
            RegistryError::RequirementCycle(names) => {
                format!("plugins require each other: {}", names.join(", "))
            }
            RegistryError::RoleOutsideNamespace { module, role } => {
                format!("plugin {module} defines the role {role}, not {module}.<name>")
            }
            RegistryError::UnknownRole { module, role } => format!(
                "plugin {module} uses the role {role}, which is not built in and no plugin defines"
            ),
            RegistryError::RoleNotAField {
                module,
                role,
                field,
            } => format!(
                "plugin {module} provides the role {role} with {field}, which is not a field of its schema of the role's type"
            ),
            RegistryError::RoleTwice { module, role } => format!(
                "plugin {module} defines or provides the role {role} twice, or gives its field two roles"
            ),
            RegistryError::Unversioned(n) => format!("plugin {n} has a schema with no version"),
        }
    }
}

impl fmt::Display for PluginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Projects(error) => write!(
                f,
                "listing projects to check plugin names: {error} (has migrate run?)"
            ),
            Self::Store { project, error } => {
                write!(f, "reading the data schemas of project {project}: {error}")
            }
            Self::Conflicts(conflicts, stored) => {
                write!(f, "plugins cannot be registered:")?;
                for conflict in conflicts {
                    write!(f, "\n  - {}", stored.describe(conflict))?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for PluginError {}

/// The plugins compiled into this server, each by its own cargo feature.
pub fn enabled() -> Vec<Box<dyn CardModule>> {
    vec![
        #[cfg(feature = "plugin-cycle")]
        Box::new(cardplan_plugin_cycle::Cycle),
        #[cfg(feature = "plugin-hierarchy")]
        Box::new(cardplan_plugin_hierarchy::Hierarchy),
    ]
}

/// Builds the registry of `plugins`, refusing a plugin named like any data schema stored
/// in any project, or like a field any layer of one defines. Schema writes refuse plugin
/// names from then on, so this holds while the server runs, as long as every server on
/// the database registers the same plugins.
pub async fn registry<S: ReadStore>(
    store: &S,
    plugins: Vec<Box<dyn CardModule>>,
) -> Result<Registry, PluginError> {
    let mut stored = Stored::default();
    if plugins.is_empty() {
        // Nothing to clash with: the start does not depend on reading stored schemas.
        return Registry::new(plugins, &[]).map_err(|c| PluginError::Conflicts(c, stored));
    }
    for project in store.projects().await.map_err(PluginError::Projects)? {
        let read = store.schemas(&project.slug).await;
        let read = read.map_err(|error| PluginError::Store {
            project: project.slug.clone(),
            error,
        })?;
        let Some(schemas) = read else {
            continue;
        };
        for row in schemas.rows.into_iter().filter(|r| r.name != TYPE) {
            let plan = row
                .plan_id
                .and_then(|id| schemas.plans.iter().find(|(p, _)| *p == id));
            let at = match plan {
                Some((_, slug)) => format!("{}/{slug}", project.slug),
                None => project.slug.clone(),
            };
            let fields = row
                .body
                .get("properties")
                .and_then(|p| p.as_object())
                .map(|p| p.keys().cloned().collect())
                .unwrap_or_default();
            stored.0.push(StoredLayer {
                at,
                name: row.name,
                fields,
            });
        }
    }
    let names: Vec<StoredSchema<'_>> = stored
        .0
        .iter()
        .map(|l| StoredSchema {
            name: &l.name,
            fields: l.fields.iter().map(String::as_str).collect(),
        })
        .collect();
    match Registry::new(plugins, &names) {
        Ok(registry) => Ok(registry),
        Err(conflicts) => Err(PluginError::Conflicts(conflicts, stored)),
    }
}

/// The plugins of `registry` that `def` lists.
fn listed<'a>(registry: &'a Registry, def: &TypeDef) -> Vec<&'a dyn CardModule> {
    def.modules
        .iter()
        .filter_map(|m| registry.plugin(m))
        .collect()
}

/// The index paths of the plugins `def` lists, in order.
pub(super) fn index_paths(registry: &Registry, def: &TypeDef) -> Vec<String> {
    let mut paths: Vec<String> = listed(registry, def)
        .into_iter()
        .flat_map(|m| m.index_paths())
        .map(|p| (*p).to_owned())
        .collect();
    paths.sort();
    paths
}

/// The type of the plugin field `path` indexes, when some type of `types` lists the
/// plugin.
pub(super) fn indexed_type(
    registry: &Registry,
    types: &TypeConfig,
    path: &str,
) -> Option<ModuleType> {
    let (name, field) = path.split_once('.')?;
    let plugin = registry.plugin(name)?;
    if !plugin.index_paths().contains(&path) || !types.iter().any(|(_, d)| d.uses(name)) {
        return None;
    }
    let field = plugin.schema()?.fields.iter().find(|f| f.name == field)?;
    Some(field.ty)
}

/// The plugins with a schema that some type of `types` lists, in hook order.
pub(super) fn used<'a>(registry: &'a Registry, types: &TypeConfig) -> Vec<&'a dyn CardModule> {
    registry
        .plugin_names()
        .into_iter()
        .filter(|n| types.iter().any(|(_, d)| d.uses(n)))
        .filter_map(|n| registry.plugin(n))
        .filter(|m| m.schema().is_some())
        .collect()
}

/// Turns a plugin's group as a card read shows it into what a plan file holds: without
/// the fields only the server writes, and with `null` for the ones with no value, so an
/// apply of the file clears them. Leaves any other group alone; a card with no data of
/// the plugin has no group to turn.
pub(super) fn to_file(registry: &Registry, name: &str, group: &mut Map<String, Value>) {
    let Some(schema) = registry.plugin(name).and_then(|m| m.schema()) else {
        return;
    };
    for field in schema.fields {
        if field.server_managed {
            group.remove(field.name);
        } else if field.nullable {
            group.entry(field.name).or_insert(Value::Null);
        }
    }
}
