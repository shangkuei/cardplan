//! One plan: `GET /api/v1/plans/{project}/{plan}`.

mod common;

use axum::http::StatusCode;
use common::{SESSION, server};
use serde_json::json;

/// p1 gains settings, three lanes (two at the same order), a phase, two links, a milestone waiting on A1, B1 (a
/// card of p2, which the session can't read) and a card of another project, and
/// four decisions: a free one, one from A1 that was reopened, one from B1, and a
/// superseded one.
async fn detailed() -> common::Server {
    let s = server().await;
    for sql in [
        "UPDATE plan SET kicker = 'K', lede = 'L', revision = 'r2', lane_label = 'Order',
           preamble = 'pre', version = 4 WHERE id = 1",
        "INSERT INTO lane (plan_id, key, title, note, ord) VALUES
           (1, 'c', 'Third', NULL, 2), (1, 'b', 'Second', NULL, 2), (1, 'a', 'First', 'n', 1)",
        "INSERT INTO phase (plan_id, key, title, note, ord) VALUES (1, 'read', 'Read', NULL, 1)",
        "INSERT INTO plan_link (plan_id, ord, label, url) VALUES
           (1, 2, 'Two', 'https://example.com/2'), (1, 1, 'One', 'https://example.com/1')",
        "INSERT INTO milestone (id, plan_id, code, title, body, lane_key) VALUES
           (3, 1, 'M0', 'Added last', NULL, NULL), (1, 1, 'M1', 'Device test', 'body', 'a'),
           (2, 2, 'M9', 'Other plan', NULL, NULL)",
        "INSERT INTO card (id, title, fields) VALUES
           (7, 'Z1', '{\"code\": {\"_v\": 1, \"value\": \"Z1\"}, \"plan\": {\"_v\": 1, \"project_id\": 2, \"plan_id\": 3},
             \"type\": {\"_v\": 1, \"name\": \"code\"}, \"workflow\": {\"_v\": 1, \"state\": \"todo\"},
             \"lifecycle\": {\"_v\": 1}, \"links\": {\"_v\": 1, \"items\": []},
             \"audit\": {\"updated_at\": \"2026-12-10T08:00:00.000Z\"}}')",
        "INSERT INTO milestone_dep (milestone_id, card_id) VALUES (1, 7), (1, 2), (1, 1), (2, 1)",
        "INSERT INTO decision (id, plan_id, ord, title, body, decided_at, ref, card_id, reopened_at,
           superseded_by) VALUES
           (3, 1, 3, 'New', 'b3', NULL, NULL, 2, NULL, NULL),
           (1, 1, 1, 'Free', 'b1', '2026-12-01T00:00:00.000Z', 'd-1', NULL, NULL, NULL),
           (2, 1, 2, 'From A1', 'b2', NULL, NULL, 1, '2026-12-11T00:00:00.000Z', NULL),
           (4, 1, 4, 'Old', 'b4', NULL, NULL, NULL, NULL, 3)",
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    s
}

#[tokio::test]
async fn a_plan_shows_its_settings_sections_milestones_decisions_and_cards() {
    let s = detailed().await;
    let (status, plan) = s.get("/api/v1/plans/demo/p1", &s.owner).await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    assert_eq!(
        plan["plan"],
        json!({
            "project": "demo", "slug": "p1", "title": "P1", "kicker": "K", "lede": "L",
            "revision": "r2", "workflows": {"default": "merge"}, "lane_label": "Order",
            "preamble": "pre", "op_preamble": null, "status": "active", "version": 4,
            "created_at": "t", "updated_at": "t",
        })
    );
    assert_eq!(
        plan["lanes"],
        json!([
            {"key": "a", "title": "First", "note": "n"},
            {"key": "b", "title": "Second", "note": null},
            {"key": "c", "title": "Third", "note": null},
        ])
    );
    assert_eq!(
        plan["phases"],
        json!([{"key": "read", "title": "Read", "note": null}])
    );
    assert_eq!(
        plan["links"],
        json!([
            {"label": "One", "url": "https://example.com/1"},
            {"label": "Two", "url": "https://example.com/2"},
        ])
    );
    // Milestones in the order they were added; deps by card id: A1, B1, and Z1 of
    // another project, which shows as no card.
    assert_eq!(
        plan["milestones"],
        json!([
            {"code": "M1", "title": "Device test", "body": "body", "lane": "a",
             "deps": ["A1", "B1", null]},
            {"code": "M0", "title": "Added last", "body": null, "lane": null, "deps": []},
        ])
    );
    assert_eq!(
        plan["decisions"],
        json!([
            {"title": "Free", "body": "b1", "decided_at": "2026-12-01T00:00:00.000Z", "ref": "d-1",
             "card": null, "reopened": false},
            {"title": "From A1", "body": "b2", "decided_at": null, "ref": null,
             "card": "A1", "reopened": true},
            {"title": "New", "body": "b3", "decided_at": null, "ref": null,
             "card": "B1", "reopened": false},
        ])
    );
    let (_, listed) = s.get("/api/v1/plans/demo/p1/cards", &s.owner).await;
    assert_eq!(plan["cards"], listed["cards"]);
}

#[tokio::test]
async fn an_empty_plan_shows_empty_lists() {
    let s = server().await;
    let (status, plan) = s.get("/api/v1/plans/demo/p2", &s.owner).await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    assert_eq!(plan["plan"]["workflows"]["default"], "deferrable");
    assert_eq!(plan["plan"]["lane_label"], "波次");
    assert_eq!(plan["plan"]["version"], 1);
    for key in ["lanes", "phases", "links", "milestones", "decisions"] {
        assert_eq!(plan[key], json!([]), "{key}");
    }
    assert_eq!(plan["cards"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn a_plan_read_follows_the_read_scope() {
    let s = detailed().await;
    let (status, plan) = s.get("/api/v1/plans/demo/p1", SESSION).await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    // B1 is in a plan the session can't read.
    assert_eq!(
        plan["milestones"][0]["deps"],
        json!(["A1", {"hidden": true}, null])
    );
    assert_eq!(plan["decisions"][2]["card"], json!({"hidden": true}));
    let (_, listed) = s.get("/api/v1/plans/demo/p1/cards", SESSION).await;
    assert_eq!(plan["cards"], listed["cards"]);
    for uri in [
        "/api/v1/plans/demo/p2",
        "/api/v1/plans/demo/nope",
        "/api/v1/plans/other/x",
    ] {
        let (status, err) = s.get(uri, SESSION).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {err}");
        assert_eq!(err["code"], "out_of_scope", "{uri}");
    }
    for uri in ["/api/v1/plans/demo/nope", "/api/v1/plans/nope/p1"] {
        let (status, err) = s.get(uri, &s.owner).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}: {err}");
        assert_eq!(err["code"], "not_found", "{uri}");
    }
}

#[tokio::test]
async fn an_archived_plan_is_readable_and_queries_are_refused() {
    let s = server().await;
    sqlx::query("UPDATE plan SET status = 'archived' WHERE id = 2")
        .execute(s.store.pool())
        .await
        .unwrap();
    let (status, plan) = s.get("/api/v1/plans/demo/p2", &s.owner).await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    assert_eq!(plan["plan"]["status"], "archived");
    let (status, err) = s.get("/api/v1/plans/demo/p2?x=1", &s.owner).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(err["detail"]["path"], "?x");
}
