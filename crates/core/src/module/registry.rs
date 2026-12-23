use std::collections::BTreeSet;

use super::{
    CardModule, ModuleType, Operation, ReadSpec, RulePlace, SettingsIssue, builtin, valid_name,
};
use crate::card::VERSION_KEY;
use crate::schema::{RESERVED_NAMES, token};
use crate::workflow::Workflow;

/// The built-in modules in hook order.
pub const BUILTIN_ORDER: [&str; 8] = [
    "code",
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
    /// A plugin's workflow rule not named `<plugin>.<name>`.
    RuleOutsideNamespace { module: String, rule: String },
    /// A plugin named like a stored data schema.
    SchemaNameClash(String),
    /// A plugin named like a field of a stored data schema's layer.
    FieldNameClash { plugin: String, schema: String },
    /// A plugin whose schema has a name other than its own.
    SchemaNotOwn(String),
    /// An index path not under the module's own `<name>.` namespace.
    IndexPathOutsideNamespace { module: String, path: String },
    /// A plugin's index path that names no field of its schema.
    IndexPathNotAField { module: String, path: String },
    /// A plugin's field whose name is outside `[a-z][a-z0-9_]*`, which an index path
    /// could not hold, or whose type is the link list only the links module writes.
    BadField { module: String, field: String },
    /// A plugin that asks for a read of the link graph.
    LinkRead(String),
    /// A plugin that asks to follow card references at a path that is not a card reference
    /// field of its own, listed in its index paths.
    RefRead { module: String, path: String },
    /// A plugin that requires a module the server does not have.
    RequirementMissing { module: String, requires: String },
    /// Plugins that require each other in a circle, by name.
    RequirementCycle(Vec<String>),
    /// A plugin defines a role not named `<plugin>.<name>`.
    RoleOutsideNamespace { module: String, role: String },
    /// A plugin provides or needs a role that is neither built in nor defined by a plugin
    /// this server has.
    UnknownRole { module: String, role: String },
    /// A plugin provides a role with something that is not a field of its schema of the
    /// role's type.
    RoleNotAField {
        module: String,
        role: String,
        field: String,
    },
    /// A plugin defines or provides a role twice, or gives one field two roles.
    RoleTwice { module: String, role: String },
    /// A plugin whose schema carries no version: its data could not be edited.
    Unversioned(String),
}

/// A workflow rule that its module, or the lack of one, refuses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleIssue {
    /// Where it is in the workflow, such as `/states/2/rules/0/field`.
    pub path: String,
    pub detail: String,
}

/// A stored data schema, as the registry checks plugin names against it: its name
/// and the field names its layers define. A name may come more than once (one per
/// project or layer).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSchema<'a> {
    pub name: &'a str,
    pub fields: Vec<&'a str>,
}

/// The modules of a server: the built-ins in fixed order, then the plugins
/// by name, each after the plugins it requires. Hooks run in this order.
pub struct Registry {
    modules: Vec<Box<dyn CardModule>>,
}

