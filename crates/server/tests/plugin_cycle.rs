//! The cycle plugin on every route that writes a card: which cycles a card may enter.
#![cfg(feature = "plugin-cycle")]

mod common;

use axum::http::StatusCode;
use cardplan_server::app::plugins;
use common::{Server, server_with};
use serde_json::{Value, json};

const CARDS: &str = "/api/v1/plans/demo/p1/cards";
const APPLY: &str = "/api/v1/plans/demo/p1/apply";

async fn exec(s: &Server, sql: &'static str) {
    sqlx::query(sql).execute(s.store.pool()).await.unwrap();
}

/// The server with its default plugins and four groups: the cycles `w52` (open) and `w51`
/// (closed) and the area `ui`, all open to `demo`, and the cycle `far`, open to `other`
/// only.
async fn grouped() -> Server {
    let s = server_with(plugins::enabled()).await;
    exec(
        &s,
        "INSERT INTO card_group (id, dimension, key, title, ord, closed_at) VALUES
           (21, 'cycle', 'w51', 'Week 51', 1, '2026-12-20T10:00:00.000Z'),
           (22, 'cycle', 'w52', 'Week 52', 2, NULL),
           (23, 'cycle', 'far', 'Far', 3, NULL),
           (24, 'area', 'ui', 'UI', 1, NULL)",
    )
    .await;
    exec(
        &s,
        "INSERT INTO card_group_project (group_id, project_id) VALUES
           (21, 1), (22, 1), (22, 2), (23, 2), (24, 1)",
    )
    .await;
    s
}

