//! A plan's milestones: `GET`, `POST /api/v1/plans/{project}/{plan}/milestones` and
//! `PATCH …/milestones/{id}`.

mod common;

use axum::http::StatusCode;
use common::{SESSION, Server, server};
use serde_json::{Value, json};

const LIST: &str = "/api/v1/plans/demo/p1/milestones";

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
    out["milestones"].clone()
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

/// Lanes `a` and `b` in plan p1, and milestone 21 (`M1`, lane `a`) waiting on B1 and A1.
async fn seeded() -> Server {
    let s = server().await;
    exec(
        &s,
        "INSERT INTO lane (plan_id, key, title, note, ord) VALUES
           (1, 'a', 'A', NULL, 1), (1, 'b', 'B', NULL, 2)",
    )
    .await;
    exec(
        &s,
        "INSERT INTO milestone (id, plan_id, code, title, body, lane_key) VALUES
           (21, 1, 'M1', 'First', 'round one', 'a')",
    )
    .await;
    exec(
        &s,
        "INSERT INTO milestone_dep (milestone_id, card_id) VALUES (21, 2), (21, 1)",
    )
    .await;
    s
}

#[tokio::test]
async fn the_listing_shows_each_milestone_with_its_cards() {
    let s = seeded().await;
    assert_eq!(
        list(&s).await,
        json!([{"id": 21, "code": "M1", "title": "First", "body": "round one", "lane": "a",
                "deps": ["A1", "B1"]}])
    );
    let (status, out) = s.get(LIST, SESSION).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(
        out["milestones"][0]["deps"],
        json!(["A1", {"hidden": true}])
    );
    let (status, err) = s.get("/api/v1/plans/demo/p2/milestones", SESSION).await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::FORBIDDEN, json!("out_of_scope"))
    );
    let (status, _) = s.get("/api/v1/plans/demo/nope/milestones", &s.owner).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, out) = s.get("/api/v1/plans/demo/p2/milestones", &s.owner).await;
    assert_eq!((status, out), (StatusCode::OK, json!({"milestones": []})));
}

#[tokio::test]
async fn adding_a_milestone_raises_the_version() {
    let s = seeded().await;
    let body = json!({"code": "M2", "title": " Second ", "lane": "b", "deps": ["A1"]});
    let (status, out) = post(&s, "w1", body.clone()).await;
    assert_eq!(
        (status, out.clone()),
        (StatusCode::CREATED, json!({"id": 22, "version": 2}))
    );
    assert_eq!(
        list(&s).await[1],
        json!({"id": 22, "code": "M2", "title": "Second", "body": null, "lane": "b",
               "deps": ["A1"]})
    );
    assert_eq!(
        s.events().await.last().unwrap(),
        &("plan".to_owned(), Some(1), Some(1))
    );
    assert_eq!(
        s.payloads().await.last().unwrap(),
        &json!({"op": "milestone_add", "id": 22, "code": "M2"})
    );
    let (status, again) = post(&s, "w1", body).await;
    assert_eq!((status, again), (StatusCode::CREATED, out));
    assert_eq!(event_count(&s).await, 1);
    // The plan read shows it.
    let (_, plan) = s.get("/api/v1/plans/demo/p1", &s.owner).await;
    assert_eq!(plan["milestones"][1]["code"], "M2");
    // A code the plan uses is taken.
    let (status, err) = post(&s, "w2", json!({"code": "M1", "title": "T"})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{err}");
    assert_eq!(err["detail"], json!({"constraint": "milestone_code_taken"}));
    // A version sent along is checked.
    let (status, err) = post(
        &s,
        "w3",
        json!({"code": "M3", "title": "T", "ifVersion": {"plan": 1}}),
    )
    .await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::CONFLICT, json!("version_conflict"))
    );
    assert_eq!(version(&s).await, 2);
}