impl Registry {
    /// Builds the registry, refusing every conflict at once. `stored` holds the
    /// data schemas defined anywhere, whose names and field names plugins may
    /// not share.
    pub fn new(
        mut plugins: Vec<Box<dyn CardModule>>,
        stored: &[StoredSchema<'_>],
    ) -> Result<Registry, Vec<RegistryError>> {
        plugins.sort_by_key(|p| p.name());
        let mut errors = missing_requirements(&plugins);
        let (plugins, cycles) = by_requirement(plugins);
        errors.extend(cycles.into_iter().map(RegistryError::RequirementCycle));
        let mut modules = builtin::modules();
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
            if stored.iter().any(|s| s.name == name) {
                errors.push(RegistryError::SchemaNameClash(name.into()));
            }
            let mut holders: Vec<&str> = stored
                .iter()
                .filter(|s| s.fields.contains(&name))
                .map(|s| s.name)
                .collect();
            holders.sort_unstable();
            holders.dedup();
            for schema in holders {
                errors.push(RegistryError::FieldNameClash {
                    plugin: name.into(),
                    schema: schema.into(),
                });
            }
            if plugin.schema().is_some_and(|s| s.name != name) {
                errors.push(RegistryError::SchemaNotOwn(name.into()));
            }
            if plugin
                .schema()
                .is_some_and(|s| s.name == name && !s.versioned)
            {
                errors.push(RegistryError::Unversioned(name.into()));
            }
            for field in plugin.schema().map(|s| s.fields).unwrap_or_default() {
                if !valid_name(field.name) || field.ty == ModuleType::LinkItems {
                    errors.push(RegistryError::BadField {
                        module: name.into(),
                        field: field.name.into(),
                    });
                }
            }
            let prefix = format!("{name}.");
            for rule in plugin.rules() {
                if !rule.strip_prefix(&prefix).is_some_and(valid_name) {
                    errors.push(RegistryError::RuleOutsideNamespace {
                        module: name.into(),
                        rule: (*rule).into(),
                    });
                }
            }
            for path in plugin.index_paths() {
                if path.len() <= prefix.len() || !path.starts_with(&prefix) {
                    errors.push(RegistryError::IndexPathOutsideNamespace {
                        module: name.into(),
                        path: (*path).into(),
                    });
                } else if !plugin
                    .schema()
                    .is_some_and(|s| s.fields.iter().any(|f| f.name == &path[prefix.len()..]))
                {
                    errors.push(RegistryError::IndexPathNotAField {
                        module: name.into(),
                        path: (*path).into(),
                    });
                }
            }
            let asked = Operation::ALL.iter().flat_map(|op| plugin.reads(*op));
            let asked: Vec<ReadSpec> = asked.collect();
            if asked.iter().any(|spec| spec.is_link_graph()) {
                errors.push(RegistryError::LinkRead(name.into()));
            }
            let is_ref = |path: &str| {
                let field = path.strip_prefix(&prefix);
                let fields = plugin.schema().map(|s| s.fields).unwrap_or_default();
                plugin.index_paths().contains(&path)
                    && fields
                        .iter()
                        .any(|f| Some(f.name) == field && f.ty == ModuleType::CardRef)
            };
            let paths: BTreeSet<&str> = asked.iter().filter_map(|s| s.ref_path()).collect();
            for path in paths.into_iter().filter(|p| !is_ref(p)) {
                errors.push(RegistryError::RefRead {
                    module: name.into(),
                    path: path.into(),
                });
            }
            modules.push(plugin);
        }
        let registry = Registry { modules };
        errors.extend(registry.role_errors());
        if errors.is_empty() {
            Ok(registry)
        } else {
            Err(errors)
        }
    }

    /// A registry of exactly `modules`, unchecked, for tests that need a
    /// module in a built-in's place.
    #[cfg(test)]
    pub(super) fn from_modules(modules: Vec<Box<dyn CardModule>>) -> Registry {
        Registry { modules }
    }

    /// Every module in hook order.
    pub fn modules(&self) -> impl Iterator<Item = &dyn CardModule> {
        self.modules.iter().map(|m| m.as_ref())
    }

