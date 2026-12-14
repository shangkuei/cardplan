//! A plan's decisions: `GET`, `POST /api/v1/plans/{project}/{plan}/decisions` and
//! `PATCH …/decisions/{id}`, which supersedes.

mod common;

use axum::http::StatusCode;
use common::{SESSION, Server, server};
use serde_json::{Value, json};

const LIST: &str = "/api/v1/plans/demo/p1/decisions";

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
    out["decisions"].clone()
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

/// Decisions 11 (number 1, from card A1, superseded by 12), 12 (2, from A1), 13 (3,
/// standalone), 14 (4, from B1, a card of another plan, reopened) in plan p1, and 15 in
/// p2.
async fn seeded() -> Server {
    let s = server().await;
    exec(
        &s,
        "INSERT INTO decision (id, plan_id, ord, title, body, decided_at, ref, card_id,
                               reopened_at, superseded_by) VALUES
           (11, 1, 1, 'Old', 'old body', '2026-12-01T00:00:00.000Z', NULL, 1, NULL, 12),
           (12, 1, 2, 'Card', 'card body', '2026-12-02T00:00:00.000Z', NULL, 1, NULL, NULL),
           (13, 1, 3, 'Free', 'free body', '2026-12-03T00:00:00.000Z', 'notes #3', NULL,
            NULL, NULL),
           (14, 1, 4, 'Other', 'other body', NULL, NULL, 2, '2026-12-05T00:00:00.000Z', NULL),
           (15, 2, 1, 'P2', 'p2 body', NULL, NULL, NULL, NULL, NULL)",
    )
    .await;
    s
}

#[tokio::test]
async fn the_listing_shows_every_decision_with_what_supersedes_it() {
    let s = seeded().await;
    assert_eq!(
        list(&s).await,
        json!([
            {"id": 11, "ord": 1, "title": "Old", "body": "old body",
             "decided_at": "2026-12-01T00:00:00.000Z", "ref": null, "card": "A1",
             "reopened": false, "superseded_by": 12},
            {"id": 12, "ord": 2, "title": "Card", "body": "card body",
             "decided_at": "2026-12-02T00:00:00.000Z", "ref": null, "card": "A1",
             "reopened": false, "superseded_by": null},
            {"id": 13, "ord": 3, "title": "Free", "body": "free body",
             "decided_at": "2026-12-03T00:00:00.000Z", "ref": "notes #3", "card": null,
             "reopened": false, "superseded_by": null},
            {"id": 14, "ord": 4, "title": "Other", "body": "other body", "decided_at": null,
             "ref": null, "card": "B1", "reopened": true, "superseded_by": null},
        ])
    );
    // A session reads its own plan, and a card it cannot read is hidden.
    let (status, out) = s.get(LIST, SESSION).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["decisions"][3]["card"], json!({"hidden": true}));
    for uri in [
        "/api/v1/plans/demo/p2/decisions",
        "/api/v1/plans/demo/nope/decisions",
    ] {
        let (status, err) = s.get(uri, SESSION).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {err}");
        assert_eq!(err["code"], "out_of_scope");
    }
    let (status, err) = s.get("/api/v1/plans/demo/nope/decisions", &s.owner).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{err}");
    let (status, err) = s.get(&format!("{LIST}?x=1"), &s.owner).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(err["detail"]["path"], "?x");
    // A plan with no decisions lists none.
    exec(&s, "DELETE FROM decision").await;
    assert_eq!(list(&s).await, json!([]));
}

