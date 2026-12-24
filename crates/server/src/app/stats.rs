//! A plan's statistics: how many of its cards are in each readiness, the counts the
//! plan listing and the plan read share.

use super::card::{bad_card, card_json, merged, targets};
use super::project::plan_json;
use crate::store::{CardHead, PlanRow, ReadStore, StoreError};
use cardplan_core::readiness::Readiness;
use serde_json::{Value, json};

/// The counts of one plan's cards. Archived cards are not counted.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Not started, every start dependency closed, and not a decision card.
    pub ready: u64,
    /// Ready cards that record a decision when done; not in `ready`.
    pub to_decide: u64,
    /// Not started, waiting on start dependencies.
    pub wait: u64,
    /// In the active class.
    pub doing: u64,
    /// In the parked class.
    pub later: u64,
    /// In the done class and not merged.
    pub done: u64,
    /// Merged into another card.
    pub merged: u64,
    /// Cards whose readiness the stored data leaves unknown (logged).
    pub unknown: u64,
}

impl Stats {
    /// Counts one card that is not archived, whose readiness is `ready` (`None` when the
    /// stored data leaves it unknown).
    pub(super) fn add(&mut self, head: &CardHead, ready: Option<&Readiness>) {
        let slot = match ready {
            None => &mut self.unknown,
            Some(Readiness::Closed) if merged(head) => &mut self.merged,
            Some(Readiness::Closed) => &mut self.done,
            Some(Readiness::Doing) => &mut self.doing,
            Some(Readiness::Later) => &mut self.later,
            Some(Readiness::Wait(_)) => &mut self.wait,
            Some(Readiness::Ready) if head.decides => &mut self.to_decide,
            Some(Readiness::Ready) => &mut self.ready,
        };
        *slot += 1;
    }

    /// Cards not started: ready + to decide + waiting.
    pub fn open(&self) -> u64 {
        self.ready + self.to_decide + self.wait
    }

    /// Closed cards: done + merged.
    pub fn closed(&self) -> u64 {
        self.done + self.merged
    }

    /// The counts as clients see them: `open` is [`Self::open`], `closed`
    /// [`Self::closed`].
    pub fn json(&self) -> Value {
        json!({
            "open": self.open(),
            "ready": self.ready,
            "to_decide": self.to_decide,
            "wait": self.wait,
            "doing": self.doing,
            "later": self.later,
            "closed": self.closed(),
            "done": self.done,
            "merged": self.merged,
            "unknown": self.unknown,
        })
    }
}

/// The statistics of plan `plan_id`.
pub async fn stats<S: ReadStore>(store: &S, plan_id: i64) -> Result<Stats, StoreError> {
    let heads = store.plan_cards(plan_id, None, None, &[]).await?;
    let others = targets(store, &heads, None).await?;
    let mut out = Stats::default();
    for head in heads.iter().filter(|h| !h.archived) {
        // A merged card whose stored data leaves its readiness unknown counts as unknown,
        // as the listing shows it.
        let ready = match card_json(head, &others, None, false, None) {
            // `card_json` logs a readiness it cannot tell.
            Ok((ready, _)) => ready,
            Err(e) => {
                bad_card(head, &e);
                None
            }
        };
        out.add(head, ready.as_ref());
    }
    Ok(out)
}

/// The plans of `rows` as the plan listing gives them: each plan with its statistics.
pub async fn with_stats<S: ReadStore>(
    store: &S,
    rows: &[PlanRow],
) -> Result<Vec<Value>, StoreError> {
    Ok(plan_stats(store, rows)
        .await?
        .into_iter()
        .zip(rows)
        .map(|(stats, row)| {
            let mut plan = plan_json(row);
            plan["stats"] = stats.json();
            plan
        })
        .collect())
}

/// The statistics of each plan of `rows`, in order.
pub async fn plan_stats<S: ReadStore>(
    store: &S,
    rows: &[PlanRow],
) -> Result<Vec<Stats>, StoreError> {
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(stats(store, row.id).await?);
    }
    Ok(out)
}