    /// The names of the plugins, in hook order: the names that data schemas and their
    /// fields may not use.
    pub fn plugin_names(&self) -> Vec<&'static str> {
        self.modules
            .iter()
            .map(|m| m.name())
            .filter(|n| !BUILTIN_ORDER.contains(n))
            .collect()
    }

    /// The plugin `name`.
    pub fn plugin(&self, name: &str) -> Option<&dyn CardModule> {
        self.modules()
            .find(|m| m.name() == name && !BUILTIN_ORDER.contains(&name))
    }

    /// The module that provides the workflow rule `name`.
    pub fn rule_provider(&self, name: &str) -> Option<&dyn CardModule> {
        self.modules().find(|m| m.rules().contains(&name))
    }

    /// Checks every rule of `workflow` with the module that provides it, and returns
    /// every issue in the workflow's order.
    pub fn check_rules(&self, workflow: &Workflow) -> Result<(), Vec<RuleIssue>> {
        let states = workflow.states().iter().enumerate();
        let states = states.map(|(i, s)| (format!("/states/{i}"), RulePlace::State(s), &s.rules));
        let moves = workflow.transitions().iter().enumerate();
        let moves = moves.map(|(i, t)| {
            let at = format!("/transitions/{i}");
            (at, RulePlace::Transition(t), &t.rules)
        });
        let mut issues = Vec::new();
        for (at, place, rules) in states.chain(moves) {
            for (i, rule) in rules.iter().enumerate() {
                let path = format!("{at}/rules/{i}");
                let found = match self.rule_provider(&rule.rule) {
                    None => Err(SettingsIssue {
                        key: "rule".into(),
                        detail: "no module provides this rule".into(),
                    }),
                    Some(module) => module.check_rule(rule, place, workflow),
                };
                if let Err(SettingsIssue { key, detail }) = found {
                    let path = match key.as_str() {
                        "" => path,
                        key => format!("{path}/{}", token(key)),
                    };
                    issues.push(RuleIssue { path, detail });
                }
            }
        }
        if issues.is_empty() {
            Ok(())
        } else {
            Err(issues)
        }
    }

    /// What every module asks to read for this write, without repeats.
    pub fn reads(&self, op: Operation) -> Vec<ReadSpec> {
        let mut out = Vec::new();
        for spec in self.modules().flat_map(|m| m.reads(op)) {
            if !out.contains(&spec) {
                out.push(spec);
            }
        }
        out
    }
}

/// What the plugins, already sorted by name, require and the server does not have.
fn missing_requirements(plugins: &[Box<dyn CardModule>]) -> Vec<RegistryError> {
    let known =
        |name: &str| BUILTIN_ORDER.contains(&name) || plugins.iter().any(|p| p.name() == name);
    let required = plugins
        .iter()
        .flat_map(|p| p.requires().iter().map(|r| (p.name(), *r)));
    required
        .filter(|(_, r)| !known(r))
        .map(|(module, requires)| RegistryError::RequirementMissing {
            module: module.into(),
            requires: requires.into(),
        })
        .collect()
}

/// The plugins with each one after those it requires, otherwise in the order given, and
/// each circle of plugins that require each other, by name.
fn by_requirement(
    mut waiting: Vec<Box<dyn CardModule>>,
) -> (Vec<Box<dyn CardModule>>, Vec<Vec<String>>) {
    let mut ordered = Vec::new();
    // The first plugin that requires none of those still waiting goes next.
    let free = |waiting: &[Box<dyn CardModule>]| {
        waiting.iter().position(|p| {
            let mut required = p.requires().iter();
            !required.any(|r| waiting.iter().any(|w| w.name() == *r))
        })
    };
    while let Some(next) = free(&waiting) {
        ordered.push(waiting.remove(next));
    }
    // What still waits is on a circle or requires one that is. Two plugins are on the
    // same circle when each requires the other, directly or through others.
    let needs: Vec<BTreeSet<&str>> = waiting
        .iter()
        .map(|p| all_required(&waiting, p.requires()))
        .collect();
    let mut cycles: Vec<Vec<String>> = Vec::new();
    for (i, p) in waiting.iter().enumerate() {
        let on_circle =
            |j: &usize| needs[i].contains(waiting[*j].name()) && needs[*j].contains(p.name());
        // Its first plugin lists the circle.
        let circle: Vec<usize> = (0..waiting.len()).filter(on_circle).collect();
        if circle.first() == Some(&i) {
            cycles.push(
                circle
                    .iter()
                    .map(|j| waiting[*j].name().to_owned())
                    .collect(),
            );
        }
    }
    ordered.append(&mut waiting);
    (ordered, cycles)
}

/// `requires` and everything those of `plugins` require in turn.
fn all_required(
    plugins: &[Box<dyn CardModule>],
    requires: &[&'static str],
) -> BTreeSet<&'static str> {
    let mut found = BTreeSet::new();
    let mut next = requires.to_vec();
    while let Some(name) = next.pop() {
        if found.insert(name) {
            let named = plugins.iter().filter(|p| p.name() == name);
            next.extend(named.flat_map(|p| p.requires()));
        }
    }
    found
}
