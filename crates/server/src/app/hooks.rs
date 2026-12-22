//! What the card modules' write hooks get from the server besides the card.

use crate::store::{Scope, Snapshot, WriteRequest};
use cardplan_core::module::{
    Caller, CardHead, Operation, PlanDecision, ReadSpec, Registry, Writer,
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
pub(super) fn reads_decisions(registry: &Registry, ops: &[Operation], head: &CardHead) -> bool {
    ops.iter()
        .any(|op| registry.reads(*op, head).contains(&ReadSpec::PlanDecisions))
}

/// The plan's decisions that are neither superseded nor reopened, when the write read
/// them.
pub(super) fn decisions_of(snapshot: &Snapshot) -> Option<Vec<PlanDecision>> {
    // The store reads this id with the decisions, or alone for a plan that has none yet.
    snapshot.next_decision_id?;
    let current = snapshot
        .plan_decisions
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
