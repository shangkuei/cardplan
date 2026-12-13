//! A plan's statistics: how many of its cards are in each readiness, the counts the
//! plan listing and the plan read share.

use super::card::{bad_card, card_json, merged, targets};
use super::project::plan_json;
use super::status::types_of;
use crate::store::{PlanRow, ProjectSchemas, ReadStore, SchemaRow, StoreError};
use cardplan_core::module::DECISION_ON_DONE;
use cardplan_core::readiness::Readiness;
use serde_json::{Value, json};
use std::collections::HashMap;

/// The counts of one plan's cards. Archived cards are not counted.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Not started, every start dependency closed, and not a decision card.
    pub ready: u64,
    /// Ready cards whose type records a decision when done; not in `ready`.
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

/// The statistics of plan `plan_id`, whose project's schemas are `set`.
pub async fn stats<S: ReadStore>(
    store: &S,
    set: &ProjectSchemas,
    plan_id: i64,
) -> Result<Stats, StoreError> {
    let heads = store.plan_cards(plan_id, None, None, &[]).await?;
    let others = targets(store, &heads).await?;
    let rows: Vec<&SchemaRow> = set.rows.iter().collect();
    // Bad type settings leave which cards are decisions unknown; they count as ready.
    let types = types_of(&rows, Some(plan_id))
        .inspect_err(|m| {
            eprintln!("cardplan-server: plan {plan_id} counted without its type settings: {m}");
        })
        .ok();
    let mut out = Stats::default();
    for head in heads.iter().filter(|h| !h.archived) {
        // A merged card whose stored data leaves its readiness unknown counts as unknown,
        // as the listing shows it.
        let ready = match card_json(head, &others, None, false) {
            // `card_json` logs a readiness it cannot tell.
            Ok((ready, _)) => ready,
            Err(e) => {
                bad_card(head, &e);
                None
            }
        };
        match ready {
            None => out.unknown += 1,
            Some(Readiness::Closed) if merged(head) => out.merged += 1,
            Some(Readiness::Closed) => out.done += 1,
            Some(Readiness::Doing) => out.doing += 1,
            Some(Readiness::Later) => out.later += 1,
            Some(Readiness::Wait(_)) => out.wait += 1,
            Some(Readiness::Ready) => {
                let decides = types
                    .as_ref()
                    .and_then(|t| t.get(&head.type_name))
                    .is_some_and(|d| d.behaviours.iter().any(|b| b == DECISION_ON_DONE));
                if decides {
                    out.to_decide += 1;
                } else {
                    out.ready += 1;
                }
            }
        }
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
            plan["stats"] = stats.as_ref().map_or(Value::Null, Stats::json);
            plan
        })
        .collect())
}

/// The statistics of each plan of `rows`, in order: `None` for a plan whose project's
/// schemas are missing (logged), which is not expected in one read transaction.
pub async fn plan_stats<S: ReadStore>(
    store: &S,
    rows: &[PlanRow],
) -> Result<Vec<Option<Stats>>, StoreError> {
    let mut sets: HashMap<&str, Option<ProjectSchemas>> = HashMap::new();
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        if !sets.contains_key(row.project.as_str()) {
            sets.insert(&row.project, store.schemas(&row.project).await?);
        }
        out.push(match &sets[row.project.as_str()] {
            Some(set) => Some(stats(store, set, row.id).await?),
            None => {
                eprintln!(
                    "cardplan-server: plan {} counted without stats: its project has no schemas",
                    row.id
                );
                None
            }
        });
    }
    Ok(out)
}