#[tokio::test]
async fn bad_bodies_are_refused() {
    let s = seeded().await;
    for (i, (body, path)) in [
        (json!({"title": "T"}), "/code"),
        (json!({"code": "m2", "title": "T"}), "/code"),
        (json!({"code": "M2"}), "/title"),
        (
            json!({"code": "M2", "title": "T", "body": "b".repeat(2_001)}),
            "/body",
        ),
        (json!({"code": "M2", "title": "T", "lane": "z"}), "/lane"),
        (
            json!({"code": "M2", "title": "T", "deps": vec!["A1"; 201]}),
            "/deps",
        ),
        (json!({"code": "M2", "title": "T", "deps": "A1"}), "/deps"),
        (
            json!({"code": "M2", "title": "T", "deps": ["ZZ"]}),
            "/deps/0",
        ),
        (
            json!({"code": "M2", "title": "T", "deps": ["A1", "A1"]}),
            "/deps/1",
        ),
        (json!({"code": "M2", "title": "T", "deps": [1]}), "/deps/0"),
        (json!({"code": "M2", "title": "T", "x": 1}), "/x"),
    ]
    .into_iter()
    .enumerate()
    {
        let (status, err) = post(&s, &format!("b{i}"), body.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {err}");
        assert_eq!(err["code"], "field_invalid", "{body}");
        assert_eq!(err["detail"]["path"], path, "{body}");
    }
    // A card of another project is no card of this one.
    exec(
        &s,
        r#"INSERT INTO card (id, title, fields) VALUES (3, 'X1',
             '{"code": {"_v": 1, "value": "X1"}, "plan": {"_v": 1, "project_id": 2, "plan_id": 3}, "type": {"_v": 1, "name": "code"},
               "workflow": {"_v": 1, "state": "todo"}, "lifecycle": {"_v": 1},
               "links": {"_v": 1, "items": []},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}')"#,
    )
    .await;
    let (status, err) = post(&s, "x", json!({"code": "M2", "title": "T", "deps": ["X1"]})).await;
    assert_eq!(
        (status, err["detail"]["path"].clone()),
        (StatusCode::UNPROCESSABLE_ENTITY, json!("/deps/0"))
    );
    assert_eq!(event_count(&s).await, 0);
}

#[tokio::test]
async fn an_edit_rewrites_the_milestone() {
    let s = seeded().await;
    // Sending the seeded values back changes nothing.
    let (status, out) = patch(
        &s,
        "21",
        "w0",
        json!({"code": "M1", "title": "First", "body": "round one", "lane": "a",
               "deps": ["A1", "B1"], "ifVersion": {"plan": 1}}),
    )
    .await;
    assert_eq!((status, out), (StatusCode::OK, json!({"version": 1})));
    assert_eq!(event_count(&s).await, 0);
    let (status, out) = patch(
        &s,
        "21",
        "w1",
        json!({"code": "M9", "body": null, "lane": null, "deps": ["A1"], "ifVersion": {"plan": 1}}),
    )
    .await;
    assert_eq!((status, out), (StatusCode::OK, json!({"version": 2})));
    assert_eq!(
        list(&s).await,
        json!([{"id": 21, "code": "M9", "title": "First", "body": null, "lane": null,
                "deps": ["A1"]}])
    );
    assert_eq!(
        s.payloads().await.last().unwrap(),
        &json!({"op": "milestone_edit", "id": 21, "changed": ["body", "code", "deps", "lane"]})
    );
    // Sending what is stored changes nothing.
    let (status, out) = patch(
        &s,
        "21",
        "w2",
        json!({"code": "M9", "title": "First", "deps": ["A1"], "ifVersion": {"plan": 2}}),
    )
    .await;
    assert_eq!((status, out), (StatusCode::OK, json!({"version": 2})));
    assert_eq!(event_count(&s).await, 1);
    assert_eq!(version(&s).await, 2);
    // The cards are a set: the same cards in another order are no change, and the
    // listing shows them by card id, as the plan read does.
    exec(
        &s,
        "INSERT INTO milestone_dep (milestone_id, card_id) VALUES (21, 2)",
    )
    .await;
    let (status, out) = patch(
        &s,
        "21",
        "w2b",
        json!({"deps": ["B1", "A1"], "ifVersion": {"plan": 2}}),
    )
    .await;
    assert_eq!((status, out), (StatusCode::OK, json!({"version": 2})));
    assert_eq!(list(&s).await[0]["deps"], json!(["A1", "B1"]));
    let (_, plan) = s.get("/api/v1/plans/demo/p1", &s.owner).await;
    assert_eq!(plan["milestones"][0]["deps"], json!(["A1", "B1"]));
    assert_eq!(event_count(&s).await, 1);
    // An empty list clears the cards.
    let (status, _) = patch(
        &s,
        "21",
        "w3",
        json!({"deps": [], "ifVersion": {"plan": 2}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list(&s).await[0]["deps"], json!([]));
    // The version is required and must match; unknown ids are not found.
    let (status, err) = patch(&s, "21", "w4", json!({"title": "X"})).await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::BAD_REQUEST, json!("if_version_missing"))
    );
    let (status, err) = patch(
        &s,
        "21",
        "w5",
        json!({"title": "X", "ifVersion": {"plan": 1}}),
    )
    .await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::CONFLICT, json!("version_conflict"))
    );
    for id in ["99", "0", "x"] {
        let (status, err) = patch(
            &s,
            id,
            &format!("n{id}"),
            json!({"title": "X", "ifVersion": {"plan": 3}}),
        )
        .await;
        assert_eq!(
            (status, err["code"].clone()),
            (StatusCode::NOT_FOUND, json!("not_found")),
            "{id}"
        );
    }
    // Another plan's milestone is not found through this plan.
    exec(
        &s,
        "INSERT INTO milestone (id, plan_id, code, title) VALUES (23, 2, 'M1', 'P2')",
    )
    .await;
    let (status, err) = patch(
        &s,
        "23",
        "n23",
        json!({"title": "X", "ifVersion": {"plan": 3}}),
    )
    .await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::NOT_FOUND, json!("not_found"))
    );
    // Taking another milestone's code is a conflict.
    exec(
        &s,
        "INSERT INTO milestone (id, plan_id, code, title) VALUES (22, 1, 'M2', 'Second')",
    )
    .await;
    let (status, err) = patch(
        &s,
        "22",
        "w6",
        json!({"code": "M9", "ifVersion": {"plan": 3}}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{err}");
    assert_eq!(err["detail"], json!({"constraint": "milestone_code_taken"}));
    assert_eq!(version(&s).await, 3);
}

#[tokio::test]
async fn a_milestones_lane_stays_while_it_is_used() {
    let s = seeded().await;
    let (status, err) = s
        .send(
            "PATCH",
            "/api/v1/plans/demo/p1",
            Some(&s.owner),
            Some("w1"),
            Some(json!({"ifVersion": {"plan": 1}, "lanes": [{"key": "b", "title": "B"}]})),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(err["code"], "still_referenced");
}

#[tokio::test]
async fn only_the_owner_writes_and_an_archived_plan_takes_no_milestones() {
    let s = seeded().await;
    let (status, err) = s
        .send(
            "POST",
            LIST,
            Some(SESSION),
            Some("w1"),
            Some(json!({"code": "M2", "title": "T"})),
        )
        .await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::FORBIDDEN, json!("out_of_scope"))
    );
    let (status, err) = s
        .send(
            "PATCH",
            &format!("{LIST}/21"),
            Some(SESSION),
            Some("w2"),
            Some(json!({"title": "X", "ifVersion": {"plan": 1}})),
        )
        .await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::FORBIDDEN, json!("out_of_scope"))
    );
    exec(&s, "UPDATE plan SET status = 'archived' WHERE id = 1").await;
    let (status, err) = post(&s, "w3", json!({"code": 1})).await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::UNPROCESSABLE_ENTITY, json!("plan_archived"))
    );
    let (status, err) = patch(&s, "99", "w4", json!({})).await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::UNPROCESSABLE_ENTITY, json!("plan_archived"))
    );
    assert_eq!(list(&s).await.as_array().unwrap().len(), 1);
    assert_eq!(event_count(&s).await, 0);
}

