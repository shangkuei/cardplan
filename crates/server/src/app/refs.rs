//! Card references in plugin fields: codes turned into ids and back, and the cards a
//! module follows them to. Clients see and send codes; the store holds ids.

use super::card::merged;
use super::status::types_of;
use crate::store::index::card_ref;
use crate::store::{CardHead, ReadPlan, ReadStore, RefStart, SchemaRow, Snapshot, StoreError};
use cardplan_core::module::{
    Ancestors, ModuleType, Operation, ReadSpec, RefCard, RefReads, Referrers, Registry, TypeConfig,
};
use cardplan_core::workflow::StateClass;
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

/// Takes out of the fields a plan file sends for the stored card `head` each null that
/// stands for a reference to a card that is not `known`: the export writes one as null, so
/// it is no change.
pub(super) fn keep_dangling(
    registry: &Registry,
    sent: &mut Map<String, Value>,
    head: &CardHead,
    known: impl Fn(i64) -> bool,
) {
    for (plugin, field) in ref_fields(registry) {
        let dangling =
            stored_at(Some(head), &format!("{plugin}.{field}")).is_some_and(|id| !known(id));
        let group = sent.get_mut(plugin).and_then(Value::as_object_mut);
        if let Some(group) = group.filter(|g| dangling && g.get(field).is_some_and(Value::is_null))
        {
            group.remove(field);
        }
    }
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

/// What a write that sends `sent` puts at `path` (`plugin.field`); `None` when it leaves
/// the field alone. A null group clears its fields.
fn sent_at<'a>(sent: &'a Map<String, Value>, path: &str) -> Option<&'a Value> {
    let (plugin, field) = path.split_once('.')?;
    let group = sent.get(plugin)?;
    if group.is_null() {
        return Some(group);
    }
    group.get(field)
}

/// The card a stored card holds at `path`.
fn stored_at(head: Option<&CardHead>, path: &str) -> Option<i64> {
    let pointer = format!("/{}", path.replace('.', "/"));
    head?.fields.pointer(&pointer).and_then(card_ref)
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
    let new_type = sent.get("type").and_then(|t| t.get("name"));
    let new_type = new_type.and_then(Value::as_str);
    let retyped = new_type.is_some_and(|t| head.is_some_and(|h| h.type_name != t));
    for spec in specs(registry, ops) {
        match spec {
            ReadSpec::AncestorsByPath { path } => {
                // A field left out is followed as the index has it. The index of another
                // type may lack it, though the write puts what the card holds back in.
                let start = match sent_at(sent, path) {
                    Some(value) => value.as_str().map(|code| RefStart::Code(code.into())),
                    None if retyped => stored_at(head, path).map(RefStart::Id),
                    None => head.map(|h| RefStart::NamedBy(h.id)),
                };
                reads.ref_chains.push((path.into(), start));
            }
            ReadSpec::ReferrersByPath { path } => {
                reads.referrers.push((path.into(), head.map(|h| h.id)));
            }
            _ => {}
        }
    }
}

/// The answers to the reads [`plan`] asked for on `ops`. One the snapshot lacks is left
/// out, which the core refuses as a bug.
pub(super) fn answers(registry: &Registry, ops: &[Operation], snapshot: &Snapshot) -> RefReads {
    let specs = specs(registry, ops);
    if specs.is_empty() {
        return RefReads::default();
    }
    let loaded = snapshot.cards.iter().chain(&snapshot.base.card);
    let known = loaded.map(|c| (c.id, seen(c))).collect();
    let found = |read: &[(String, Vec<i64>)], path: &str| {
        let ids = read.iter().find(|(p, _)| p == path);
        ids.map(|(_, ids)| ids.clone())
    };
    let written = snapshot.base.card.as_ref().map(|c| c.id);
    build(&specs, &known, written, |spec| match spec {
        ReadSpec::AncestorsByPath { path } => found(&snapshot.ref_chains, path),
        ReadSpec::ReferrersByPath { path } => found(&snapshot.referrers, path),
        _ => None,
    })
}

/// The references a status write of the stored card `head` follows, read outside a write.
/// Cards that name it are not read.
pub(super) async fn followed<S: ReadStore>(
    store: &S,
    registry: &Registry,
    head: &CardHead,
) -> Result<RefReads, StoreError> {
    let specs = specs(registry, &[Operation::Status]);
    let (mut known, mut chains) = (BTreeMap::new(), Vec::new());
    for spec in &specs {
        let ReadSpec::AncestorsByPath { path } = spec else {
            continue;
        };
        let (mut at, mut chain) = (head.id, Vec::new());
        loop {
            let rows = store.index_of(at).await?;
            let named = rows.iter().find(|r| r.path == *path);
            let Some(id) = named.and_then(|r| r.value.parse::<i64>().ok()) else {
                break;
            };
            if chain.contains(&id) {
                break;
            }
            let found = store.cards_by_ids(head.project_id, &[id]).await?;
            let Some(card) = found.first() else { break };
            known.insert(id, seen(card));
            chain.push(id);
            at = id;
        }
        chains.push((*path, chain));
    }
    Ok(build(&specs, &known, Some(head.id), |spec| match spec {
        ReadSpec::AncestorsByPath { path } => {
            let chain = chains.iter().find(|(p, _)| *p == path);
            chain.map(|(_, ids)| ids.clone())
        }
        _ => None,
    }))
}