#[tokio::test]
async fn adding_a_decision_takes_the_next_number_and_raises_the_version() {
    let s = seeded().await;
    let body = json!({"title": "  Weekly  ", "body": "Invoices close weekly.", "ref": "call"});
    let (status, out) = post(&s, "w1", body.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{out}");
    assert_eq!(out, json!({"id": 16, "ord": 5, "version": 2}));
    let added = &list(&s).await[4];
    assert_eq!(added["id"], 16);
    assert_eq!(added["title"], "Weekly");
    assert_eq!(added["body"], "Invoices close weekly.");
    assert_eq!(added["ref"], "call");
    assert_eq!(added["card"], Value::Null);
    assert_eq!(added["superseded_by"], Value::Null);
    assert!(added["decided_at"].as_str().unwrap().ends_with('Z'));
    assert_eq!(
        s.events().await.last().unwrap(),
        &("plan".to_owned(), Some(1), Some(1))
    );
    assert_eq!(
        s.payloads().await.last().unwrap(),
        &json!({"op": "decision_add", "id": 16, "ord": 5})
    );
    // The plan read shows it among the valid decisions.
    let (_, plan) = s.get("/api/v1/plans/demo/p1", &s.owner).await;
    assert_eq!(plan["decisions"].as_array().unwrap().len(), 4);
    // A replay answers the same and writes nothing.
    let (status, again) = post(&s, "w1", body).await;
    assert_eq!((status, again), (StatusCode::CREATED, out));
    assert_eq!(event_count(&s).await, 1);
    // Numbers count per plan; a version sent along is checked.
    let (status, out) = s
        .send(
            "POST",
            "/api/v1/plans/demo/p2/decisions",
            Some(&s.owner),
            Some("w2"),
            Some(json!({"title": "T", "body": "B", "ifVersion": {"plan": 1}})),
        )
        .await;
    assert_eq!(
        (status, out),
        (
            StatusCode::CREATED,
            json!({"id": 17, "ord": 2, "version": 2})
        )
    );
    let (status, err) = post(
        &s,
        "w3",
        json!({"title": "T", "body": "B", "ifVersion": {"plan": 1}}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{err}");
    assert_eq!(err["code"], "version_conflict");
    let (status, err) = post(
        &s,
        "w4",
        json!({"title": "T", "body": "B", "ifVersion": {"card": 1}}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["code"], "if_version_unknown");
}

#[tokio::test]
async fn bad_bodies_are_refused() {
    let s = seeded().await;
    for (i, (body, path)) in [
        (json!({"body": "B"}), "/title"),
        (json!({"title": " ", "body": "B"}), "/title"),
        (json!({"title": "T"}), "/body"),
        (json!({"title": "T", "body": " \n"}), "/body"),
        (json!({"title": "T", "body": 3}), "/body"),
        (json!({"title": "T", "body": "B", "ref": ""}), "/ref"),
        (
            json!({"title": "T", "body": "B", "ref": "\u{200b}"}),
            "/ref",
        ),
        (
            json!({"title": "T", "body": "B", "ref": "r".repeat(201)}),
            "/ref",
        ),
        (json!({"title": "T", "body": "b".repeat(100_001)}), "/body"),
        (
            json!({"title": "T", "body": "B", "supersedes": 13}),
            "/supersedes",
        ),
        (json!({"title": "T", "body": "B", "card": "A1"}), "/card"),
        (
            json!({"title": "T", "body": "B", "ifVersion": 1}),
            "/ifVersion",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let key = format!("b{i}");
        let (status, err) = post(&s, &key, body.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {err}");
        assert_eq!(err["code"], "field_invalid", "{body}");
        assert_eq!(err["detail"]["path"], path, "{body}");
    }
    let (status, err) = post(&s, "x", json!([])).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(event_count(&s).await, 0);
}

#[tokio::test]
async fn an_edit_supersedes_the_decision_with_a_new_one() {
    let s = seeded().await;
    let (status, out) = patch(
        &s,
        "13",
        "w1",
        json!({"body": "fixed", "ref": null, "ifVersion": {"plan": 1}}),
    )
    .await;
    assert_eq!(
        (status, out.clone()),
        (StatusCode::OK, json!({"id": 16, "ord": 5, "version": 2}))
    );
    let all = list(&s).await;
    // The old decision is kept as it was and points at the new one.
    assert_eq!(all[2]["body"], "free body");
    assert_eq!(all[2]["ref"], "notes #3");
    assert_eq!(all[2]["superseded_by"], 16);
    // The new one takes what the edit leaves out from the old one.
    assert_eq!(all[4]["title"], "Free");
    assert_eq!(all[4]["body"], "fixed");
    assert_eq!(all[4]["ref"], Value::Null);
    assert_eq!(all[4]["card"], Value::Null);
    assert_ne!(all[4]["decided_at"], "2026-12-03T00:00:00.000Z");
    assert_eq!(
        s.payloads().await.last().unwrap(),
        &json!({"op": "decision_add", "id": 16, "ord": 5, "supersedes": 13})
    );
    // The plan read shows only the decision in force.
    let (_, plan) = s.get("/api/v1/plans/demo/p1", &s.owner).await;
    let bodies: Vec<&str> = plan["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["body"].as_str().unwrap())
        .collect();
    assert_eq!(bodies, ["card body", "other body", "fixed"]);
    // A replay answers the same.
    let (status, again) = patch(
        &s,
        "13",
        "w1",
        json!({"body": "fixed", "ref": null, "ifVersion": {"plan": 1}}),
    )
    .await;
    assert_eq!((status, again), (StatusCode::OK, out));
    // An edit that changes nothing adds nothing.
    let (status, out) = patch(
        &s,
        "16",
        "w2",
        json!({"title": "Free", "body": "fixed", "ifVersion": {"plan": 2}}),
    )
    .await;
    assert_eq!(
        (status, out),
        (StatusCode::OK, json!({"id": 16, "ord": 5, "version": 2}))
    );
    assert_eq!(event_count(&s).await, 1);
    // Even then a stale version is refused.
    let (status, err) = patch(
        &s,
        "16",
        "w2b",
        json!({"title": "Free", "ifVersion": {"plan": 1}}),
    )
    .await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::CONFLICT, json!("version_conflict"))
    );
    // The superseded decision is locked; supersede the one in force instead.
    let (status, err) = patch(
        &s,
        "13",
        "w3",
        json!({"title": "X", "ifVersion": {"plan": 2}}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(err["code"], "decision_locked");
    assert_eq!(err["detail"], json!({"superseded_by": 16}));
    // Bad values are refused at their path.
    for (i, (body, path)) in [
        (json!({"title": "", "ifVersion": {"plan": 2}}), "/title"),
        (json!({"body": "", "ifVersion": {"plan": 2}}), "/body"),
        (json!({"ref": 3, "ifVersion": {"plan": 2}}), "/ref"),
        (
            json!({"supersedes": 11, "ifVersion": {"plan": 2}}),
            "/supersedes",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let key = format!("b{i}");
        let (status, err) = patch(&s, "16", &key, body.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {err}");
        assert_eq!(err["detail"]["path"], path, "{body}");
    }
    assert_eq!(version(&s).await, 2);
}

#[tokio::test]
async fn an_edit_needs_the_version_and_a_decision_of_its_own() {
    let s = seeded().await;
    let (status, err) = patch(&s, "13", "w1", json!({"title": "X"})).await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::BAD_REQUEST, json!("if_version_missing"))
    );
    let (status, err) = patch(
        &s,
        "13",
        "w2",
        json!({"title": "X", "ifVersion": {"plan": 9}}),
    )
    .await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::CONFLICT, json!("version_conflict"))
    );
    // A card's decisions are the card's to manage, superseded or not.
    for id in ["11", "12", "14"] {
        let (status, err) =
            patch(&s, id, id, json!({"title": "X", "ifVersion": {"plan": 1}})).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{id}: {err}");
        assert_eq!(err["code"], "decision_locked", "{id}");
        assert_eq!(err["detail"], json!({"card": true}), "{id}");
    }
    // Unknown ids, and ids of another plan's decisions, are not found.
    for id in ["99", "15", "0", "x", "013", "-13"] {
        let (status, err) = patch(
            &s,
            id,
            &format!("n{id}"),
            json!({"title": "X", "ifVersion": {"plan": 1}}),
        )
        .await;
        assert_eq!(
            (status, err["code"].clone()),
            (StatusCode::NOT_FOUND, json!("not_found")),
            "{id}"
        );
    }
    // A plan that does not exist is not found.
    let (status, err) = s
        .send(
            "POST",
            "/api/v1/plans/demo/nope/decisions",
            Some(&s.owner),
            Some("np"),
            Some(json!({"title": "T", "body": "B"})),
        )
        .await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::NOT_FOUND, json!("not_found"))
    );
    let (status, err) = s
        .send(
            "PATCH",
            "/api/v1/plans/demo/nope/decisions/13",
            Some(&s.owner),
            Some("np2"),
            Some(json!({"title": "X", "ifVersion": {"plan": 1}})),
        )
        .await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::NOT_FOUND, json!("not_found"))
    );
    assert_eq!(version(&s).await, 1);
    assert_eq!(event_count(&s).await, 0);
}

#[tokio::test]
async fn only_the_owner_writes_and_an_archived_plan_takes_no_decisions() {
    let s = seeded().await;
    let (status, err) = s
        .send(
            "POST",
            LIST,
            Some(SESSION),
            Some("w1"),
            Some(json!({"title": "T", "body": "B"})),
        )
        .await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::FORBIDDEN, json!("out_of_scope"))
    );
    let (status, err) = s
        .send(
            "PATCH",
            &format!("{LIST}/13"),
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
    // A session is refused before the archived plan is.
    let (status, err) = s
        .send(
            "POST",
            LIST,
            Some(SESSION),
            Some("w5"),
            Some(json!({"title": "T", "body": "B"})),
        )
        .await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::FORBIDDEN, json!("out_of_scope"))
    );
    // The archived plan refuses before the body or the id is looked at.
    let (status, err) = post(&s, "w3", json!({"title": 3})).await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::UNPROCESSABLE_ENTITY, json!("plan_archived"))
    );
    let (status, err) = patch(&s, "99", "w4", json!({})).await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::UNPROCESSABLE_ENTITY, json!("plan_archived"))
    );
    // It still lists its decisions.
    assert_eq!(list(&s).await.as_array().unwrap().len(), 4);
    assert_eq!(event_count(&s).await, 0);
}

