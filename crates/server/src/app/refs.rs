//! Card references in plugin fields: codes turned into ids and back, and the cards a
//! module follows them to. Clients see and send codes; the store holds ids.

use super::card::{class, merged};
use super::status::types_of;
use crate::store::index::card_ref;
use crate::store::{CardHead, ReadPlan, RefStart, SchemaRow, Snapshot};
use cardplan_core::module::{
    Ancestors, ModuleType, Operation, ReadSpec, RefCard, RefReads, Referrers, Registry, TypeConfig,
};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// The plugin fields that hold a card, as `(plugin, field)`.
fn ref_fields(registry: &Registry) -> impl Iterator<Item = (&'static str, &'static str)> + '_ {
    let plugins = registry.plugin_names().into_iter();
    plugins.flat_map(|name| {
        let schema = registry.plugin(name).and_then(|m| m.schema());
        let fields = schema.map(|s| s.fields).unwrap_or_default();
        let refs = fields.iter().filter(|f| f.ty == ModuleType::CardRef);
        refs.map(move |f| (name, f.name))
    })
}

/// The codes the plugin fields of a request name.
pub(super) fn codes(registry: &Registry, sent: &Map<String, Value>) -> Vec<String> {
    ref_fields(registry)
        .filter_map(|(plugin, field)| sent.get(plugin)?.get(field)?.as_str())
        .map(str::to_owned)
        .collect()
}

/// Turns the codes in the plugin fields of a request into ids. The error is the path of
/// the first value that is neither null nor the code of a card `id_of` knows.
pub(super) fn to_ids(
    registry: &Registry,
    sent: &mut Map<String, Value>,
    id_of: impl Fn(&str) -> Option<i64>,
) -> Result<(), String> {
    for (plugin, field) in ref_fields(registry) {
        let group = sent.get_mut(plugin).and_then(Value::as_object_mut);
        let Some(value) = group.and_then(|g| g.get_mut(field)) else {
            continue;
        };
        if !value.is_null() {
            let id = value.as_str().and_then(&id_of);
            *value = id
                .ok_or_else(|| format!("/fields/{plugin}/{field}"))?
                .into();
        }
    }
    Ok(())
}

/// Turns the ids in the plugin group `name` of a card read into what `shown` makes of
/// them.
pub(super) fn to_codes(
    registry: &Registry,
    name: &str,
    group: &mut Value,
    shown: impl Fn(&Value) -> Value,
) {
    for (_, field) in ref_fields(registry).filter(|(plugin, _)| *plugin == name) {
        if let Some(value) = group.get_mut(field).filter(|v| !v.is_null()) {
            *value = shown(value);
        }
    }
}

/// The ids of the cards that the plugin fields of `head` name.
pub(super) fn ids(registry: &Registry, head: &CardHead) -> Vec<i64> {
    ref_fields(registry)
        .filter_map(|(plugin, field)| card_ref(head.fields.get(plugin)?.get(field)?))
        .collect()
}

/// The reference reads modules ask for on `ops`.
fn specs(registry: &Registry, ops: &[Operation]) -> Vec<ReadSpec> {
    let mut out = Vec::new();
    for spec in ops.iter().flat_map(|op| registry.reads(*op)) {
        let follows = matches!(
            spec,
            ReadSpec::AncestorsByPath { .. } | ReadSpec::ReferrersByPath { .. }
        );
        if follows && !out.contains(&spec) {
            out.push(spec);
        }
    }
    out
}

/// The value at `path` (`plugin.field`) after a write that sends `sent` for a card stored
/// with `stored`: a field left out keeps its value, and a null group clears it.
fn after<'a>(sent: &'a Map<String, Value>, stored: &'a Value, path: &str) -> Option<&'a Value> {
    let (plugin, field) = path.split_once('.')?;
    match sent.get(plugin) {
        Some(Value::Null) => None,
        Some(group) if group.get(field).is_some() => group.get(field),
        _ => stored.get(plugin)?.get(field),
    }
}

/// Adds to `reads` what the modules follow on `ops`, for a write that sends `sent` (codes
/// as the client wrote them) for the stored card `head`, or for a new card.
pub(super) fn plan(
    registry: &Registry,
    ops: &[Operation],
    sent: &Map<String, Value>,
    head: Option<&CardHead>,
    reads: &mut ReadPlan,
) {
    let stored = head.map_or(&Value::Null, |h| &h.fields);
    for spec in specs(registry, ops) {
        match spec {
            ReadSpec::AncestorsByPath { path } => {
                let start = match after(sent, stored, path) {
                    Some(Value::String(code)) => Some(RefStart::Code(code.clone())),
                    value => value.and_then(card_ref).map(RefStart::Id),
                };
                reads.ref_chains.extend(start.map(|s| (path.into(), s)));
            }
            ReadSpec::ReferrersByPath { path } => {
                reads
                    .referrers
                    .extend(head.map(|h| (path.to_owned(), h.id)));
            }
            _ => {}
        }
    }
}

