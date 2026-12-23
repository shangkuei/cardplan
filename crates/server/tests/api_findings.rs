//! A plan's findings: `GET`, `POST /api/v1/plans/{project}/{plan}/findings` and
//! `PATCH …/findings/{id}`.

mod common;

use axum::http::StatusCode;
use common::{SESSION, Server, server};
use serde_json::{Value, json};

const LIST: &str = "/api/v1/plans/demo/p1/findings";

async fn exec(s: &Server, sql: &'static str) {
    sqlx::query(sql).execute(s.store.pool()).await.unwrap();
}

async fn post(s: &Server, key: &str, body: Value) -> (StatusCode, Value) {
    s.send("POST", LIST, Some(&s.owner), Some(key), Some(body))
        .await
}

async fn patch(s: &Server, id: &str, key: &str, body: Value) -> (StatusCode, Value) {
    let uri = format!("{LIST}/{id}");
    s.send("PATCH", &uri, Some(&s.owner), Some(key), Some(body))
        .await
}

async fn list(s: &Server) -> Value {
    let (status, out) = s.get(LIST, &s.owner).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    out["findings"].clone()
}

async fn version(s: &Server) -> i64 {
    sqlx::query_scalar("SELECT version FROM plan WHERE id = 1")
        .fetch_one(s.store.pool())
        .await
        .unwrap()
}

async fn event_count(s: &Server) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM event")
        .fetch_one(s.store.pool())
        .await
        .unwrap()
}

/// Findings 31 (number 1, for B1) and 32 (number 2, no card) in plan p1.
async fn seeded() -> Server {
    let s = server().await;
    exec(
        &s,
        "INSERT INTO finding (id, plan_id, ord, item, result, said, card_id) VALUES
           (31, 1, 1, 'Pairing', 'fail', 'drops after 5 s', 2),
           (32, 1, 2, 'Battery', 'pass', NULL, NULL)",
    )
    .await;
    s
}

#[tokio::test]
async fn the_listing_shows_every_finding_by_number() {
    let s = seeded().await;
    assert_eq!(
        list(&s).await,
        json!([
            {"id": 31, "ord": 1, "item": "Pairing", "result": "fail", "said": "drops after 5 s",
             "card": "B1"},
            {"id": 32, "ord": 2, "item": "Battery", "result": "pass", "said": null, "card": null},
        ])
    );
    let (status, out) = s.get(LIST, SESSION).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["findings"][0]["card"], json!({"hidden": true}));
    let (status, err) = s.get("/api/v1/plans/demo/p2/findings", SESSION).await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::FORBIDDEN, json!("out_of_scope"))
    );
    let (status, _) = s.get("/api/v1/plans/demo/nope/findings", &s.owner).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn adding_a_finding_takes_the_next_number() {
    let s = seeded().await;
    let body = json!({"item": "Sync", "result": "new", "said": "seen once", "card": "A1"});
    let (status, out) = post(&s, "w1", body.clone()).await;
    assert_eq!(
        (status, out.clone()),
        (
            StatusCode::CREATED,
            json!({"id": 33, "ord": 3, "version": 2})
        )
    );
    assert_eq!(
        list(&s).await[2],
        json!({"id": 33, "ord": 3, "item": "Sync", "result": "new", "said": "seen once",
               "card": "A1"})
    );
    assert_eq!(
        s.payloads().await.last().unwrap(),
        &json!({"op": "finding_add", "id": 33, "ord": 3})
    );
    let (status, again) = post(&s, "w1", body).await;
    assert_eq!((status, again), (StatusCode::CREATED, out));
    assert_eq!(event_count(&s).await, 1);
    let (status, err) = post(
        &s,
        "w2",
        json!({"item": "T", "result": "pass", "ifVersion": {"plan": 1}}),
    )
    .await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::CONFLICT, json!("version_conflict"))
    );
    assert_eq!(version(&s).await, 2);
    // A current version is taken.
    let (status, out) = post(
        &s,
        "w3",
        json!({"item": "T", "result": "pass", "ifVersion": {"plan": 2}}),
    )
    .await;
    assert_eq!(
        (status, out),
        (
            StatusCode::CREATED,
            json!({"id": 34, "ord": 4, "version": 3})
        )
    );
}

