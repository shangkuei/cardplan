//! Card reads: `GET /api/v1/plans/{project}/{plan}/cards` and `GET /api/v1/cards/{project}/{code}`.

mod common;

use axum::http::StatusCode;
use cardplan_server::store::AdminStore;
use common::{SESSION, Server, server};
use serde_json::{Value, json};

/// The fixture plus `extra.model` and `extra.n` marked x-indexed, and in p1: A2 (waits on
/// A1, lane `l1`, claimed), A3 (merged into A1), A4 (archived, `doing`) and O1 (type `op`,
/// `extra` cleared to a tombstone).
async fn cards() -> Server {
    let s = server().await;
    for sql in [
        r#"UPDATE schema_def SET body = '{"properties": {"model": {"type": "string", "x-indexed": true},
             "n": {"type": "number", "x-indexed": true}, "k": {"type": "integer", "x-indexed": true},
             "flag": {"type": "boolean", "x-indexed": true},
             "tags": {"type": "array", "items": {"type": "string"}, "x-indexed": true}, "other": {"type": "string"}}}'
           WHERE name = 'extra'"#,
        r#"INSERT INTO card (id, code, title, fields) VALUES
             (3, 'A2', 'A2', '{"plan": {"_v": 1, "project_id": 1, "plan_id": 1, "lane": "l1"},
               "type": {"_v": 1, "name": "code"},
               "workflow": {"_v": 2, "state": "todo", "claim_hash": "h", "claimed_at": "2026-12-10T08:00:00.000Z"},
               "lifecycle": {"_v": 1}, "links": {"_v": 2, "items": [{"to": 1, "kind": "start"}]},
               "extra": {"_v": 3, "model": "m2", "n": 1, "k": 2, "flag": true, "tags": ["a", "b "]},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}'),
             (4, 'A3', 'A3', '{"plan": {"_v": 1, "project_id": 1, "plan_id": 1},
               "type": {"_v": 1, "name": "code"}, "workflow": {"_v": 1, "state": "todo"},
               "lifecycle": {"_v": 2, "merged_into": 1}, "links": {"_v": 1, "items": []},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}'),
             (5, 'A4', 'A4', '{"plan": {"_v": 1, "project_id": 1, "plan_id": 1},
               "type": {"_v": 1, "name": "code"}, "workflow": {"_v": 1, "state": "doing"},
               "lifecycle": {"_v": 2, "archived_at": "2026-12-10T09:00:00.000Z"},
               "links": {"_v": 1, "items": [{"to": 3, "kind": "finish"}]},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}'),
             (6, 'O1', 'O1', '{"plan": {"_v": 1, "project_id": 1, "plan_id": 1},
               "type": {"_v": 1, "name": "op"}, "workflow": {"_v": 1, "state": "todo"},
               "lifecycle": {"_v": 1}, "links": {"_v": 1, "items": []}, "extra": {"_v": 2},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}')"#,
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    let indexed = |head: &cardplan_server::store::CardHead| {
        if head.type_name == "code" {
            vec![
                "extra.k".to_owned(),
                "extra.model".to_owned(),
                "extra.n".to_owned(),
                "extra.flag".to_owned(),
                "extra.tags".to_owned(),
            ]
        } else {
            vec![]
        }
    };
    s.store.rebuild_index(&indexed).await.unwrap();
    s
}