/// The answers to the reads [`plan`] asked for on `ops`.
pub(super) fn answers(
    registry: &Registry,
    ops: &[Operation],
    snapshot: &Snapshot,
) -> Result<RefReads, String> {
    let known: BTreeMap<i64, &CardHead> = snapshot
        .cards
        .iter()
        .chain(&snapshot.base.card)
        .map(|c| (c.id, c))
        .collect();
    let found = |read: &[(String, Vec<i64>)], path: &str| {
        let ids = read.iter().find(|(p, _)| p == path);
        ids.map(|(_, ids)| ids.clone()).unwrap_or_default()
    };
    build(&specs(registry, ops), &known, |spec| match spec {
        ReadSpec::AncestorsByPath { path } => found(&snapshot.ref_chains, path),
        ReadSpec::ReferrersByPath { path } => found(&snapshot.referrers, path),
        _ => vec![],
    })
}

/// The reads of `specs`, `ids` giving the cards of each and `known` their heads.
fn build(
    specs: &[ReadSpec],
    known: &BTreeMap<i64, &CardHead>,
    ids: impl Fn(ReadSpec) -> Vec<i64>,
) -> Result<RefReads, String> {
    let mut out = RefReads::default();
    for spec in specs {
        let heads = ids(*spec).into_iter().filter_map(|id| known.get(&id));
        match spec {
            ReadSpec::AncestorsByPath { path } => out.ancestors.push(Ancestors {
                path: (*path).to_owned(),
                cards: heads.map(|h| seen(h)).collect::<Result<_, _>>()?,
            }),
            ReadSpec::ReferrersByPath { path } => out.referrers.push(Referrers {
                path: (*path).to_owned(),
                cards: heads
                    .filter(|h| !h.archived && !merged(h))
                    .map(|h| seen(h))
                    .collect::<Result<_, _>>()?,
            }),
            _ => {}
        }
    }
    Ok(out)
}

fn seen(head: &CardHead) -> Result<RefCard, String> {
    Ok(RefCard {
        id: head.id,
        state: head.state.clone(),
        class: class(head)?,
        archived: head.archived,
        merged: merged(head),
    })
}

/// The references between all the cards of a project, for a write of many cards at once:
/// each card is checked against the state the whole write leaves.
pub(super) struct Graph<'a> {
    specs: Vec<ReadSpec>,
    known: BTreeMap<i64, &'a CardHead>,
    /// By path, each card's value.
    to: BTreeMap<&'static str, BTreeMap<i64, i64>>,
}

impl<'a> Graph<'a> {
    /// The graph of `heads`, as the write leaves their types and marks. `sent` holds the
    /// fields the write sends for a card, ids in place of codes. As in the index, a card
    /// whose type does not list the plugin names no card.
    pub(super) fn new(
        registry: &Registry,
        ops: &[Operation],
        rows: &[&SchemaRow],
        heads: impl Iterator<Item = &'a CardHead>,
        sent: &BTreeMap<i64, &Map<String, Value>>,
    ) -> Graph<'a> {
        let specs = specs(registry, ops);
        let mut graph = Graph {
            known: heads.map(|h| (h.id, h)).collect(),
            to: BTreeMap::new(),
            specs,
        };
        let paths: BTreeSet<&'static str> = graph
            .specs
            .iter()
            .filter_map(|spec| match spec {
                ReadSpec::AncestorsByPath { path } | ReadSpec::ReferrersByPath { path } => {
                    Some(*path)
                }
                _ => None,
            })
            .collect();
        let mut types: BTreeMap<i64, TypeConfig> = BTreeMap::new();
        let none = Map::new();
        for path in paths {
            let plugin = path.split('.').next().unwrap_or_default();
            let mut to = BTreeMap::new();
            for head in graph.known.values() {
                let types = types.entry(head.plan_id).or_insert_with(|| {
                    types_of(rows, Some(head.plan_id)).unwrap_or_else(|m| {
                        let plan = head.plan_id;
                        eprintln!("cardplan-server: type settings of plan {plan}: {m}");
                        TypeConfig::default()
                    })
                });
                if !types.get(&head.type_name).is_some_and(|d| d.uses(plugin)) {
                    continue;
                }
                let sent = sent.get(&head.id).copied().unwrap_or(&none);
                if let Some(id) = after(sent, &head.fields, path).and_then(card_ref) {
                    to.insert(head.id, id);
                }
            }
            graph.to.insert(path, to);
        }
        graph
    }

    /// The reads of card `id`.
    pub(super) fn answers(&self, id: i64) -> Result<RefReads, String> {
        build(&self.specs, &self.known, |spec| match spec {
            ReadSpec::AncestorsByPath { path } => {
                let (to, mut chain) = (&self.to[path], Vec::new());
                let mut next = to.get(&id);
                while let Some(id) = next.filter(|id| !chain.contains(*id)) {
                    chain.push(*id);
                    next = to.get(id);
                }
                chain
            }
            ReadSpec::ReferrersByPath { path } => {
                let from = self.to[path].iter().filter(|(_, to)| **to == id);
                from.map(|(from, _)| *from).collect()
            }
            _ => vec![],
        })
    }
}
