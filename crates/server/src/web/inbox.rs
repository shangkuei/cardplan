//! The inbox page `/inbox`: what sessions left for the owner in every active plan.

use super::overview::shown_time;
use crate::api::Store;
use crate::app::write::App;
use crate::store::{InboxRow, ReadStore, StoreError};
use askama::Template;
use std::collections::HashMap;

#[derive(Template)]
#[template(path = "inbox.html")]
pub struct Inbox {
    /// Items that ask for an answer, and for work.
    asks: usize,
    todos: usize,
    items: Vec<Item>,
}

struct Item {
    row: InboxRow,
    ask: bool,
    plan_title: String,
    pr_url: Option<String>,
    when: String,
}

/// The items not handled yet, newest first, from one read of the store.
pub async fn inbox<S: Store>(app: &App<S>) -> Result<Inbox, StoreError> {
    let read = app.store().read().await?;
    let projects = read.projects().await?.into_iter();
    let repos: HashMap<String, String> = projects.filter_map(|p| Some((p.slug, p.repo?))).collect();
    let plans = read.plans(None).await?.into_iter();
    let titles: HashMap<_, _> = plans.map(|p| ((p.project, p.slug), p.title)).collect();
    let rows = read.inbox().await?.into_iter();
    let items: Vec<Item> = rows
        .map(|row| {
            let pull = |pr| {
                let repo = repos.get(&row.project)?;
                Some(format!("https://github.com/{repo}/pull/{pr}"))
            };
            let title = titles.get(&(row.project.clone(), row.plan.clone()));
            Item {
                ask: row.kind == "ask",
                plan_title: title.unwrap_or(&row.plan).clone(),
                pr_url: row.pr.and_then(pull),
                when: shown_time(&row.created_at),
                row,
            }
        })
        .collect();
    let asks = items.iter().filter(|i| i.ask).count();
    Ok(Inbox {
        asks,
        todos: items.len() - asks,
        items,
    })
}