fn codes(list: &Value) -> Vec<&str> {
    list["cards"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["code"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn a_plan_lists_its_cards_as_clients_see_them() {
    let s = cards().await;
    let (status, list) = s.get("/api/v1/plans/demo/p1/cards", &s.owner).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(codes(&list), ["A1", "A2", "A3", "A4", "O1"]);
    let a2 = &list["cards"][1];
    assert_eq!(
        *a2,
        json!({
            "id": 3,
            "code": "A2",
            "title": "A2",
            "fields": {
                "plan": {"project_id": 1, "plan_id": 1, "lane": "l1"},
                "type": {"name": "code"},
                "workflow": {"state": "todo", "claimed": true, "claimed_at": "2026-12-10T08:00:00.000Z"},
                "lifecycle": {},
                "links": {"items": [{"to": "A1", "kind": "start"}]},
                "extra": {"model": "m2", "n": 1, "k": 2, "flag": true, "tags": ["a", "b "]},
                "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}
            },
            "versions": {"title": 1, "plan": 1, "type": 1, "workflow": 2, "lifecycle": 1,
                         "links": 2, "extra": 3},
            "readiness": "wait",
            "waits_on": ["A1"]
        })
    );
    // Merge targets show as codes; a merged card is closed.
    let a3 = &list["cards"][2];
    assert_eq!(a3["fields"]["lifecycle"], json!({"merged_into": "A1"}));
    assert_eq!(a3["readiness"], "closed");
    assert_eq!(list["cards"][3]["readiness"], "doing");
    assert_eq!(list["cards"][0]["readiness"], "ready");
    assert_eq!(list["cards"][0]["fields"]["workflow"]["claimed"], false);
    // A tombstone is not listed as a field, only as a version.
    let o1 = &list["cards"][4];
    assert!(o1["fields"].get("extra").is_none(), "{o1}");
    assert_eq!(o1["versions"]["extra"], 2);
}

#[tokio::test]
async fn filters_narrow_the_listing() {
    let s = cards().await;
    for (query, expected) in [
        ("state=doing", vec!["A4"]),
        ("type=op", vec!["O1"]),
        ("readiness=ready", vec!["A1", "O1"]),
        ("readiness=wait", vec!["A2"]),
        ("f.extra.model=m2", vec!["A2"]),
        ("f.links.start=A1", vec!["A2"]),
        ("f.links.finish=A2", vec!["A4"]),
        ("f.lifecycle.merged_into=A1", vec!["A3"]),
        ("f.plan.lane=l1", vec!["A2"]),
        // Numbers match by value, not spelling.
        ("f.extra.n=1.0", vec!["A2"]),
        ("f.extra.k=2.0", vec!["A2"]),
        ("f.extra.k=2", vec!["A2"]),
        ("f.extra.flag=true", vec!["A2"]),
        ("f.extra.flag=false", vec![]),
        ("f.extra.tags=a", vec!["A2"]),
        ("f.extra.tags=c", vec![]),
        // String values are matched as written, spaces included.
        ("f.extra.tags=b%20", vec!["A2"]),
        ("f.extra.tags=b", vec![]),
        ("f.extra.model=m2&state=todo&f.links.start=A1", vec!["A2"]),
        ("f.extra.model=m2&state=doing", vec![]),
        // A code that names no card matches nothing.
        ("f.links.start=ZZ9", vec![]),
    ] {
        let (status, list) = s
            .get(&format!("/api/v1/plans/demo/p1/cards?{query}"), &s.owner)
            .await;
        assert_eq!(status, StatusCode::OK, "{query}: {list}");
        assert_eq!(codes(&list), expected, "{query}");
    }
}

#[tokio::test]
async fn only_indexed_paths_filter() {
    let s = cards().await;
    for query in [
        "f.extra.other=x",
        "f.extra.missing=x",
        "f.title=A1",
        "f.workflow.state=todo",
        "f.links=1",
        "f.=x",
    ] {
        let (status, err) = s
            .get(&format!("/api/v1/plans/demo/p1/cards?{query}"), &s.owner)
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {err}");
        assert_eq!(err["code"], "field_not_indexed", "{query}");
        let path = query.split('=').next().unwrap().trim_start_matches("f.");
        assert_eq!(err["detail"]["path"], path, "{query}");
    }
    for (query, path) in [
        ("f.extra.n=abc", "?f.extra.n"),
        ("f.extra.k=2.5", "?f.extra.k"),
        ("f.extra.flag=yes", "?f.extra.flag"),
        ("f.extra.n=%201", "?f.extra.n"),
        // Every filter is checked, even after one that can match nothing.
        ("f.links.start=ZZ9&f.extra.n=abc", "?f.extra.n"),
        ("readiness=soon", "?readiness"),
        ("color=red", "?color"),
        ("state=todo&state=doing", "?state"),
        ("f.extra.model=m1&f.extra.model=m2", "?f.extra.model"),
        ("color=red&color=blue", "?color"),
    ] {
        let (status, err) = s
            .get(&format!("/api/v1/plans/demo/p1/cards?{query}"), &s.owner)
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{query}: {err}");
        assert_eq!(err["code"], "field_invalid", "{query}");
        assert_eq!(err["detail"]["path"], path, "{query}");
    }
}

#[tokio::test]
async fn card_reads_follow_the_read_scope() {
    let s = cards().await;
    let (status, list) = s.get("/api/v1/plans/demo/p1/cards", SESSION).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(codes(&list).len(), 5);
    for uri in [
        "/api/v1/plans/demo/p2/cards",
        "/api/v1/plans/other/x/cards",
        "/api/v1/plans/nope/p1/cards",
        "/api/v1/cards/demo/B1",
        "/api/v1/cards/other/A1",
    ] {
        let (status, err) = s.get(uri, SESSION).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {err}");
        assert_eq!(err["code"], "out_of_scope", "{uri}");
    }
    for uri in [
        "/api/v1/plans/demo/nope/cards",
        "/api/v1/plans/nope/p1/cards",
        "/api/v1/cards/demo/ZZ9",
        "/api/v1/cards/nope/A1",
    ] {
        let (status, err) = s.get(uri, &s.owner).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}: {err}");
        assert_eq!(err["code"], "not_found", "{uri}");
    }
    // A session cannot tell a missing card from one outside its plans.
    let (status, err) = s.get("/api/v1/cards/demo/ZZ9", SESSION).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{err}");
}

#[tokio::test]
async fn one_card_shows_what_it_blocks_and_its_behaviours() {
    let s = cards().await;
    sqlx::query(
        r#"UPDATE schema_def SET body = '{"types": {"code": {"schemas": ["extra"],
             "behaviours": ["pr_on_review"]}, "op": {"schemas": []}}}' WHERE name = 'type'"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (status, card) = s.get("/api/v1/cards/demo/A1", SESSION).await;
    assert_eq!(status, StatusCode::OK, "{card}");
    assert_eq!(card["code"], "A1");
    // Readiness is for listings.
    assert!(card.get("readiness").is_none() && card.get("waits_on").is_none());
    // A2 waits on A1 through a start link; A3's merge is not a block.
    assert_eq!(card["blocks"], json!([{"ref": "demo/A2", "kind": "start"}]));
    assert_eq!(card["behaviours"], json!(["pr_on_review"]));
    let (status, card) = s.get("/api/v1/cards/demo/A2", &s.owner).await;
    assert_eq!(status, StatusCode::OK, "{card}");
    // A4 links to A2 through a finish link but is archived, so it blocks nothing.
    assert_eq!(card["blocks"], json!([]));
    assert!(card["fields"]["workflow"].get("claim_hash").is_none());
    sqlx::query(
        r#"UPDATE card SET fields = json_remove(fields, '$.lifecycle.archived_at')
           WHERE code = 'A4'"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (_, card) = s.get("/api/v1/cards/demo/A2", &s.owner).await;
    assert_eq!(
        card["blocks"],
        json!([{"ref": "demo/A4", "kind": "finish"}])
    );
    // Once A1 is done nothing waits on it through a start link.
    sqlx::query(
        r#"UPDATE card SET fields = json_set(fields, '$.workflow.state', 'merged')
           WHERE code = 'A1'"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (_, card) = s.get("/api/v1/cards/demo/A1", &s.owner).await;
    assert_eq!(card["blocks"], json!([]));
    let (status, card) = s.get("/api/v1/cards/demo/O1", &s.owner).await;
    assert_eq!(status, StatusCode::OK, "{card}");
    assert_eq!(card["behaviours"], json!([]));
    // Query parameters are refused.
    let (status, err) = s.get("/api/v1/cards/demo/A1?full=1", &s.owner).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
}

#[tokio::test]
async fn cards_outside_a_sessions_plans_are_hidden() {
    let s = cards().await;
    // B1 (p2) waits on A1; A2 also waits on B1; A5 is merged into B1.
    for sql in [
        r#"UPDATE card SET fields = json_set(fields, '$.links.items',
             json('[{"to": 1, "kind": "start"}]')) WHERE code = 'B1'"#,
        r#"UPDATE card SET fields = json_set(fields, '$.links.items',
             json('[{"to": 1, "kind": "start"}, {"to": 2, "kind": "start"}]')) WHERE code = 'A2'"#,
        r#"INSERT INTO card (id, code, title, fields) VALUES
             (7, 'A5', 'A5', '{"plan": {"_v": 1, "project_id": 1, "plan_id": 1},
               "type": {"_v": 1, "name": "op"}, "workflow": {"_v": 1, "state": "todo"},
               "lifecycle": {"_v": 2, "merged_into": 2}, "links": {"_v": 1, "items": []},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}')"#,
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    let indexed = |_: &cardplan_server::store::CardHead| vec![];
    s.store.rebuild_index(&indexed).await.unwrap();

    let (status, card) = s.get("/api/v1/cards/demo/A1", SESSION).await;
    assert_eq!(status, StatusCode::OK, "{card}");
    assert_eq!(
        card["blocks"],
        json!([{"hidden": true, "kind": "start"}, {"ref": "demo/A2", "kind": "start"}])
    );
    let (status, card) = s.get("/api/v1/cards/demo/A2", SESSION).await;
    assert_eq!(status, StatusCode::OK, "{card}");
    assert_eq!(
        card["fields"]["links"]["items"],
        json!([{"to": "A1", "kind": "start"}, {"hidden": true, "kind": "start"}])
    );
    let (_, list) = s.get("/api/v1/plans/demo/p1/cards", SESSION).await;
    let a2 = &list["cards"][1];
    assert_eq!(a2["code"], "A2");
    assert_eq!(a2["waits_on"], json!(["A1", {"hidden": true}]));
    let (status, card) = s.get("/api/v1/cards/demo/A5", SESSION).await;
    assert_eq!(status, StatusCode::OK, "{card}");
    assert_eq!(
        card["fields"]["lifecycle"]["merged_into"],
        json!({"hidden": true})
    );
    // Owners see every code.
    let (_, card) = s.get("/api/v1/cards/demo/A1", &s.owner).await;
    assert_eq!(
        card["blocks"],
        json!([{"ref": "demo/B1", "kind": "start"}, {"ref": "demo/A2", "kind": "start"}])
    );
    let (_, list) = s.get("/api/v1/plans/demo/p1/cards", &s.owner).await;
    assert_eq!(list["cards"][1]["waits_on"], json!(["A1", "B1"]));
    // A filter naming a card outside the session's plans matches nothing.
    let (_, list) = s
        .get("/api/v1/plans/demo/p1/cards?f.links.start=B1", &s.owner)
        .await;
    assert_eq!(codes(&list), vec!["A2"]);
    let (status, list) = s
        .get("/api/v1/plans/demo/p1/cards?f.links.start=B1", SESSION)
        .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["cards"], json!([]));
}

