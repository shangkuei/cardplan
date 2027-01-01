//! Writing type settings (`schema put type`) at the project or plan layer.

use super::schema::{TYPE, defined, refused, reindex, with_plan};
use super::status::{card_of, data_schemas, types_of};
use crate::store::{Change, Reject, SchemaRow, Snapshot};
use cardplan_core::error::Error;
use cardplan_core::module::{FinishLink, Registry, TypeConfig, TypeUse};
use cardplan_core::schema::DataSchema;
use serde_json::Value;
use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap};

/// The changes that write `definition` as the type settings of `plan` (the project
/// layer for `None`), or the refusal. `version` is the new version.
pub(super) fn decide(
    registry: &Registry,
    snapshot: &Snapshot,
    plan: Option<i64>,
    definition: &Value,
    version: i64,
) -> Result<Result<Vec<Change>, Reject>, String> {
    let plans = &snapshot.plans;
    let refuse = |e: Error| Ok(Err(refused(e, plans)));
    let rows: Vec<&SchemaRow> = snapshot.schemas.iter().collect();
    let named = plan.map(|p| p.to_string());
    let stored = |e: Error| format!("stored type settings: {e}");
    let project = types_of(&rows, None)?;
    let data: Vec<&str> = rows
        .iter()
        .filter(|r| r.plan_id.is_none() && r.name != TYPE)
        .map(|r| r.name.as_str())
        .collect();

    // The layer itself: its shape, its schemas and its modules.
    let outer = match plan {
        Some(_) => project.type_names(),
        None => vec![],
    };
    let new = match TypeConfig::parse(definition, &outer) {
        Ok(new) => new,
        Err(e) => return refuse(with_plan(e, plan)),
    };
    if let Err(e) = new.check_schemas(named.as_deref(), &data, &registry.plugin_names()) {
        return refuse(e);
    }
    if let Err(e) = new.check_modules(named.as_deref(), registry) {
        return refuse(e);
    }

    // The schema rows as they will be.
    let mut after: Vec<SchemaRow> = snapshot
        .schemas
        .iter()
        .filter(|r| !(r.name == TYPE && r.plan_id == plan))
        .cloned()
        .collect();
    after.push(SchemaRow {
        name: TYPE.into(),
        plan_id: plan,
        body: definition.clone(),
        version,
    });
    let after: Vec<&SchemaRow> = after.iter().collect();

    // Both layers still fit together in every plan this layer reaches.
    let reached: Vec<i64> = match plan {
        Some(plan) => vec![plan],
        None => plans.iter().map(|(id, _)| *id).collect(),
    };
    let new_project = match plan {
        Some(_) => project.clone(),
        None => new.clone(),
    };
    let mut clashes = Vec::new();
    for &p in &reached {
        let Some(row) = after
            .iter()
            .find(|r| r.name == TYPE && r.plan_id == Some(p))
        else {
            continue;
        };
        let checked = TypeConfig::parse(&row.body, &new_project.type_names())
            .map_err(|e| with_plan(e, Some(p)))
            .and_then(|layer| new_project.with_plan(&p.to_string(), &layer));
        if let Err(Error::SchemaIncompatible(issues)) = checked {
            clashes.extend(issues);
        } else if let Err(e) = checked {
            return refuse(e);
        }
    }
    if !clashes.is_empty() {
        return refuse(Error::schema_incompatible(clashes));
    }

    // Types that have cards keep their rules.
    let old = match plan {
        None => project.clone(),
        Some(p) => match rows.iter().find(|r| r.name == TYPE && r.plan_id == Some(p)) {
            Some(row) => TypeConfig::parse(&row.body, &outer).map_err(stored)?,
            None => TypeConfig::default(),
        },
    };
    let cards: Vec<_> = snapshot
        .cards
        .iter()
        .filter(|c| plan.is_none_or(|p| c.plan_id == p))
        .collect();
    let types_by_id: HashMap<i64, &str> = snapshot
        .cards
        .iter()
        .map(|c| (c.id, c.type_name.as_str()))
        .collect();
    let mut in_use: BTreeSet<&str> = BTreeSet::new();
    let mut used = TypeUse::default();
    for head in &cards {
        in_use.insert(&head.type_name);
        let items = head
            .fields
            .pointer("/links/items")
            .and_then(Value::as_array);
        for item in items.into_iter().flatten() {
            if item.get("kind").and_then(Value::as_str) != Some("finish") {
                continue;
            }
            // Like the link checks, a target that is no card of the project is skipped.
            let to = item.get("to").and_then(Value::as_i64);
            if let Some(to_type) = to.and_then(|id| types_by_id.get(&id)) {
                used.finish_links.push(FinishLink {
                    from: head.code.clone(),
                    from_type: head.type_name.clone(),
                    to_type: (*to_type).to_owned(),
                });
            }
        }
    }
    used.in_use = in_use.iter().map(|t| (*t).to_owned()).collect();
    // The cards of each in-use type whose values don't fit a schema the type gains,
    // each judged by the schema as merged in its own plan.
    let mut nonconforming: HashMap<(&str, &str), Vec<String>> = HashMap::new();
    let mut merged: HashMap<(i64, &str), DataSchema> = HashMap::new();
    for (name, def) in new.iter() {
        let had = old.get(name).map(|d| d.schemas.as_slice()).unwrap_or(&[]);
        for schema in def.schemas.iter().filter(|s| !had.contains(s)) {
            for head in cards.iter().filter(|c| c.type_name == *name) {
                let merged = match merged.entry((head.plan_id, schema.as_str())) {
                    Entry::Occupied(slot) => slot.into_mut(),
                    Entry::Vacant(slot) => {
                        let mut one =
                            data_schemas(&rows, Some(head.plan_id), std::slice::from_ref(schema))?;
                        slot.insert(one.remove(0))
                    }
                };
                if merged
                    .validate_value(card_of(head)?.live(schema), "")
                    .is_err()
                {
                    nonconforming
                        .entry((name, schema))
                        .or_default()
                        .push(head.code.clone());
                }
            }
        }
    }
    for codes in nonconforming.values_mut() {
        codes.sort();
    }
    let nonconforming = |ty: &str, schema: &str| {
        nonconforming
            .get(&(ty, schema))
            .cloned()
            .unwrap_or_default()
    };
    if let Err(e) = old.check_change(&new, named.as_deref(), &used, &nonconforming) {
        return refuse(e);
    }

    // Each role at most once per type, and each one a plugin needs, in every scope the
    // layer reaches.
    let scopes: Vec<Option<i64>> = match plan {
        Some(p) => vec![Some(p)],
        None => std::iter::once(None)
            .chain(reached.iter().map(|p| Some(*p)))
            .collect(),
    };
    for scope in scopes {
        let types = types_of(&after, scope)?;
        let was = types_of(&rows, scope)?;
        // The other layer's types are not this write's to refuse.
        for (name, def) in types.iter().filter(|(n, _)| new.get(n).is_some()) {
            // A type whose schemas and modules stay keeps the roles it had, but a schema may
            // have given up one that its modules need.
            let same = (was.get(name))
                .is_some_and(|w| w.schemas == def.schemas && w.modules == def.modules);
            if same && def.modules.is_empty() {
                continue;
            }
            let merged = data_schemas(&after, scope, &defined(&after, &def.schemas))?;
            let checked = match same {
                true => Ok(()),
                false => registry.check_role_providers(def, &merged),
            };
            if let Err(e) = checked.and_then(|()| registry.check_needed_roles(name, def, &merged)) {
                return refuse(with_plan(e, scope));
            }
        }
    }

    let mut changes = vec![Change::PutSchema {
        plan_id: plan,
        name: TYPE.into(),
        body: definition.clone(),
        version,
    }];
    changes.extend(reindex(
        registry,
        &snapshot.cards,
        plan,
        None,
        &rows,
        &after,
    )?);
    Ok(Ok(changes))
}