#[tokio::test]
async fn a_decision_can_be_superseded_by_another_one_of_the_plan() {
    let s = seeded().await;
    // 16 (number 5) superseded by 17 (6); 18 (7), A1's decision now, superseding 12;
    // 20 (8) superseded by 13, and 21 (9) by 20.
    exec(
        &s,
        "INSERT INTO decision (id, plan_id, ord, title, body, card_id, superseded_by) VALUES
           (16, 1, 5, 'Gone', 'gone body', NULL, 17), (17, 1, 6, 'Now', 'now body', NULL, NULL),
           (18, 1, 7, 'Again', 'again body', 1, NULL), (20, 1, 8, 'X', 'x', NULL, 13),
           (21, 1, 9, 'Y', 'y', NULL, 20);
         UPDATE decision SET superseded_by = 18 WHERE id = 12",
    )
    .await;
    for (i, (body, path)) in [
        (json!({"superseded_by": 13}), "/superseded_by"),
        (json!({"superseded_by": 15}), "/superseded_by"),
        (json!({"superseded_by": 99}), "/superseded_by"),
        (json!({"superseded_by": "18"}), "/superseded_by"),
        (json!({"superseded_by": null}), "/superseded_by"),
        // 20, and 21 through 20, are superseded by 13: a loop.
        (json!({"superseded_by": 20}), "/superseded_by"),
        (json!({"superseded_by": 21}), "/superseded_by"),
        (json!({"superseded_by": 18, "title": "T"}), "/title"),
        (json!({"superseded_by": 18, "ref": null}), "/ref"),
        (json!({"superseded_by": 18, "body": "b"}), "/body"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut body = body;
        body["ifVersion"] = json!({"plan": 1});
        let (status, err) = patch(&s, "13", &format!("b{i}"), body.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {err}");
        assert_eq!(err["code"], "field_invalid", "{body}");
        assert_eq!(err["detail"]["path"], path, "{body}");
    }
    let (status, err) = patch(&s, "13", "v1", json!({"superseded_by": 14})).await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::BAD_REQUEST, json!("if_version_missing"))
    );
    let (status, err) = patch(
        &s,
        "13",
        "v2",
        json!({"superseded_by": 14, "ifVersion": {"plan": 0}}),
    )
    .await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::CONFLICT, json!("version_conflict"))
    );
    // A reopened card's decision may supersede one with no source card.
    let (status, out) = patch(
        &s,
        "13",
        "w1",
        json!({"superseded_by": 14, "ifVersion": {"plan": 1}}),
    )
    .await;
    assert_eq!(
        (status, out),
        (StatusCode::OK, json!({"id": 14, "ord": 4, "version": 2}))
    );
    assert_eq!(list(&s).await[2]["superseded_by"], json!(14));
    assert_eq!(
        s.payloads().await.last().unwrap(),
        &json!({"op": "decision_supersede", "id": 13, "by": 14})
    );
    // So may an older decision that is itself superseded.
    let (status, out) = patch(
        &s,
        "17",
        "w2",
        json!({"superseded_by": 12, "ifVersion": {"plan": 2}}),
    )
    .await;
    assert_eq!(
        (status, out),
        (StatusCode::OK, json!({"id": 12, "ord": 2, "version": 3}))
    );
    // A superseded decision, even naming the one that supersedes it, or a card's
    // decision is locked.
    for (id, by, detail) in [
        ("13", 14, json!({"superseded_by": 14})),
        ("13", 18, json!({"superseded_by": 14})),
        // Locked comes before the loop 20 would make.
        ("13", 20, json!({"superseded_by": 14})),
        ("18", 21, json!({"card": true})),
    ] {
        let (status, err) = patch(
            &s,
            id,
            &format!("l{id}-{by}"),
            json!({"superseded_by": by, "ifVersion": {"plan": 3}}),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{id}: {err}");
        assert_eq!(
            (err["code"].clone(), err["detail"].clone()),
            (json!("decision_locked"), detail),
            "{id}"
        );
    }
    // Sessions do not write.
    let (status, err) = s
        .send(
            "PATCH",
            &format!("{LIST}/21"),
            Some(SESSION),
            Some("s1"),
            Some(json!({"superseded_by": 18, "ifVersion": {"plan": 3}})),
        )
        .await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::FORBIDDEN, json!("out_of_scope"))
    );
    assert_eq!(version(&s).await, 3);
}