#[tokio::test]
async fn references_to_no_card_show_as_null() {
    let s = cards().await;
    sqlx::query(
        r#"UPDATE card SET fields = json_set(fields, '$.lifecycle.merged_into', 99,
             '$.links.items', json('[{"to": 99, "kind": "start"}]')) WHERE code = 'A3'"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (status, card) = s.get("/api/v1/cards/demo/A3", &s.owner).await;
    assert_eq!(status, StatusCode::OK, "{card}");
    assert_eq!(card["fields"]["lifecycle"]["merged_into"], Value::Null);
    assert_eq!(
        card["fields"]["links"]["items"],
        json!([{"to": null, "kind": "start"}])
    );
    // A start link to no card leaves readiness unknown.
    let (_, list) = s.get("/api/v1/plans/demo/p1/cards", &s.owner).await;
    assert_eq!(list["cards"][2]["code"], "A3");
    assert_eq!(list["cards"][2]["readiness"], Value::Null);
    assert_eq!(list["cards"][2]["waits_on"], json!([]));
    // So does a start link with no target at all, on an open card.
    sqlx::query(
        r#"UPDATE card SET fields = json_set(fields, '$.links.items',
             json('[{"kind": "start"}]')) WHERE code = 'O1'"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (_, list) = s
        .get("/api/v1/plans/demo/p1/cards?readiness=ready", &s.owner)
        .await;
    assert_eq!(codes(&list), vec!["A1"]);
}

