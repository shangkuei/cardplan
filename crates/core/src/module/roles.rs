//! What modules define, provide and need of roles: names for what a field means, so that
//! a module can read a value without naming the module or data schema that holds it.

use std::collections::{BTreeMap, BTreeSet};

use super::{BUILTIN_ORDER, CardModule, ModuleType, Registry, RegistryError, TypeDef, valid_name};
use crate::error::{Error, Incompatibility, IncompatibleReason};
use crate::schema::{
    DataSchema, Field, FieldType, Options, Role, SchemaDef, check_type_roles, token,
};

impl Registry {
    /// The type of the fields that may hold `role`: a built-in one, or one a plugin here
    /// defines.
    fn role_type(&self, role: &Role) -> Option<FieldType> {
        let defined = || {
            let mut roles = self.modules().flat_map(|m| m.roles());
            roles.find(|(name, _)| *name == role.as_str())
        };
        role.field_type().or_else(|| defined().map(|(_, ty)| *ty))
    }

    /// The fields that give a card of type `def` its roles from modules, in the form of
    /// data schemas: one for each module that provides any. Chained after the type's data
    /// schemas, they complete what [`crate::card::Card::roles`] reads.
    pub fn role_schemas(&self, def: &TypeDef) -> Vec<DataSchema> {
        let used = |m: &&dyn CardModule| BUILTIN_ORDER.contains(&m.name()) || def.uses(m.name());
        let schema = |m: &dyn CardModule| DataSchema {
            name: m.name().to_owned(),
            title: None,
            description: None,
            fields: provided_fields(m),
            required: BTreeSet::new(),
        };
        self.modules()
            .filter(|m| used(m) && !m.provides().is_empty())
            .map(schema)
            .collect()
    }

    /// Checks that each role of a type has at most one provider. `def` are the type's
    /// settings and `schemas` its merged data schemas.
    pub fn check_role_providers(&self, def: &TypeDef, schemas: &[DataSchema]) -> Result<(), Error> {
        let modules = self.role_schemas(def);
        check_type_roles(&schemas.iter().chain(&modules).collect::<Vec<_>>())
    }

    /// Checks that each role a plugin listed by the type `name` needs has a provider. For
    /// writes of type settings only: a data schema may give up a role, or a needed role
    /// could not move from there to another provider.
    pub fn check_needed_roles(
        &self,
        name: &str,
        def: &TypeDef,
        schemas: &[DataSchema],
    ) -> Result<(), Error> {
        let modules = self.role_schemas(def);
        let provided: BTreeSet<&str> = schemas
            .iter()
            .chain(&modules)
            .flat_map(|s| s.fields.values())
            .filter_map(|f| f.role.as_ref().map(Role::as_str))
            .collect();
        let mut issues = Vec::new();
        for (i, module) in def.modules.iter().enumerate() {
            let needs = self.plugin(module).map(|p| p.needs()).unwrap_or_default();
            for role in needs.iter().filter(|r| !provided.contains(*r)) {
                issues.push(Incompatibility {
                    plan: None,
                    path: format!("/types/{}/modules/{i}", token(name)),
                    reason: IncompatibleReason::RoleNotProvided((*role).to_owned()),
                });
            }
        }
        refuse(issues)
    }

    /// Checks the plugin roles that the layer `written` puts on its fields: a plugin here
    /// defines each, for fields of the type they have in `merged`. The built-in roles are
    /// checked when a layer is parsed.
    pub fn check_plugin_roles(
        &self,
        written: &SchemaDef,
        merged: &DataSchema,
    ) -> Result<(), Error> {
        let mut issues = Vec::new();
        for (name, field) in &written.properties {
            let Some(role @ Role::Plugin(_)) = &field.role else {
                continue;
            };
            let ty = merged.fields.get(name).map(|f| f.ty);
            let reason = match self.role_type(role) {
                Some(expected) if Some(expected) == ty => continue,
                Some(expected) => IncompatibleReason::RoleTypeMismatch {
                    role: role.clone(),
                    expected,
                },
                None => IncompatibleReason::UnknownRole(role.as_str().to_owned()),
            };
            issues.push(Incompatibility {
                plan: None,
                path: format!("/properties/{}/x-role", token(name)),
                reason,
            });
        }
        refuse(issues)
    }

    /// What is wrong with the roles the plugins define, provide and need.
    pub(super) fn role_errors(&self) -> Vec<RegistryError> {
        let mut errors = Vec::new();
        for plugin in self.modules().filter(|m| self.plugin(m.name()).is_some()) {
            let module = plugin.name();
            let named = |role: &str| (module.to_owned(), role.to_owned());
            let mut defined = BTreeSet::new();
            for (role, _) in plugin.roles() {
                let own = role.strip_prefix(module).and_then(|r| r.strip_prefix('.'));
                let (module, role_name) = named(role);
                if !own.is_some_and(valid_name) {
                    errors.push(RegistryError::RoleOutsideNamespace {
                        module,
                        role: role_name,
                    });
                } else if !defined.insert(*role) {
                    errors.push(RegistryError::RoleTwice {
                        module,
                        role: role_name,
                    });
                }
            }
            let known = |role: &str| Role::parse(role).and_then(|r| self.role_type(&r));
            let (mut roles, mut fields) = (BTreeSet::new(), BTreeSet::new());
            for (role, field) in plugin.provides() {
                let (module, role_name) = named(role);
                let Some(ty) = known(role) else {
                    errors.push(RegistryError::UnknownRole {
                        module,
                        role: role_name,
                    });
                    continue;
                };
                if own_field(plugin, field) != Some(ty) {
                    errors.push(RegistryError::RoleNotAField {
                        module,
                        role: role_name,
                        field: (*field).to_owned(),
                    });
                } else if !roles.insert(*role) || !fields.insert(*field) {
                    errors.push(RegistryError::RoleTwice {
                        module,
                        role: role_name,
                    });
                }
            }
            for role in plugin.needs().iter().filter(|r| known(r).is_none()) {
                let (module, role) = named(role);
                errors.push(RegistryError::UnknownRole { module, role });
            }
        }
        errors
    }
}

/// The type of the field `name` of the module's own schema; a link or card reference field
/// has none that a role could have.
fn own_field(module: &dyn CardModule, name: &str) -> Option<FieldType> {
    let field = module.schema()?.fields.iter().find(|f| f.name == name)?;
    match field.ty {
        ModuleType::Plain(ty) => Some(ty),
        ModuleType::LinkItems | ModuleType::CardRef => None,
    }
}

/// The fields `module` provides roles with, each with its role.
fn provided_fields(module: &dyn CardModule) -> BTreeMap<String, Field> {
    let provided = module.provides().iter().filter_map(|(role, field)| {
        let field_def = Field {
            ty: own_field(module, field)?,
            enum_values: None,
            format: None,
            items: Options::default(),
            max_length: None,
            max_items: None,
            title: None,
            description: None,
            indexed: false,
            role: Some(Role::parse(role)?),
        };
        Some(((*field).to_owned(), field_def))
    });
    provided.collect()
}

fn refuse(issues: Vec<Incompatibility>) -> Result<(), Error> {
    if issues.is_empty() {
        Ok(())
    } else {
        Err(Error::schema_incompatible(issues))
    }
}