/// [`grouped`], where the type `code` lists the plugin and `op` does not.
async fn planned() -> Server {
    let s = grouped().await;
    let code = json!({"schemas": ["extra"], "modules": ["cycle"]});
    let types = json!({"types": {"code": code, "op": {"schemas": []}}});
    let body = json!({"definition": types, "ifVersion": 1});
    let uri = "/api/v1/schemas/demo/type";
    let (status, answer) = s.put(uri, &s.owner, "t0", body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    s
}

async fn patch(s: &Server, key: &str, body: Value) -> (StatusCode, Value) {
    let uri = "/api/v1/cards/demo/A1";
    s.send("PATCH", uri, Some(&s.owner), Some(key), Some(body))
        .await
}

async fn post(s: &Server, key: &str, body: Value) -> (StatusCode, Value) {
    s.send("POST", CARDS, Some(&s.owner), Some(key), Some(body))
        .await
}

/// An edit that puts A1 in `cycle`, whose stored version is `v`.
fn enter(cycle: Value, v: u64) -> Value {
    json!({"fields": {"cycle": {"key": cycle}}, "ifVersion": {"cycle": v}})
}

async fn cycle_of(s: &Server, code: &str) -> Value {
    let uri = format!("/api/v1/cards/demo/{code}");
    s.get(&uri, &s.owner).await.1["fields"]["cycle"]["key"].clone()
}

/// The refusals: a key no cycle has, a group of another dimension, a cycle not open to
/// the project, and a closed one.
const REFUSED: [(&str, &str); 4] = [
    ("nope", "cycle.unknown"),
    ("ui", "cycle.unknown"),
    ("far", "cycle.unknown"),
    ("w51", "cycle.closed"),
];

#[tokio::test]
async fn an_edit_enters_only_an_open_cycle_of_the_project() {
    let s = planned().await;
    for (key, code) in REFUSED {
        let (status, err) = patch(&s, key, enter(json!(key), 0)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{key}: {err}");
        assert_eq!(err["code"], code, "{key}: {err}");
        let message = err["detail"]["message"].as_str().unwrap();
        assert!(message.contains(key), "{message}");
    }
    let (status, answer) = patch(&s, "ok", enter(json!("w52"), 0)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(cycle_of(&s, "A1").await, "w52");
}

#[tokio::test]
async fn a_create_enters_only_an_open_cycle_of_the_project() {
    let s = planned().await;
    let card = |cycle: &str| {
        let fields = json!({"type": {"name": "code"}, "cycle": {"key": cycle}});
        json!({"code": "N1", "title": "New", "fields": fields})
    };
    for (key, code) in REFUSED {
        let (status, err) = post(&s, key, card(key)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{key}: {err}");
        assert_eq!(err["code"], code, "{key}: {err}");
    }
    let (status, answer) = post(&s, "ok", card("w52")).await;
    assert!(status.is_success(), "{answer}");
    assert_eq!(cycle_of(&s, "N1").await, "w52");
}

#[tokio::test]
async fn a_plan_file_enters_only_an_open_cycle_of_the_project() {
    let s = planned().await;
    let file = |cycle: &str, v: u64| {
        format!(
            "cards:
  - {{code: A1, fields: {{cycle: {{key: {cycle}}}}}, versions: {{cycle: {v}}}}}
"
        )
    };
    let new = |cycle: &str| {
        format!(
            "cards:
  - {{code: N1, title: New, fields: {{type: {{name: code}}, cycle: {{key: {cycle}}}}}}}
"
        )
    };
    for (key, code) in REFUSED {
        for (n, text) in [file(key, 0), new(key)].iter().enumerate() {
            let write = format!("{key}{n}");
            let (status, err) = s.post_text(APPLY, &s.owner, Some(&write), text).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{write}: {err}");
            assert_eq!(err["code"], code, "{write}: {err}");
        }
    }
    let (status, answer) = s
        .post_text(APPLY, &s.owner, Some("ok"), &file("w52", 0))
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    // The cycle closes; the same file still applies.
    exec(
        &s,
        "UPDATE card_group SET closed_at = '2026-12-27T10:00:00.000Z' WHERE id = 22",
    )
    .await;
    let (status, answer) = s
        .post_text(APPLY, &s.owner, Some("again"), &file("w52", 1))
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(cycle_of(&s, "A1").await, "w52");
}

#[tokio::test]
async fn cards_of_a_cycle_that_closed_still_change_and_can_leave() {
    let s = planned().await;
    let (status, answer) = patch(&s, "in", enter(json!("w52"), 0)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    exec(
        &s,
        "UPDATE card_group SET closed_at = '2026-12-27T10:00:00.000Z' WHERE id = 22",
    )
    .await;

    let (status, answer) = patch(
        &s,
        "title",
        json!({"title": "Renamed", "ifVersion": {"title": 1}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    // The cycle it is in, sent again.
    let (status, answer) = patch(&s, "same", enter(json!("w52"), 1)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (_, card) = s.get("/api/v1/cards/demo/A1", &s.owner).await;
    let v = card["versions"]["cycle"].as_u64().unwrap();
    let (status, answer) = patch(&s, "out", enter(Value::Null, v)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(cycle_of(&s, "A1").await, Value::Null);
    // Once out, it can't go back in.
    let (_, card) = s.get("/api/v1/cards/demo/A1", &s.owner).await;
    let v = card["versions"]["cycle"].as_u64().unwrap();
    let (_, err) = patch(&s, "back", enter(json!("w52"), v)).await;
    assert_eq!(err["code"], "cycle.closed", "{err}");
}

#[tokio::test]
async fn a_type_change_enters_a_cycle_and_a_merge_keeps_it() {
    let s = planned().await;
    let card = json!({"code": "N1", "title": "New", "fields": {"type": {"name": "op"}}});
    let (status, answer) = post(&s, "new", card).await;
    assert!(status.is_success(), "{answer}");
    let uri = "/api/v1/cards/demo/N1";
    let edit = |key: &'static str, body: Value| {
        s.send("PATCH", uri, Some(&s.owner), Some(key), Some(body))
    };
    let turn = |cycle: &str| {
        json!({"fields": {"type": {"name": "code"}, "cycle": {"key": cycle}},
               "ifVersion": {"type": 1, "cycle": 0}})
    };
    let (_, err) = edit("shut", turn("w51")).await;
    assert_eq!(err["code"], "cycle.closed", "{err}");
    let (status, answer) = edit("open", turn("w52")).await;
    assert_eq!(status, StatusCode::OK, "{answer}");

    exec(
        &s,
        "UPDATE card_group SET closed_at = '2026-12-27T10:00:00.000Z' WHERE id = 22",
    )
    .await;
    for (key, target, v) in [("merge", json!("A1"), 1), ("unmerge", Value::Null, 2)] {
        let body = json!({"fields": {"lifecycle": {"merged_into": target}},
                          "ifVersion": {"lifecycle": v}});
        let (status, answer) = edit(key, body).await;
        assert_eq!(status, StatusCode::OK, "{key}: {answer}");
        assert_eq!(cycle_of(&s, "N1").await, "w52", "{key}");
    }
}

#[tokio::test]
async fn the_listing_filters_by_cycle() {
    let s = planned().await;
    let (status, answer) = patch(&s, "in", enter(json!("w52"), 0)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    for (key, want) in [("w52", json!(["A1"])), ("w51", json!([]))] {
        let uri = format!("{CARDS}?f.cycle.key={key}");
        let (status, answer) = s.get(&uri, &s.owner).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let cards = answer["cards"].as_array().unwrap();
        let codes: Value = cards.iter().map(|c| c["code"].clone()).collect();
        assert_eq!(codes, want, "{key}");
    }
}

#[tokio::test]
async fn a_type_that_does_not_list_the_plugin_has_no_cycle() {
    let s = grouped().await;
    let (_, card) = s.get("/api/v1/cards/demo/A1", &s.owner).await;
    assert!(card["fields"].get("cycle").is_none(), "{card}");
    let (status, err) = patch(&s, "w1", enter(json!("w52"), 0)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(err["code"], "field_invalid", "{err}");
    let (status, answer) = patch(
        &s,
        "w2",
        json!({"title": "Renamed", "ifVersion": {"title": 1}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
}