#[tokio::test]
async fn bad_bodies_are_refused() {
    let s = seeded().await;
    for (i, (body, path)) in [
        (json!({"result": "pass"}), "/item"),
        (json!({"item": "", "result": "pass"}), "/item"),
        (json!({"item": "T"}), "/result"),
        (json!({"item": "T", "result": "ok"}), "/result"),
        (json!({"item": "T", "result": "pass", "said": 1}), "/said"),
        (
            json!({"item": "T", "result": "pass", "card": "ZZ"}),
            "/card",
        ),
        (
            json!({"item": "T", "result": "pass", "card": ["A1"]}),
            "/card",
        ),
        (json!({"item": "T", "result": "pass", "ord": 9}), "/ord"),
    ]
    .into_iter()
    .enumerate()
    {
        let (status, err) = post(&s, &format!("b{i}"), body.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {err}");
        assert_eq!(err["code"], "field_invalid", "{body}");
        assert_eq!(err["detail"]["path"], path, "{body}");
    }
    assert_eq!(event_count(&s).await, 0);
}

#[tokio::test]
async fn an_edit_rewrites_the_finding_and_keeps_its_number() {
    let s = seeded().await;
    let (status, out) = patch(
        &s,
        "31",
        "w1",
        json!({"result": "pass", "said": null, "card": null, "ifVersion": {"plan": 1}}),
    )
    .await;
    assert_eq!((status, out), (StatusCode::OK, json!({"version": 2})));
    assert_eq!(
        list(&s).await[0],
        json!({"id": 31, "ord": 1, "item": "Pairing", "result": "pass", "said": null,
               "card": null})
    );
    assert_eq!(
        s.payloads().await.last().unwrap(),
        &json!({"op": "finding_edit", "id": 31, "changed": ["card", "result", "said"]})
    );
    // Sending what is stored changes nothing.
    let (status, out) = patch(
        &s,
        "31",
        "w2",
        json!({"item": "Pairing", "result": "pass", "card": null, "ifVersion": {"plan": 2}}),
    )
    .await;
    assert_eq!((status, out), (StatusCode::OK, json!({"version": 2})));
    assert_eq!(event_count(&s).await, 1);
    let (status, _) = patch(
        &s,
        "32",
        "w3",
        json!({"card": "B1", "ifVersion": {"plan": 2}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list(&s).await[1]["card"], "B1");
    let (status, err) = patch(&s, "32", "w4", json!({"item": "X"})).await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::BAD_REQUEST, json!("if_version_missing"))
    );
    for id in ["99", "0", "x"] {
        let (status, err) = patch(
            &s,
            id,
            &format!("n{id}"),
            json!({"item": "X", "ifVersion": {"plan": 3}}),
        )
        .await;
        assert_eq!(
            (status, err["code"].clone()),
            (StatusCode::NOT_FOUND, json!("not_found")),
            "{id}"
        );
    }
    assert_eq!(version(&s).await, 3);
}

#[tokio::test]
async fn only_the_owner_writes_and_an_archived_plan_takes_no_findings() {
    let s = seeded().await;
    let (status, err) = s
        .send(
            "POST",
            LIST,
            Some(SESSION),
            Some("w1"),
            Some(json!({"item": "T", "result": "pass"})),
        )
        .await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::FORBIDDEN, json!("out_of_scope"))
    );
    let (status, err) = s
        .send(
            "PATCH",
            &format!("{LIST}/31"),
            Some(SESSION),
            Some("w1b"),
            Some(json!({"item": "T", "ifVersion": {"plan": 1}})),
        )
        .await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::FORBIDDEN, json!("out_of_scope"))
    );
    exec(&s, "UPDATE plan SET status = 'archived' WHERE id = 1").await;
    let (status, err) = post(&s, "w2", json!({})).await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::UNPROCESSABLE_ENTITY, json!("plan_archived"))
    );
    let (status, err) = patch(&s, "31", "w3", json!({})).await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::UNPROCESSABLE_ENTITY, json!("plan_archived"))
    );
    assert_eq!(list(&s).await.as_array().unwrap().len(), 2);
    assert_eq!(event_count(&s).await, 0);
}

#[tokio::test]
async fn an_edit_that_leaves_the_card_keeps_a_card_gone_from_the_project() {
    let s = seeded().await;
    exec(
        &s,
        r#"INSERT INTO card (id, title, fields) VALUES (3, 'X1',
             '{"code": {"_v": 1, "value": "X1"}, "plan": {"_v": 1, "project_id": 2, "plan_id": 3}, "type": {"_v": 1, "name": "code"},
               "workflow": {"_v": 1, "state": "todo"}, "lifecycle": {"_v": 1},
               "links": {"_v": 1, "items": []},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}')"#,
    )
    .await;
    exec(&s, "UPDATE finding SET card_id = 3 WHERE id = 31").await;
    let (status, out) = patch(
        &s,
        "31",
        "w1",
        json!({"result": "pass", "ifVersion": {"plan": 1}}),
    )
    .await;
    assert_eq!((status, out), (StatusCode::OK, json!({"version": 2})));
    let card: Option<i64> = sqlx::query_scalar("SELECT card_id FROM finding WHERE id = 31")
        .fetch_one(s.store.pool())
        .await
        .unwrap();
    assert_eq!(card, Some(3));
    assert_eq!(version(&s).await, 2);
    assert_eq!(event_count(&s).await, 1);
}