#[tokio::test]
async fn bad_edits_are_refused() {
    let s = seeded().await;
    for (i, (body, path)) in [
        (json!({"lane": "z"}), "/lane"),
        (json!({"deps": ["ZZ"]}), "/deps/0"),
        (json!({"deps": ["A1", "A1"]}), "/deps/1"),
        (json!({"title": null}), "/title"),
        (json!({"code": null}), "/code"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut body = body;
        body["ifVersion"] = json!({"plan": 1});
        let (status, err) = patch(&s, "21", &format!("e{i}"), body.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {err}");
        assert_eq!(err["code"], "field_invalid", "{body}");
        assert_eq!(err["detail"]["path"], path, "{body}");
    }
    assert_eq!(event_count(&s).await, 0);
    assert_eq!(version(&s).await, 1);
}

#[tokio::test]
async fn an_edit_without_cards_leaves_the_stored_cards_alone() {
    let s = seeded().await;
    // A stored card row the write path would refuse to insert today.
    exec(
        &s,
        r#"INSERT INTO card (id, title, fields) VALUES (3, 'X1',
             '{"code": {"_v": 1, "value": "X1"}, "plan": {"_v": 1, "project_id": 2, "plan_id": 3}, "type": {"_v": 1, "name": "code"},
               "workflow": {"_v": 1, "state": "todo"}, "lifecycle": {"_v": 1},
               "links": {"_v": 1, "items": []},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}')"#,
    )
    .await;
    exec(
        &s,
        "INSERT INTO milestone_dep (milestone_id, card_id) VALUES (21, 3)",
    )
    .await;
    let (status, out) = patch(
        &s,
        "21",
        "w1",
        json!({"title": "Renamed", "ifVersion": {"plan": 1}}),
    )
    .await;
    assert_eq!((status, out), (StatusCode::OK, json!({"version": 2})));
    let kept: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM milestone_dep WHERE milestone_id = 21")
            .fetch_one(s.store.pool())
            .await
            .unwrap();
    assert_eq!(kept, 3);
}
