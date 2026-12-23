use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde_json::Value;

use super::schema::LINKS;
use super::{
    CardHead, CardModule, IndexRow, ModuleSchema, Operation, ReadSpec, Reject, WriteContext,
};
use crate::card::Card;
use crate::readiness::LinkTarget;
use crate::workflow::{StateClass, Workflow};

/// The kind of a link: `start` waits before the card can start, `finish`
/// waits before it can be done.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LinkKind {
    Start,
    Finish,
}

impl LinkKind {
    /// The stored and API name.
    pub fn as_str(self) -> &'static str {
        match self {
            LinkKind::Start => "start",
            LinkKind::Finish => "finish",
        }
    }

    /// The kind named `name`.
    pub fn parse(name: &str) -> Option<LinkKind> {
        match name {
            "start" => Some(LinkKind::Start),
            "finish" => Some(LinkKind::Finish),
            _ => None,
        }
    }
}

/// One stored link of a card: the target's id and the kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Link {
    pub to: i64,
    pub kind: LinkKind,
}

/// A link between two cards, by id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Edge {
    pub from: i64,
    pub to: i64,
    pub kind: LinkKind,
}

/// A card at the other end of a link, as the checks see it. Type values are
/// the effective ones in that card's own plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkEnd {
    pub id: i64,
    pub state: String,
    /// The class of `state` in the card's own workflow.
    pub class: StateClass,
    pub archived: bool,
    pub merged: bool,
    pub type_name: Option<String>,
    /// The `finish_targets` of the card's type; `None` allows any type.
    pub finish_targets: Option<Vec<String>>,
    /// As in [`LinkTarget::valid_decision`].
    pub valid_decision: Option<bool>,
}

impl LinkEnd {
    fn target(&self) -> LinkTarget {
        LinkTarget {
            code: String::new(),
            class: self.class,
            merged: self.merged,
            valid_decision: self.valid_decision,
        }
    }

    fn closed(&self) -> bool {
        self.target().is_closed()
    }

    /// Not archived, not merged and not done.
    fn visible_unfinished(&self) -> bool {
        !self.archived && !self.merged && self.class != StateClass::Done
    }

    fn linked(&self, kind: LinkKind) -> LinkedCard {
        LinkedCard {
            card: self.id,
            state: self.state.clone(),
            kind: Some(kind),
        }
    }
}

/// The part of the link graph a write reads, all within the card's project.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkGraph {
    /// The cards the card links to, before and after the write, and the
    /// sources of `incoming`. A card missing here does not exist in the
    /// project.
    pub ends: Vec<LinkEnd>,
    /// The stored edges reachable from the targets of the links the write
    /// adds (the targets after the write, not the stored ones).
    pub reachable: Vec<Edge>,
    /// The stored edges that point at the card.
    pub incoming: Vec<Edge>,
}

impl LinkGraph {
    fn end(&self, id: i64) -> Option<&LinkEnd> {
        self.ends.iter().find(|e| e.id == id)
    }
}

/// A card named in a refusal or a read view, with its state and the kind of
/// the link that ties it in. The API shows it as `{ref, state, kind}`, with
/// the card's code as `ref`, and leaves out a `kind` of `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedCard {
    pub card: i64,
    pub state: String,
    pub kind: Option<LinkKind>,
}

/// A card that waits on another one, and how.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Blocked {
    pub card: i64,
    pub kind: LinkKind,
}

/// The card's links in stored order. Items that do not parse are skipped;
/// the schema refuses them on write.
pub fn links_of(card: &Card) -> Vec<Link> {
    items_of(card.live("links"))
}

fn items_of(value: Option<&Value>) -> Vec<Link> {
    raw_items(value).iter().filter_map(parse_item).collect()
}

