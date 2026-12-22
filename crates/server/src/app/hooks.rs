//! What the card modules' write hooks get from the server besides the card.

use crate::store::{CardRef, Change, Scope, Snapshot, WriteRequest};
use cardplan_core::module::{
    Caller, Group, InboxItem, InboxKind, Operation, PlanDecision, ReadSpec, Registry, Writer,
};

/// The caller as the write's events name it.
pub(super) fn writer_of<'a>(snapshot: &'a Snapshot, request: &'a WriteRequest) -> Writer<'a> {
    let auth = &snapshot.base.auth;
    Writer {
        caller: match auth.scope {
            Scope::Session => Caller::Session,
            Scope::Owner | Scope::Web => Caller::Owner,
        },
        actor: &request.identity.actor,
        now: &auth.now,
        write_id: &request.write_id,
    }
}

/// Whether a module reads the plan's decisions on one of `ops`.
pub(super) fn reads_decisions(registry: &Registry, ops: &[Operation]) -> bool {
    ops.iter()
        .any(|op| registry.reads(*op).contains(&ReadSpec::PlanDecisions))
}

/// The plan's decisions that are neither superseded nor reopened, when the write read
/// them.
pub(super) fn decisions_of(snapshot: &Snapshot) -> Option<Vec<PlanDecision>> {
    let current = snapshot
        .plan_decisions
        .as_ref()?
        .iter()
        .filter(|d| !d.reopened && d.superseded_by.is_none())
        .map(|d| PlanDecision {
            id: d.id,
            ord: d.ord,
            title: d.title.clone(),
            body: d.body.clone(),
            card: d.card,
        })
        .collect();
    Some(current)
}

/// Whether a module reads groups on one of `ops`.
pub(super) fn reads_groups(registry: &Registry, ops: &[Operation]) -> bool {
    ops.iter()
        .flat_map(|op| registry.reads(*op))
        .any(|spec| matches!(spec, ReadSpec::Groups { .. }))
}

/// The groups open to the route's project, when the write read them.
pub(super) fn groups_of(snapshot: &Snapshot) -> Option<Vec<Group>> {
    // Read together with the groups, so it tells no groups from groups not read.
    snapshot.next_group_id?;
    let project = snapshot.base.auth.project_id;
    let open = snapshot
        .groups
        .iter()
        .filter(|g| g.projects.iter().any(|(id, _)| Some(*id) == project))
        .map(|g| Group {
            dimension: g.dimension.clone(),
            key: g.key.clone(),
            closed: g.closed_at.is_some(),
        })
        .collect();
    Some(open)
}

/// Adds the inbox items a write of `card` makes to `changes`, whose last event is that
/// write's.
pub(super) fn add_inbox(changes: &mut Vec<Change>, card: CardRef, items: Vec<InboxItem>) {
    if items.is_empty() {
        return;
    }
    let events = changes.iter().filter(|c| matches!(c, Change::Event(_)));
    let event = events.count().saturating_sub(1);
    for (seq, (kind, text)) in (0..).zip(items) {
        let kind = match kind {
            InboxKind::Todo => "todo",
            InboxKind::Ask => "ask",
        };
        changes.push(Change::Inbox {
            event,
            card,
            seq,
            kind: kind.into(),
            text,
        });
    }
}