#[tokio::test]
async fn a_filter_on_a_schema_that_does_not_merge_is_not_indexed() {
    let s = cards().await;
    sqlx::query(
        r#"INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at)
             VALUES (1, 1, 'extra', '{"properties": 5}', 1, 't')"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (status, err) = s
        .get("/api/v1/plans/demo/p1/cards?f.extra.model=m2", &s.owner)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["code"], "field_not_indexed");
    assert_eq!(err["detail"]["path"], "extra.model");
    let (status, list) = s.get("/api/v1/plans/demo/p1/cards", &s.owner).await;
    assert_eq!(status, StatusCode::OK, "{list}");
}

#[tokio::test]
async fn a_done_decision_card_blocks_until_its_decision_is_valid() {
    let s = cards().await;
    for sql in [
        r#"UPDATE schema_def SET body = '{"types": {"code": {"schemas": ["extra"]},
             "op": {"schemas": [], "behaviours": ["decision_on_done"]}}}' WHERE name = 'type'"#,
        r#"UPDATE card SET fields = json_set(fields, '$.workflow.state', 'merged') WHERE code = 'O1'"#,
        r#"UPDATE card SET fields = json_set(fields, '$.links.items',
             json('[{"to": 1, "kind": "start"}, {"to": 6, "kind": "finish"}]')) WHERE code = 'A2'"#,
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    let indexed = |_: &cardplan_server::store::CardHead| vec![];
    s.store.rebuild_index(&indexed).await.unwrap();
    let (status, card) = s.get("/api/v1/cards/demo/O1", &s.owner).await;
    assert_eq!(status, StatusCode::OK, "{card}");
    assert_eq!(
        card["blocks"],
        json!([{"ref": "demo/A2", "kind": "finish"}])
    );
    sqlx::query(
        "INSERT INTO decision (plan_id, ord, title, body, card_id) VALUES (1, 1, 't', 'b', 6)",
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (_, card) = s.get("/api/v1/cards/demo/O1", &s.owner).await;
    assert_eq!(card["blocks"], json!([]));
}