fn raw_items(value: Option<&Value>) -> &[Value] {
    value
        .and_then(|v| v.get("items"))
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn parse_item(item: &Value) -> Option<Link> {
    Some(Link {
        to: item.get("to")?.as_i64()?,
        kind: LinkKind::parse(item.get("kind")?.as_str()?)?,
    })
}

/// The finish links that are not satisfied yet, in link order. Targets not in
/// `ends` are left out.
pub fn gates_open(links: &[Link], ends: &[LinkEnd]) -> Vec<LinkedCard> {
    links
        .iter()
        .filter(|l| l.kind == LinkKind::Finish)
        .filter_map(|l| ends.iter().find(|e| e.id == l.to))
        .filter(|e| !e.target().satisfies_gate())
        .map(|e| e.linked(LinkKind::Finish))
        .collect()
}

/// The visible, unfinished cards that wait on `this`, in the order of
/// `incoming`: through a start link until `this` is closed, through a finish
/// link until it satisfies the gate. These are the cards that keep an
/// unfinished `this` from being archived. Sources not in `sources` are left
/// out.
pub fn blocks(this: &LinkEnd, incoming: &[Edge], sources: &[LinkEnd]) -> Vec<Blocked> {
    incoming
        .iter()
        .filter(|e| e.to == this.id)
        .filter(|e| match e.kind {
            LinkKind::Start => !this.closed(),
            LinkKind::Finish => !this.target().satisfies_gate(),
        })
        .filter(|e| {
            sources
                .iter()
                .any(|s| s.id == e.from && s.visible_unfinished())
        })
        .map(|e| Blocked {
            card: e.from,
            kind: e.kind,
        })
        .collect()
}

/// The links module.
pub(super) struct Links;

impl CardModule for Links {
    fn name(&self) -> &'static str {
        "links"
    }
    fn schema(&self) -> Option<&ModuleSchema> {
        Some(&LINKS)
    }
    fn index_paths(&self) -> &'static [&'static str] {
        &["links.start", "links.finish"]
    }
    fn reads(&self, op: Operation) -> Vec<ReadSpec> {
        use ReadSpec::{LinkReachable, LinkSources, LinkTargets};
        match op {
            Operation::Create | Operation::Links => vec![LinkTargets, LinkReachable],
            Operation::Content => vec![LinkTargets, LinkReachable, LinkSources],
            Operation::ChangeType | Operation::Unmerge | Operation::Status => {
                vec![LinkTargets, LinkSources]
            }
            Operation::Unarchive => vec![LinkTargets],
            Operation::Archive => vec![LinkSources],
            Operation::Merge => vec![],
        }
    }
    fn validate(&self, ctx: &WriteContext<'_>) -> Result<(), Reject> {
        // Every write path goes through the schema; a draft built some other
        // way must not slip items past the rules below.
        if let Some(i) = raw_items(ctx.card.live("links"))
            .iter()
            .position(|item| parse_item(item).is_none())
        {
            return Err(reject("field_invalid").with_detail(format!("/fields/links/items/{i}")));
        }
        match ctx.links {
            Some(graph) => check(ctx, graph),
            // The registry refuses a missing graph for every operation that
            // asks for one; the others cannot break a link rule.
            None => Ok(()),
        }
    }
    fn index_rows(&self, value: &Value) -> Vec<IndexRow> {
        let mut rows: Vec<IndexRow> = Vec::new();
        for l in items_of(Some(value)) {
            let row = IndexRow {
                path: format!("links.{}", l.kind.as_str()),
                value: Value::from(l.to),
            };
            if !rows.contains(&row) {
                rows.push(row);
            }
        }
        rows
    }
}

fn reject(code: &'static str) -> Reject {
    Reject::new("links", code)
}

/// The link rules on the card about to be committed.
fn check(ctx: &WriteContext<'_>, graph: &LinkGraph) -> Result<(), Reject> {
    let card = ctx.card;
    let old = links_of(ctx.stored);
    let new = links_of(card);
    let added: Vec<(usize, Link)> = new
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, l)| !old.contains(l))
        .collect();

    // Targets exist in the project and are not the card itself.
    for (i, link) in &added {
        if link.to == card.id || graph.end(link.to).is_none() {
            return Err(reject("field_invalid").with_detail(format!("/fields/links/items/{i}/to")));
        }
    }
    // The whole list is checked when the write changes it.
    let mut seen = BTreeSet::new();
    if new != old && !new.iter().all(|l| seen.insert((l.to, l.kind))) {
        return Err(reject("conflict").with_detail("link_exists"));
    }

    // A new link never points at an archived card.
    let ends = |links: &[Link]| -> Vec<(LinkKind, &LinkEnd)> {
        links
            .iter()
            .filter_map(|l| graph.end(l.to).map(|e| (l.kind, e)))
            .collect()
    };
    let added_links: Vec<Link> = added.iter().map(|(_, l)| *l).collect();
    let to_archived: Vec<LinkedCard> = ends(&added_links)
        .into_iter()
        .filter(|(_, e)| e.archived)
        .map(|(kind, e)| e.linked(kind))
        .collect();
    if !to_archived.is_empty() {
        return Err(reject("card_archived").with_cards(to_archived));
    }

    if !added.is_empty() {
        let targets: Vec<i64> = added_links.iter().map(|l| l.to).collect();
        if let Some(path) = find_cycle(card.id, &targets, &graph.reachable) {
            return Err(reject("link_cycle").with_path(path));
        }
    }

    check_finish_targets(ctx, graph, &new, &added_links)?;

    // A card that becomes visible and unfinished cannot wait on an archived
    // card that is not closed.
    let (before, after) = (
        Status::of(ctx.stored_workflow, ctx.stored),
        Status::of(ctx.workflow, card),
    );
    if after.visible_unfinished() && !before.visible_unfinished() {
        let stuck: Vec<LinkedCard> = ends(&new)
            .into_iter()
            .filter(|(_, e)| e.archived && !e.closed())
            .map(|(kind, e)| e.linked(kind))
            .collect();
        if !stuck.is_empty() {
            return Err(reject("card_archived").with_cards(stuck));
        }
    }

    // A card that becomes archived and unfinished cannot leave visible,
    // unfinished cards waiting on it.
    if after.dormant() && !before.dormant() {
        let waiting: Vec<LinkedCard> = graph
            .incoming
            .iter()
            .filter(|e| e.to == card.id)
            .filter_map(|e| graph.end(e.from).map(|s| (e.kind, s)))
            .filter(|(_, s)| s.visible_unfinished())
            .map(|(kind, s)| s.linked(kind))
            .collect();
        if !waiting.is_empty() {
            return Err(reject("still_depended").with_cards(waiting));
        }
    }
    Ok(())
}

