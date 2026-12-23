//! Archiving cards: `POST /api/v1/cards/{project}/{code}/archive` and `/unarchive`.

mod common;

use axum::http::StatusCode;
use common::{SESSION, Server, server};
use serde_json::{Value, json};

const A1: &str = "/api/v1/cards/demo/A1";

/// The fixture plus `extra.model` x-indexed and card A2 (p1, type `op`).
async fn setup() -> Server {
    let s = server().await;
    for sql in [
        r#"UPDATE schema_def SET body = '{"properties": {"model": {"type": "string", "x-indexed": true}}}'
           WHERE name = 'extra'"#,
        r#"INSERT INTO card (id, title, fields) VALUES
             (6, 'A2', '{"code": {"_v": 1, "value": "A2"}, "plan": {"_v": 1, "project_id": 1, "plan_id": 1},
               "type": {"_v": 1, "name": "op"}, "workflow": {"_v": 1, "state": "todo"},
               "lifecycle": {"_v": 1}, "links": {"_v": 1, "items": []},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}')"#,
        "INSERT INTO card_index (card_id, path, value) VALUES (1, 'extra.model', 'm1')",
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    s
}

async fn post(s: &Server, uri: &str, token: &str, key: &str, body: Value) -> (StatusCode, Value) {
    s.send("POST", uri, Some(token), Some(key), Some(body))
        .await
}

fn v(n: u64) -> Value {
    json!({"ifVersion": {"lifecycle": n}})
}

async fn last_event(s: &Server) -> (Option<String>, Option<String>, Option<String>) {
    sqlx::query_as("SELECT flags, from_state, to_state FROM event ORDER BY id DESC LIMIT 1")
        .fetch_one(s.store.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_owner_archives_and_unarchives() {
    let s = setup().await;
    let archive = format!("{A1}/archive");
    let (status, answer) = post(&s, &archive, &s.owner, "a1", v(1)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["versions"]["lifecycle"], 2);
    let (_, card) = s.get(A1, &s.owner).await;
    assert!(
        card["fields"]["lifecycle"]["archived_at"].is_string(),
        "{card}"
    );
    assert_eq!(s.payloads().await.pop().unwrap(), json!({"op": "archive"}));
    // A card that is not active archives without force and keeps its state.
    assert_eq!(last_event(&s).await, (None, None, None));
    // The index keeps the card's data paths.
    assert!(
        s.index(1)
            .await
            .contains(&("extra.model".into(), "m1".into()))
    );

    // Archiving again changes nothing and writes no event.
    let events = s.payloads().await.len();
    let (status, _) = post(&s, &archive, &s.owner, "a2", v(2)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(s.payloads().await.len(), events);

    let (status, answer) = post(&s, &format!("{A1}/unarchive"), &s.owner, "a3", v(2)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (_, card) = s.get(A1, &s.owner).await;
    assert!(
        card["fields"]["lifecycle"].get("archived_at").is_none(),
        "{card}"
    );
    assert_eq!(
        s.payloads().await.pop().unwrap(),
        json!({"op": "unarchive"})
    );
}

#[tokio::test]
async fn bad_requests_are_refused() {
    let s = setup().await;
    let archive = format!("{A1}/archive");
    let (status, answer) = post(&s, &archive, &s.owner, "b1", json!({})).await;
    assert_eq!(
        (status, answer["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("if_version_missing"))
    );
    let (status, answer) = post(&s, &archive, &s.owner, "b2", v(9)).await;
    assert_eq!(
        (status, answer["code"].as_str()),
        (StatusCode::CONFLICT, Some("version_conflict"))
    );
    let mut body = v(1);
    body["force"] = json!(1);
    let (status, answer) = post(&s, &archive, &s.owner, "b3", body).await;
    assert_eq!(
        (status, answer["detail"]["path"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("/force"))
    );
    let (status, _) = post(&s, &archive, SESSION, "b4", v(1)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // A session is refused before its body is read.
    let (status, answer) = post(&s, &archive, SESSION, "b6", json!({"nope": 1})).await;
    assert_eq!(
        (status, answer["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("out_of_scope"))
    );
    let (status, _) = s
        .send("POST", &archive, Some(&s.owner), None, Some(v(1)))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = post(&s, "/api/v1/cards/demo/NOPE/archive", &s.owner, "b5", v(1)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = post(&s, "/api/v1/cards/demo/NOPE/archive", SESSION, "b7", v(1)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn an_active_card_needs_force_and_comes_back_at_the_start() {
    let s = setup().await;
    sqlx::query(
        r#"UPDATE card SET fields = json_set(fields, '$.workflow', json('{"_v": 3, "state": "doing", "claim_hash": "h", "claimed_at": "t"}'))
           WHERE id = 1"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let archive = format!("{A1}/archive");
    let (status, answer) = post(&s, &archive, &s.owner, "f1", v(1)).await;
    assert_eq!(
        (status, answer["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("card_active"))
    );
    let mut body = v(1);
    body["force"] = json!(true);
    let (status, answer) = post(&s, &archive, &s.owner, "f2", body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["versions"]["workflow"], 4);
    assert_eq!(last_event(&s).await.0.as_deref(), Some(r#"{"force":true}"#));
    // A workflow version sent along is checked.
    let mut body = v(2);
    body["ifVersion"]["workflow"] = json!(3);
    let (status, answer) = post(&s, &format!("{A1}/unarchive"), &s.owner, "f4", body).await;
    assert_eq!(
        (status, answer["code"].as_str()),
        (StatusCode::CONFLICT, Some("version_conflict")),
        "{answer}"
    );

    let (status, answer) = post(&s, &format!("{A1}/unarchive"), &s.owner, "f3", v(2)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (_, card) = s.get(A1, &s.owner).await;
    assert_eq!(card["fields"]["workflow"]["state"], "todo");
    let (_, from, to) = last_event(&s).await;
    assert_eq!(
        (from.as_deref(), to.as_deref()),
        (Some("doing"), Some("todo"))
    );
}

#[tokio::test]
async fn link_rules_hold_both_ways() {
    let s = setup().await;
    // A2 waits on A1 to start.
    let body = json!({"fields": {"links": {"items": [{"to": "A1", "kind": "start"}]}},
                      "ifVersion": {"links": 1}});
    let (status, answer) = s
        .send(
            "PATCH",
            "/api/v1/cards/demo/A2",
            Some(&s.owner),
            Some("l1"),
            Some(body),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (status, answer) = post(&s, &format!("{A1}/archive"), &s.owner, "l2", v(1)).await;
    assert_eq!(
        (status, answer["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("still_depended"))
    );
    assert_eq!(answer["detail"]["cards"][0]["ref"], "demo/A2");

    // With both archived, A2 cannot come back while it waits on an archived A1.
    let (status, answer) = post(&s, "/api/v1/cards/demo/A2/archive", &s.owner, "l3", v(1)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (status, answer) = post(&s, &format!("{A1}/archive"), &s.owner, "l4", v(1)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (status, answer) = post(&s, "/api/v1/cards/demo/A2/unarchive", &s.owner, "l5", v(2)).await;
    assert_eq!(
        (status, answer["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("card_archived"))
    );
}

#[tokio::test]
async fn an_archived_plan_takes_no_archive() {
    let s = setup().await;
    sqlx::query("UPDATE plan SET status = 'archived' WHERE id = 1")
        .execute(s.store.pool())
        .await
        .unwrap();
    let (status, answer) = post(&s, &format!("{A1}/archive"), &s.owner, "p", v(1)).await;
    assert_eq!(
        (status, answer["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("plan_archived"))
    );
}

#[tokio::test]
async fn sessions_and_unknown_keys_are_refused_first() {
    let s = setup().await;
    let mut body = v(1);
    body["nope"] = json!(1);
    let (status, answer) = post(&s, &format!("{A1}/archive"), &s.owner, "k1", body).await;
    assert_eq!(
        (status, answer["detail"]["path"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("/nope"))
    );
    // Unarchiving a card that is not archived changes nothing.
    let (status, answer) = post(&s, &format!("{A1}/unarchive"), &s.owner, "k2", v(1)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert!(s.payloads().await.is_empty());
    sqlx::query("UPDATE plan SET status = 'archived' WHERE id = 1")
        .execute(s.store.pool())
        .await
        .unwrap();
    let (status, _) = post(&s, &format!("{A1}/archive"), SESSION, "k3", v(1)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_merged_active_card_needs_no_force_and_keeps_its_state() {
    let s = setup().await;
    sqlx::query(
        r#"UPDATE card SET fields = json_set(fields,
             '$.workflow', json('{"_v": 3, "state": "doing"}'),
             '$.lifecycle', json('{"_v": 1, "merged_into": 6}'),
             '$.links', json('{"_v": 1, "items": [{"to": 6, "kind": "start"}]}'))
           WHERE id = 1"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    // A link target with bad data: no rule looks at it for a closed card.
    sqlx::query(
        r#"UPDATE card SET fields = json_set(fields, '$.workflow.state', 'nope') WHERE id = 6"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (status, answer) = post(&s, &format!("{A1}/archive"), &s.owner, "m1", v(1)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(last_event(&s).await, (None, None, None));
    let (status, answer) = post(&s, &format!("{A1}/unarchive"), &s.owner, "m2", v(2)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (_, card) = s.get(A1, &s.owner).await;
    assert_eq!(card["fields"]["workflow"]["state"], "doing");
    assert_eq!(last_event(&s).await, (None, None, None));
}

#[tokio::test]
async fn a_type_listing_an_undefined_schema_refuses_archiving() {
    let s = setup().await;
    sqlx::query(
        r#"UPDATE schema_def SET body = '{"types": {"code": {"schemas": ["extra", "later"]}, "op": {"schemas": []}}}'
           WHERE name = 'type' AND plan_id IS NULL"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let events = s.payloads().await.len();
    for (op, key) in [("archive", "a1"), ("unarchive", "a2")] {
        let (status, answer) = post(&s, &format!("{A1}/{op}"), &s.owner, key, v(1)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
        assert_eq!(answer["code"], "schema_incompatible", "{answer}");
        assert_eq!(
            answer["detail"]["issues"],
            json!([{"reason": "unknown_schema", "detail": "later",
                    "path": "/types/code/schemas/1"}])
        );
    }
    assert_eq!(s.payloads().await.len(), events);
}
