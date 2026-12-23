//! The overview page `/`: each active plan with the plan listing's counts and a progress
//! bar, the cards that can start split by who takes them, the open inbox count and the
//! 20 latest events.

mod common;

use axum::http::StatusCode;
use cardplan_server::store::AdminStore;
use common::web::{access, owner_get, web_server};
use common::{Server, follow};
use serde_json::Value;
use sqlx::AssertSqlSafe;

fn card(id: i64, code: &str, plan: i64, kind: &str, state: &str, extra: &str) -> String {
    format!(
        r#"({id}, 'Title {code}', json_patch('{{"code": {{"_v": 1, "value": "{code}"}}, "plan": {{"_v": 1, "project_id": 1, "plan_id": {plan}}},
             "type": {{"_v": 1, "name": "{kind}"}}, "workflow": {{"_v": 1, "state": "{state}"}},
             "lifecycle": {{"_v": 1}}, "links": {{"_v": 1, "items": []}},
             "audit": {{"updated_at": "2026-12-10T08:00:00.000Z"}}}}', '{extra}'))"#
    )
}

/// In p1: A1 and A4 (code) and O1 (op) and D1 (decide) are ready, A2 waits on A1, A3 is
/// in review, A5 is merged, A6 is done, A7 is deferred and A9 is ready but archived. In
/// p2: B1 is ready. Plan p3 is archived and holds C1. Inbox: two open items and one
/// handled. Events: 25 of them, the last one on A3.
async fn setup() -> Server {
    let s = web_server(Some(access())).await;
    let rows = [
        card(
            3,
            "A2",
            1,
            "code",
            "todo",
            r#"{"links": {"items": [{"to": 1, "kind": "start"}]}}"#,
        ),
        card(4, "A3", 1, "code", "review", "{}"),
        card(5, "A4", 1, "code", "todo", "{}"),
        card(6, "O1", 1, "op", "todo", "{}"),
        card(7, "D1", 1, "decide", "todo", "{}"),
        card(
            8,
            "A5",
            1,
            "code",
            "done",
            r#"{"lifecycle": {"merged_into": 1}}"#,
        ),
        card(9, "A6", 1, "code", "done", "{}"),
        card(10, "A7", 1, "code", "deferred", "{}"),
        card(
            11,
            "A9",
            1,
            "code",
            "todo",
            r#"{"lifecycle": {"archived_at": "2026-12-11T00:00:00.000Z"}}"#,
        ),
        card(12, "C1", 4, "code", "todo", "{}"),
    ];
    follow(&s, 1, "code", "deferrable-pr").await;
    follow(&s, 1, "decide", "deferrable-decide").await;
    let mut sql = vec![
        r#"UPDATE schema_def SET body = '{"types": {
             "code": {"schemas": ["extra"], "handled_by": "session"},
             "op": {"schemas": []},
             "decide": {"schemas": []}}}'
           WHERE name = 'type'"#
            .to_owned(),
        "UPDATE plan SET workflow_id = 2 WHERE id = 1".to_owned(),
        "INSERT INTO plan (id, project_id, slug, title, workflow_id, status, created_at, updated_at)
           VALUES (4, 1, 'p3', 'P3 <archived>', 1, 'archived', 't', 't')"
            .to_owned(),
        format!(
            "INSERT INTO card (id, title, fields) VALUES {}",
            rows.join(", ")
        ),
    ];
    let mut events = Vec::new();
    for id in 1..=25 {
        events.push(format!(
            "({id}, 'w{id}', 0, 'status', 1, 1, 1, 'todo', 'doing', 'sess', 'api', '2026-12-11T01:{id:02}:00.000Z')"
        ));
    }
    sql.push(format!(
        "INSERT INTO event (id, write_id, seq, kind, project_id, plan_id, card_id, from_state,
                            to_state, actor, via, created_at) VALUES {}",
        events.join(", ")
    ));
    sql.push(
        "UPDATE event SET card_id = 4, from_state = 'doing', to_state = 'review',
                          note = 'PR <b>open</b>' WHERE id = 25"
            .to_owned(),
    );
    sql.push(
        "INSERT INTO inbox_item (id, card_id, event_id, seq, kind, text, created_at, handled_at)
           VALUES (1, 1, 1, 0, 'todo', 'check', '2026-12-11T01:00:00.000Z', NULL),
                  (2, 1, 1, 1, 'ask', 'which?', '2026-12-11T01:00:00.000Z', NULL),
                  (3, 1, 1, 2, 'todo', 'done', '2026-12-11T01:00:00.000Z', '2026-12-11T02:00:00.000Z'),
                  (4, 12, 1, 3, 'todo', 'archived plan', '2026-12-11T01:00:00.000Z', NULL)"
            .to_owned(),
    );
    for statement in sql {
        sqlx::query(AssertSqlSafe(statement.clone()))
            .execute(s.store.pool())
            .await
            .unwrap_or_else(|e| panic!("{e}: {statement}"));
    }
    s.store.rebuild_index(&|_| vec![]).await.unwrap();
    s
}