#[tokio::test]
async fn a_card_with_bad_stored_data_does_not_fail_the_others() {
    let s = cards().await;
    // B1 (another plan) waits on A1 but its state is in no workflow.
    sqlx::query(
        r#"UPDATE card SET fields = json_set(fields, '$.workflow.state', 'legacy',
             '$.links.items', json('[{"to": 1, "kind": "start"}]')) WHERE code = 'B1'"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let indexed = |_: &cardplan_server::store::CardHead| vec![];
    s.store.rebuild_index(&indexed).await.unwrap();
    let (status, card) = s.get("/api/v1/cards/demo/A1", &s.owner).await;
    assert_eq!(status, StatusCode::OK, "{card}");
    assert_eq!(card["blocks"], json!([{"ref": "demo/A2", "kind": "start"}]));
    let (status, list) = s.get("/api/v1/plans/demo/p2/cards", &s.owner).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["cards"][0]["readiness"], Value::Null);

    // Now A1 itself: it and A2, which waits on it, have no readiness; the rest list.
    sqlx::query(
        r#"UPDATE card SET fields = json_set(fields, '$.workflow.state', 'legacy')
           WHERE code = 'A1'"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (status, list) = s.get("/api/v1/plans/demo/p1/cards", &s.owner).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(codes(&list), vec!["A1", "A2", "A3", "A4", "O1"]);
    assert_eq!(list["cards"][0]["readiness"], Value::Null);
    assert_eq!(list["cards"][1]["readiness"], Value::Null);
    assert_eq!(list["cards"][1]["waits_on"], json!([]));
    assert_eq!(list["cards"][2]["readiness"], "closed");
    let (_, list) = s
        .get("/api/v1/plans/demo/p1/cards?readiness=ready", &s.owner)
        .await;
    assert_eq!(codes(&list), vec!["O1"]);
    // What A1 blocks is unknown while its own state has no class.
    let (status, card) = s.get("/api/v1/cards/demo/A1", &s.owner).await;
    assert_eq!(status, StatusCode::OK, "{card}");
    assert_eq!(card["blocks"], Value::Null);
}

