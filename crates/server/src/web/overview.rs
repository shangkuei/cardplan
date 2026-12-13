//! The overview page `/`: every active plan with its counts and progress, the cards
//! that can start split by who takes them, the open inbox count and the latest events.

use crate::api::Store;
use crate::app::board;
use crate::app::inbox;
use crate::app::project;
use crate::app::stats::{self, Stats};
use crate::app::token::Caller;
use crate::app::write::App;
use crate::store::{PlanRow, ReadStore, RecentEvent, StoreError};
use askama::Template;
use serde_json::Value;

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
    events: Vec<EventLine>,
}

/// An event with its time as people read it.
struct EventLine {
    event: RecentEvent,
    /// `YYYY-MM-DD HH:MM UTC`.
    when: String,
}

/// A stored time (`2026-12-11T06:06:04.123Z`) to the minute, marked UTC; anything else
/// as stored.
fn shown_time(at: &str) -> String {
    match (at.get(..10), at.get(10..11), at.get(11..16)) {
        (Some(day), Some("T"), Some(minute)) if at.ends_with('Z') => {
            format!("{day} {minute} UTC")
        }
        _ => at.to_owned(),
    }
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
    /// Cards whose readiness the stored data leaves unknown (logged).
    unknown: u64,
    /// Every card counted, unknown ones included.
    total: u64,
    /// Percent of `total` closed, and in progress.
    closed_pct: u64,
    doing_pct: u64,
}

impl From<Stats> for Counts {
    fn from(s: Stats) -> Self {
        let (open, closed) = (s.open(), s.closed());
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
            unknown: s.unknown,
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
    let rows: Vec<PlanRow> = rows.into_iter().filter(|p| p.status == "active").collect();
    let counts = stats::plan_stats(&read, &rows).await?;
    let plans = rows
        .into_iter()
        .zip(counts)
        .map(|(row, stats)| PlanLine {
            project: row.project,
            slug: row.slug,
            title: row.title,
            stats: stats.map(Counts::from),
        })
        .collect();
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
    let events = read
        .recent_events(RECENT_EVENTS)
        .await?
        .into_iter()
        .map(|event| EventLine {
            when: shown_time(&event.created_at),
            event,
        })
        .collect();
    Ok(Overview {
        plans,
        you,
        agent,
        inbox,
        events,
    })
}

#[cfg(test)]
mod tests {
    use super::shown_time;

    #[test]
    fn times_show_to_the_minute_in_utc() {
        assert_eq!(
            shown_time("2026-12-11T06:06:04.123Z"),
            "2026-12-11 06:06 UTC"
        );
        assert_eq!(shown_time("t"), "t");
        assert_eq!(shown_time("2026-12-11 06:06"), "2026-12-11 06:06");
    }
}