/// The reads of `specs` for the card `written`, `None` for a new one: `ids` gives the
/// cards of each, and `known` holds them.
fn build(
    specs: &[ReadSpec],
    known: &BTreeMap<i64, RefCard>,
    written: Option<i64>,
    ids: impl Fn(ReadSpec) -> Option<Vec<i64>>,
) -> RefReads {
    let mut out = RefReads::default();
    for spec in specs {
        let Some(ids) = ids(*spec) else { continue };
        let cards = ids.iter().filter_map(|id| known.get(id));
        match spec {
            ReadSpec::AncestorsByPath { path } => out.ancestors.push(Ancestors {
                path: (*path).to_owned(),
                cards: cards.cloned().collect(),
            }),
            ReadSpec::ReferrersByPath { path } => out.referrers.push(Referrers {
                path: (*path).to_owned(),
                cards: cards
                    .filter(|c| !c.archived && !c.merged && Some(c.id) != written)
                    .cloned()
                    .collect(),
            }),
            _ => {}
        }
    }
    out
}

fn seen(head: &CardHead) -> RefCard {
    RefCard {
        id: head.id,
        state: head.state.clone(),
        class: head.class.as_deref().and_then(StateClass::parse),
        archived: head.archived,
        merged: merged(head),
    }
}

/// The references between all the cards of a project, for a write of many cards at once:
/// each card is checked against the state the whole write leaves. Empty when no module
/// follows references.
pub(super) struct Graph {
    specs: Vec<ReadSpec>,
    known: BTreeMap<i64, RefCard>,
    /// By path, each card's value.
    to: BTreeMap<&'static str, BTreeMap<i64, i64>>,
}

impl Graph {
    /// The graph of `heads`, as the write leaves their types and marks. `sent` holds the
    /// fields the write sends for a card, ids in place of codes. As in the index, a card
    /// whose type does not list the plugin names no card.
    pub(super) fn new(
        registry: &Registry,
        ops: &[Operation],
        rows: &[&SchemaRow],
        heads: &[&CardHead],
        sent: &BTreeMap<i64, &Map<String, Value>>,
    ) -> Graph {
        let mut graph = Graph {
            specs: specs(registry, ops),
            known: BTreeMap::new(),
            to: BTreeMap::new(),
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
        if paths.is_empty() {
            return graph;
        }
        graph.known = heads.iter().map(|h| (h.id, seen(h))).collect();
        // `None` for a plan whose type settings do not parse: its cards keep the
        // references they hold, as the index does.
        let mut types: BTreeMap<i64, Option<TypeConfig>> = BTreeMap::new();
        for path in paths {
            let plugin = path.split('.').next().unwrap_or_default();
            let mut to = BTreeMap::new();
            for head in heads {
                let types = types.entry(head.plan_id).or_insert_with(|| {
                    types_of(rows, Some(head.plan_id))
                        .inspect_err(|m| {
                            let plan = head.plan_id;
                            eprintln!("cardplan-server: type settings of plan {plan}: {m}");
                        })
                        .ok()
                });
                let listed = types
                    .as_ref()
                    .is_none_or(|t| t.get(&head.type_name).is_some_and(|d| d.uses(plugin)));
                if !listed {
                    continue;
                }
                let sent = sent.get(&head.id).and_then(|s| sent_at(s, path));
                let id = match sent {
                    Some(value) => card_ref(value),
                    None => stored_at(Some(head), path),
                };
                if let Some(id) = id {
                    to.insert(head.id, id);
                }
            }
            graph.to.insert(path, to);
        }
        graph
    }

    /// Records that the write leaves card `id` in `state`.
    pub(super) fn moves(&mut self, id: i64, state: &str, class: Option<StateClass>) {
        if let Some(card) = self.known.get_mut(&id) {
            state.clone_into(&mut card.state);
            card.class = class;
        }
    }

    /// The reads of card `id`.
    pub(super) fn answers(&self, id: i64) -> RefReads {
        build(&self.specs, &self.known, Some(id), |spec| match spec {
            ReadSpec::AncestorsByPath { path } => {
                let (to, mut chain) = (&self.to[path], Vec::new());
                let mut next = to.get(&id);
                while let Some(id) = next.filter(|id| !chain.contains(*id)) {
                    chain.push(*id);
                    next = to.get(id);
                }
                Some(chain)
            }
            ReadSpec::ReferrersByPath { path } => {
                let from = self.to[path].iter().filter(|(_, to)| **to == id);
                Some(from.map(|(from, _)| *from).collect())
            }
            _ => None,
        })
    }
}