#[tokio::test]
async fn type_settings_that_do_not_parse_leave_reads_up() {
    let s = cards().await;
    for sql in [
        r#"UPDATE card SET fields = json_set(fields, '$.links.items',
             json('[{"to": 1, "kind": "start"}]')) WHERE code = 'B1'"#,
        r#"INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at)
             VALUES (1, 2, 'type', '{"types": 5}', 1, 't')"#,
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    let indexed = |_: &cardplan_server::store::CardHead| vec![];
    s.store.rebuild_index(&indexed).await.unwrap();
    // B1's plan settings do not parse, so B1 drops out of what A1 blocks.
    let (status, card) = s.get("/api/v1/cards/demo/A1", &s.owner).await;
    assert_eq!(status, StatusCode::OK, "{card}");
    assert_eq!(card["blocks"], json!([{"ref": "demo/A2", "kind": "start"}]));
    let (status, card) = s.get("/api/v1/cards/demo/B1", &s.owner).await;
    assert_eq!(status, StatusCode::OK, "{card}");
    assert_eq!(card["behaviours"], json!([]));
    assert_eq!(card["blocks"], Value::Null);
    let (status, list) = s.get("/api/v1/plans/demo/p2/cards", &s.owner).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(codes(&list), vec!["B1"]);
}

#[tokio::test]
async fn one_card_shows_its_live_numbers_and_recent_events() {
    let s = cards().await;
    for sql in [
        "INSERT INTO reservation (namespace, value, value_key, card_id, reserved_at, released_at)
           VALUES ('test', 'T2', 't2', 1, '2026-12-10T08:00:02.000Z', NULL),
                  ('test', 'T1', 't1', 1, '2026-12-10T08:00:01.000Z', NULL),
                  ('device', 'D1', 'd1', 1, '2026-12-10T08:00:03.000Z', NULL),
                  ('test', 'T0', 't0', 1, '2026-12-10T08:00:00.000Z', '2026-12-10T09:00:00.000Z'),
                  ('test', 'B9', 'b9', 2, '2026-12-10T08:00:00.000Z', NULL)",
        // 22 events on A1, one on A2 and one on the plan: A1 shows its latest 20.
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 22)
         INSERT INTO event (write_id, kind, project_id, plan_id, card_id, note, actor, via,
                            created_at)
           SELECT 'w' || i, 'content', 1, 1, 1, 'n' || i, 'owner', 'api',
                  printf('2026-12-10T08:%02d:00.000Z', i)
             FROM n",
        "INSERT INTO event (write_id, kind, project_id, plan_id, card_id, from_state, to_state,
                            note, pr_number, payload, actor, via, created_at)
           VALUES ('s1', 'status', 1, 1, 1, 'todo', 'review', 'up', 7, '{\"to\": 3}', 'sess',
                   'api', '2026-12-10T09:00:00.000Z'),
                  ('o1', 'status', 1, 1, 3, 'todo', 'doing', NULL, NULL, NULL, 'sess', 'api',
                   '2026-12-10T09:01:00.000Z'),
                  ('p1', 'plan', 1, 1, NULL, NULL, NULL, NULL, NULL, NULL, 'owner', 'api',
                   '2026-12-10T09:02:00.000Z')",
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    let (status, card) = s.get("/api/v1/cards/demo/A1", SESSION).await;
    assert_eq!(status, StatusCode::OK, "{card}");
    // Released numbers and other cards' numbers stay out.
    assert_eq!(
        card["reserved"],
        json!({"device": ["D1"], "test": ["T1", "T2"]})
    );
    let mut events = card["events"].as_array().unwrap().clone();
    assert_eq!(events.len(), 20, "{card}");
    // Newest first, by event id.
    let ids: Vec<i64> = events.iter().map(|e| e["id"].as_i64().unwrap()).collect();
    assert!(ids.windows(2).all(|w| w[0] > w[1]), "{ids:?}");
    for e in &mut events {
        e.as_object_mut().unwrap().remove("id");
    }
    assert_eq!(
        events[0],
        json!({"kind": "status", "created_at": "2026-12-10T09:00:00.000Z", "actor": "sess",
               "via": "api", "from_state": "todo", "to_state": "review", "note": "up",
               "pr": 7})
    );
    assert_eq!(
        events[1],
        json!({"kind": "content", "created_at": "2026-12-10T08:22:00.000Z", "actor": "owner",
               "via": "api", "from_state": null, "to_state": null, "note": "n22", "pr": null})
    );
    assert_eq!(events[19]["note"], "n4");
    // A card with no numbers or events shows them empty.
    let (_, card) = s.get("/api/v1/cards/demo/A4", &s.owner).await;
    assert_eq!(card["reserved"], json!({}));
    assert_eq!(card["events"], json!([]));
}