/// New finish links, and on a type change every finish link out and in,
/// must fit the source type's `finish_targets`.
fn check_finish_targets(
    ctx: &WriteContext<'_>,
    graph: &LinkGraph,
    new: &[Link],
    added: &[Link],
) -> Result<(), Reject> {
    let ty = &ctx.new.type_name;
    let changed = *ty != ctx.old.type_name;
    let fits = |allowed: Option<&Vec<String>>, target: Option<&String>| match allowed {
        None => true,
        Some(list) => target.is_some_and(|t| list.contains(t)),
    };
    let allowed = ty
        .as_deref()
        .and_then(|t| ctx.types.get(t))
        .and_then(|d| d.finish_targets.as_ref());

    let out: Vec<Link> = if changed {
        new.to_vec()
    } else {
        added.to_vec()
    };
    let mut bad: Vec<LinkedCard> = out
        .iter()
        .filter(|l| l.kind == LinkKind::Finish)
        .filter_map(|l| graph.end(l.to))
        .filter(|e| !fits(allowed, e.type_name.as_ref()))
        .map(|e| e.linked(LinkKind::Finish))
        .collect();
    if changed {
        bad.extend(
            graph
                .incoming
                .iter()
                .filter(|e| e.to == ctx.card.id && e.kind == LinkKind::Finish)
                .filter_map(|e| graph.end(e.from))
                .filter(|s| !fits(s.finish_targets.as_ref(), ty.as_ref()))
                .map(|s| s.linked(LinkKind::Finish)),
        );
    }
    if bad.is_empty() {
        Ok(())
    } else {
        Err(reject("link_target_invalid").with_cards(bad))
    }
}

/// The shortest way from `me` through one of `targets` back to `me`, over
/// `reachable`. The card's own stored edges are left out: the search starts
/// at the new targets and stops when it gets back to `me`. The path starts
/// and ends with `me`.
fn find_cycle(me: i64, targets: &[i64], reachable: &[Edge]) -> Option<Vec<i64>> {
    let mut next: BTreeMap<i64, BTreeSet<i64>> = BTreeMap::new();
    for e in reachable.iter().filter(|e| e.from != me) {
        next.entry(e.from).or_default().insert(e.to);
    }

    let mut parent: BTreeMap<i64, i64> = BTreeMap::new();
    let mut queue: VecDeque<i64> = VecDeque::new();
    for &t in targets.iter().collect::<BTreeSet<_>>() {
        parent.insert(t, me);
        queue.push_back(t);
    }
    while let Some(at) = queue.pop_front() {
        for &to in next.get(&at).into_iter().flatten() {
            if to == me {
                let mut path = vec![me, at];
                let mut cur = at;
                while let Some(&p) = parent.get(&cur) {
                    path.push(p);
                    cur = p;
                    if p == me {
                        break;
                    }
                }
                path.reverse();
                return Some(path);
            }
            if let std::collections::btree_map::Entry::Vacant(slot) = parent.entry(to) {
                slot.insert(at);
                queue.push_back(to);
            }
        }
    }
    None
}

/// The marks of a card that the archive rules look at. A state outside the
/// workflow counts as unfinished.
struct Status {
    done: bool,
    archived: bool,
    merged: bool,
}

impl Status {
    fn of(workflow: &Workflow, card: &Card) -> Status {
        let class = CardHead::of(card).state.and_then(|s| workflow.class_of(&s));
        let set = |field: &str| {
            card.live("lifecycle")
                .and_then(|v| v.get(field))
                .is_some_and(|v| !v.is_null())
        };
        Status {
            done: class == Some(StateClass::Done),
            archived: set("archived_at"),
            merged: set("merged_into"),
        }
    }

    fn visible_unfinished(&self) -> bool {
        !self.archived && !self.merged && !self.done
    }

    /// Archived and not closed.
    fn dormant(&self) -> bool {
        self.archived && !self.merged && !self.done
    }
}
