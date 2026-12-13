//! The overview page `/`: every active plan with its counts and progress, the cards
//! that can start split by who takes them, the open inbox count and the latest events.

use crate::api::Store;
use crate::app::board;
use crate::app::inbox;
use crate::app::project;
use crate::app::stats::{self, Stats};
use crate::app::token::Caller;
use crate::app::write::App;
use crate::store::{ProjectSchemas, ReadStore, RecentEvent, StoreError};
use askama::Template;
use serde_json::Value;
use std::collections::HashMap;

/// How many events the overview lists.
pub const RECENT_EVENTS: i64 = 20;

#[derive(Template)]
#[template(path = "overview.html")]
pub struct Overview {
    plans: Vec<PlanLine>,
    /// Cards that can start and go to the owner: types without `pr_on_review`, or of a
    /// type the stored settings leave unknown.
    you: Vec<NextCard>,
    /// Cards that can start and can go to a session: types with `pr_on_review`.
    agent: Vec<NextCard>,
    inbox: usize,
    events: Vec<RecentEvent>,
}

/// One active plan.
struct PlanLine {
    project: String,
    slug: String,
    title: String,
    /// `None` when its project's schemas could not be read (logged).
    stats: Option<Counts>,
}

/// A plan's counts as the plan listing gives them, and its progress.
struct Counts {
    open: u64,
    ready: u64,
    to_decide: u64,
    wait: u64,
    doing: u64,
    later: u64,
    closed: u64,
    done: u64,
    merged: u64,
    /// Every card counted, unknown ones included.
    total: u64,
    /// Percent of `total` closed, and in progress.
    closed_pct: u64,
    doing_pct: u64,
}

impl From<Stats> for Counts {
    fn from(s: Stats) -> Self {
        let open = s.ready + s.to_decide + s.wait;
        let closed = s.done + s.merged;
        let total = open + s.doing + s.later + closed + s.unknown;
        let pct = |n: u64| (n * 100).checked_div(total).unwrap_or(0);
        Self {
            open,
            ready: s.ready,
            to_decide: s.to_decide,
            wait: s.wait,
            doing: s.doing,
            later: s.later,
            closed,
            done: s.done,
            merged: s.merged,
            total,
            closed_pct: pct(closed),
            doing_pct: pct(s.doing),
        }
    }
}

/// A card that can start.
struct NextCard {
    project: String,
    code: String,
    title: String,
    plan: String,
    /// A decision card: shown as waiting on a decision.
    decide: bool,
}

/// The overview as the owner sees it, from one read of the store.
pub async fn overview<S: Store>(app: &App<S>) -> Result<Overview, StoreError> {
    let read = app.store().read().await?;
    let owner = Caller::web_owner();
    // Owners reach every project, so the listing is never refused.
    let rows = project::plans(&read, &owner, None)
        .await?
        .unwrap_or_default();
    let mut sets: HashMap<String, Option<ProjectSchemas>> = HashMap::new();
    let mut plans = Vec::new();
    for row in rows.into_iter().filter(|p| p.status == "active") {
        if !sets.contains_key(&row.project) {
            let set = read.schemas(&row.project).await?;
            sets.insert(row.project.clone(), set);
        }
        let stats = match &sets[&row.project] {
            Some(set) => Some(stats::stats(&read, set, row.id).await?.into()),
            None => {
                eprintln!(
                    "cardplan-server: plan {} shown without stats: its project has no schemas",
                    row.id
                );
                None
            }
        };
        plans.push(PlanLine {
            project: row.project,
            slug: row.slug,
            title: row.title,
            stats,
        });
    }
    let next = board::next(&read, &owner, None, None).await?;
    let (mut you, mut agent) = (Vec::new(), Vec::new());
    for card in next["cards"].as_array().into_iter().flatten() {
        let text = |key: &str| card[key].as_str().unwrap_or_default().to_owned();
        let line = NextCard {
            project: text("ref").split('/').next().unwrap_or_default().to_owned(),
            code: text("code"),
            title: text("title"),
            plan: text("plan"),
            decide: card["decide"] == Value::Bool(true),
        };
        if card["who"] == "agent" {
            agent.push(line);
        } else {
            you.push(line);
        }
    }
    let inbox = inbox::list(&read, &owner).await?["items"]
        .as_array()
        .map_or(0, Vec::len);
    let events = read.recent_events(RECENT_EVENTS).await?;
    Ok(Overview {
        plans,
        you,
        agent,
        inbox,
        events,
    })
}