/// The part of `html` from the element marked `attr="value"` to the next element marked
/// with the same attribute (or the end).
fn block<'a>(html: &'a str, attr: &str, value: &str) -> &'a str {
    let start = html
        .find(&format!(r#"{attr}="{value}""#))
        .unwrap_or_else(|| panic!("no {attr}={value} in {html}"));
    let rest = &html[start + 1..];
    let end = rest
        .find(&format!(r#"{attr}=""#))
        .map_or(html.len(), |e| start + 1 + e);
    &html[start..end]
}

/// The number shown for stat `key` in `html`: the digits after `data-stat="key"`.
fn stat(html: &str, key: &str) -> u64 {
    let at = html
        .find(&format!(r#"data-stat="{key}""#))
        .unwrap_or_else(|| panic!("no stat {key} in {html}"));
    let digits: String = html[at..]
        .split('>')
        .skip(1)
        .flat_map(|part| part.split('<').next())
        .find(|t| !t.trim().is_empty())
        .unwrap()
        .chars()
        .filter(char::is_ascii_digit)
        .collect();
    digits.parse().unwrap()
}

/// The values of attribute `attr` in `html`, in order.
fn all<'a>(html: &'a str, attr: &str) -> Vec<&'a str> {
    html.match_indices(&format!(r#"{attr}=""#))
        .map(|(at, m)| {
            let rest = &html[at + m.len()..];
            &rest[..rest.find('"').unwrap()]
        })
        .collect()
}

#[tokio::test]
async fn each_active_plan_shows_the_plan_listing_s_counts() {
    let s = setup().await;
    let page = owner_get(&s.router, "/").await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert!(page.content_type.starts_with("text/html"));
    let (_, listing) = s.get("/api/v1/plans", &s.owner.clone()).await;
    let plans: Vec<&Value> = listing["plans"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["status"] == "active")
        .collect();
    assert_eq!(
        all(&page.body, "data-plan"),
        ["demo/p1", "demo/p2", "other/x"]
    );
    for plan in plans {
        let name = format!(
            "{}/{}",
            plan["project"].as_str().unwrap(),
            plan["slug"].as_str().unwrap()
        );
        let html = block(&page.body, "data-plan", &name);
        for key in [
            "open",
            "ready",
            "to_decide",
            "wait",
            "doing",
            "later",
            "closed",
            "done",
            "merged",
        ] {
            assert_eq!(
                stat(html, key),
                plan["stats"][key].as_u64().unwrap(),
                "{name} {key}: {html}"
            );
        }
    }
    // p1: A1, A4, O1 ready, D1 to decide, A2 waiting, A3 doing, A7 later, A6 done, A5
    // merged; the archived A9 counts nowhere.
    let p1 = block(&page.body, "data-plan", "demo/p1");
    assert_eq!(
        [
            stat(p1, "open"),
            stat(p1, "ready"),
            stat(p1, "to_decide"),
            stat(p1, "wait")
        ],
        [5, 3, 1, 1]
    );
    assert_eq!(
        [stat(p1, "closed"), stat(p1, "done"), stat(p1, "merged")],
        [2, 1, 1]
    );
    assert!(p1.contains(r#"href="/plans/demo/p1""#), "{p1}");
    // The progress bar's share of closed cards: 2 of 9.
    assert!(
        p1.contains(r#"aria-valuenow="2""#) && p1.contains(r#"aria-valuemax="9""#),
        "{p1}"
    );
    assert!(!page.body.contains("P3"), "archived plans are left out");
    assert!(
        !p1.contains(r#"data-stat="unknown""#),
        "shown only when some are unknown"
    );
}

#[tokio::test]
async fn next_is_split_by_who_takes_the_card() {
    let s = setup().await;
    let page = owner_get(&s.router, "/").await;
    let you = block(&page.body, "data-who", "you");
    let agent = block(&page.body, "data-who", "agent");
    assert_eq!(all(you, "data-card"), ["demo/O1", "demo/D1"], "{you}");
    assert_eq!(
        all(agent, "data-card"),
        ["demo/A1", "demo/A4", "demo/B1"],
        "{agent}"
    );
    assert!(agent.contains(r#"href="/cards/demo/A1""#), "{agent}");
    assert!(you.contains("待決定"), "a decision card says so: {you}");
}

#[tokio::test]
async fn the_inbox_count_and_the_latest_twenty_events_show() {
    let s = setup().await;
    let page = owner_get(&s.router, "/").await;
    assert_eq!(all(&page.body, "data-inbox-count"), ["2"]);
    let ids = all(&page.body, "data-event");
    let expected: Vec<String> = (6..=25).rev().map(|i| i.to_string()).collect();
    assert_eq!(ids, expected);
    let last = block(&page.body, "data-event", "25");
    assert!(last.contains("demo/A3"), "{last}");
    assert!(
        last.contains("open") && !last.contains("<b>"),
        "notes are escaped: {last}"
    );
}

#[tokio::test]
async fn an_empty_database_shows_an_empty_overview() {
    let s = web_server(Some(access())).await;
    sqlx::query("DELETE FROM card")
        .execute(s.store.pool())
        .await
        .unwrap();
    let page = owner_get(&s.router, "/").await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert_eq!(all(&page.body, "data-inbox-count"), ["0"]);
    assert!(all(&page.body, "data-event").is_empty());
    assert!(all(&page.body, "data-card").is_empty());
    // Plans without cards show no progress bar.
    assert!(!page.body.contains("progressbar"), "{}", page.body);
}

#[tokio::test]
async fn the_page_fits_phones_and_tablets() {
    let s = setup().await;
    let page = owner_get(&s.router, "/").await;
    assert!(page.body.starts_with("<!DOCTYPE html>"));
    assert!(page.body.contains(r#"<html lang="zh-Hant">"#));
    assert!(
        page.body
            .contains(r#"name="viewport" content="width=device-width, initial-scale=1""#)
    );
    assert!(page.body.contains(r#"href="/static/app.css""#));
}

#[tokio::test]
async fn cards_of_unknown_readiness_are_shown_and_counted_in_the_bar() {
    let s = setup().await;
    let row = card(13, "B9", 2, "code", "bogus", "{}");
    sqlx::query(AssertSqlSafe(format!(
        "INSERT INTO card (id, title, fields) VALUES {row}"
    )))
    .execute(s.store.pool())
    .await
    .unwrap();
    let page = owner_get(&s.router, "/").await;
    let p2 = block(&page.body, "data-plan", "demo/p2");
    assert_eq!(stat(p2, "unknown"), 1, "{p2}");
    // B1 ready and B9 unknown.
    assert!(p2.contains(r#"aria-valuemax="2""#), "{p2}");
}
