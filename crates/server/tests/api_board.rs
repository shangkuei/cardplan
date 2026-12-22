//! `GET /api/v1/next` and `GET /api/v1/blocked`: the cards that can start, and the
//! cards that wait or are in progress, across the plans a caller reads.

mod common;

use axum::http::StatusCode;
use cardplan_server::store::AdminStore;
use common::{SESSION, Server, follow, server};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;

/// A card row for `INSERT INTO card`: `plan` is the plan id, `extra` the JSON of `lane`,
/// `phase`, state, links and lifecycle beyond the defaults.
fn card(id: i64, code: &str, plan: i64, kind: &str, state: &str, extra: &str) -> String {
    format!(
        r#"({id}, 'Title {code}', json_patch('{{"code": {{"_v": 1, "value": "{code}"}}, "plan": {{"_v": 1, "project_id": 1, "plan_id": {plan}}},
             "type": {{"_v": 1, "name": "{kind}"}}, "workflow": {{"_v": 1, "state": "{state}"}},
             "lifecycle": {{"_v": 1}}, "links": {{"_v": 1, "items": []}},
             "audit": {{"updated_at": "2026-12-10T08:00:00.000Z"}}}}', '{extra}'))"#
    )
}

/// Plan p1 has lanes `a` then `b`; p2 has none; p3 is archived. In p1: A4 (lane a, phase
/// mvp), O1 (op, lane a), A1 and A5 (lane b), D1 (decide, no lane) are ready; A0 (op) is
/// in review with a claim; A2 waits on A1 and A0, A3 on A1; A9 is ready but archived. In
/// p2: B1 is ready and B2 waits on A1. In p3: C1 is ready.
async fn setup() -> Server {
    let s = server().await;
    let lane = |l: &str| format!(r#"{{"plan": {{"lane": "{l}"}}}}"#);
    let starts = |ids: &[i64]| {
        let items: Vec<String> = ids
            .iter()
            .map(|id| format!(r#"{{"to": {id}, "kind": "start"}}"#))
            .collect();
        format!(r#"{{"links": {{"items": [{}]}}}}"#, items.join(", "))
    };
    let rows = [
        card(
            3,
            "A0",
            1,
            "op",
            "review",
            r#"{"workflow": {"claim_hash": "ab", "claimed_at": "2026-12-11T01:00:00.000Z"}}"#,
        ),
        card(4, "A2", 1, "code", "todo", &starts(&[1, 3])),
        card(5, "A3", 1, "code", "todo", &starts(&[1])),
        card(
            6,
            "A4",
            1,
            "code",
            "todo",
            r#"{"plan": {"lane": "a", "phase": "mvp"}}"#,
        ),
        card(7, "A5", 1, "code", "todo", &lane("b")),
        card(8, "O1", 1, "op", "todo", &lane("a")),
        card(9, "D1", 1, "decide", "todo", "{}"),
        card(
            10,
            "A9",
            1,
            "code",
            "todo",
            r#"{"lifecycle": {"archived_at": "2026-12-11T00:00:00.000Z"}}"#,
        ),
        card(11, "B2", 2, "code", "todo", &starts(&[1])),
        card(12, "C1", 4, "code", "todo", "{}"),
    ];
    follow(&s, 1, "code", "merge-pr").await;
    follow(&s, 1, "decide", "deferrable-decide").await;
    let mut sql = vec![
        r#"UPDATE schema_def SET body = '{"types": {
             "code": {"schemas": ["extra"], "handled_by": "session"},
             "op": {"schemas": []},
             "decide": {"schemas": []}}}'
           WHERE name = 'type'"#
            .to_owned(),
        "INSERT INTO plan (id, project_id, slug, title, workflow_id, status, created_at, updated_at)
           VALUES (4, 1, 'p3', 'P3', 1, 'archived', 't', 't')"
            .to_owned(),
        "INSERT INTO lane (plan_id, key, title, ord) VALUES (1, 'b', 'B', 2), (1, 'a', 'A', 1)"
            .to_owned(),
        r#"UPDATE card SET fields = json_set(fields, '$.plan.lane', 'b') WHERE id = 1"#.to_owned(),
    ];
    sql.push(format!(
        "INSERT INTO card (id, title, fields) VALUES {}",
        rows.join(", ")
    ));
    for statement in sql {
        sqlx::query(AssertSqlSafe(statement.clone()))
            .execute(s.store.pool())
            .await
            .unwrap_or_else(|e| panic!("{e}: {statement}"));
    }
    s.store.rebuild_index(&|_| vec![]).await.unwrap();
    s
}

fn codes(list: &Value) -> Vec<&str> {
    list.as_array()
        .unwrap_or_else(|| panic!("not a list: {list}"))
        .iter()
        .map(|c| c["code"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn next_lists_ready_cards_by_plan_lane_and_unlocks() {
    let s = setup().await;
    let (code, next) = s.get("/api/v1/next", &s.owner).await;
    assert_eq!(code, StatusCode::OK, "{next}");
    assert_eq!(
        codes(&next["cards"]),
        ["A4", "O1", "A1", "A5", "D1", "B1"],
        "{next}"
    );
    let a1 = &next["cards"][2];
    assert_eq!(
        a1,
        &json!({"ref": "demo/A1", "code": "A1", "title": "A1", "plan": "demo/p1",
                "lane": "b", "phase": null, "type": "code", "who": "agent",
                "decide": false, "unlocks": 2}),
        "{next}"
    );
    let d1 = &next["cards"][4];
    assert_eq!((&d1["who"], &d1["decide"]), (&json!("you"), &json!(true)));
    assert_eq!(next["cards"][1]["who"], "you");
}

#[tokio::test]
async fn next_splits_by_who_and_filters_by_phase() {
    let s = setup().await;
    let (_, agent) = s.get("/api/v1/next?who=agent", &s.owner).await;
    assert_eq!(codes(&agent["cards"]), ["A4", "A1", "A5", "B1"]);
    let (_, you) = s.get("/api/v1/next?who=you", &s.owner).await;
    assert_eq!(codes(&you["cards"]), ["O1", "D1"]);
    let (_, mvp) = s.get("/api/v1/next?phase=mvp", &s.owner).await;
    assert_eq!(codes(&mvp["cards"]), ["A4"]);
    let (code, bad) = s.get("/api/v1/next?who=them", &s.owner).await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    assert_eq!(bad["detail"]["path"], "?who");
    let (code, bad) = s.get("/api/v1/next?plan=p1", &s.owner).await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
}

#[tokio::test]
async fn a_session_sees_only_its_plans_and_counts_only_cards_it_reads() {
    let s = setup().await;
    let (code, next) = s.get("/api/v1/next", SESSION).await;
    assert_eq!(code, StatusCode::OK, "{next}");
    assert_eq!(codes(&next["cards"]), ["A4", "O1", "A1", "A5", "D1"]);
    assert_eq!(
        next["cards"][2]["unlocks"], 1,
        "B2 is in a plan it cannot read"
    );
    let (_, blocked) = s.get("/api/v1/blocked", SESSION).await;
    assert_eq!(codes(&blocked["waiting"]), ["A2", "A3"]);
}

#[tokio::test]
async fn blocked_lists_what_waits_on_what_and_how_long_cards_are_claimed() {
    let s = setup().await;
    let (code, blocked) = s.get("/api/v1/blocked", &s.owner).await;
    assert_eq!(code, StatusCode::OK, "{blocked}");
    assert_eq!(codes(&blocked["waiting"]), ["A2", "A3", "B2"], "{blocked}");
    assert_eq!(
        blocked["waiting"][0],
        json!({"ref": "demo/A2", "code": "A2", "title": "Title A2", "plan": "demo/p1",
               "lane": null, "state": "todo",
               "waits_on": [{"ref": "demo/A1", "state": "todo"},
                            {"ref": "demo/A0", "state": "review"}]}),
        "{blocked}"
    );
    assert_eq!(
        blocked["waiting"][2]["waits_on"],
        json!([{"ref": "demo/A1", "state": "todo"}])
    );
    assert_eq!(
        blocked["active"],
        json!([{"ref": "demo/A0", "code": "A0", "title": "Title A0", "plan": "demo/p1",
                "lane": null, "state": "review", "claimed": true,
                "claimed_at": "2026-12-11T01:00:00.000Z"}]),
        "{blocked}"
    );
    let (code, _) = s.get("/api/v1/blocked?who=you", &s.owner).await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn a_hidden_card_waited_on_shows_as_hidden() {
    let s = setup().await;
    // A3 now also waits on B1, in a plan the session cannot read.
    sqlx::query(
        r#"UPDATE card SET fields = json_set(fields, '$.links.items',
             json('[{"to": 1, "kind": "start"}, {"to": 2, "kind": "start"}]')) WHERE id = 5"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    s.store.rebuild_index(&|_| vec![]).await.unwrap();
    let (_, blocked) = s.get("/api/v1/blocked", SESSION).await;
    assert_eq!(
        blocked["waiting"][1]["waits_on"],
        json!([{"ref": "demo/A1", "state": "todo"}, {"hidden": true}]),
        "{blocked}"
    );
}

#[tokio::test]
async fn targets_outside_the_swept_plans_are_found_in_every_project() {
    let s = setup().await;
    // Project `other`: X1 (active plan x) waits on X0, in an archived plan of `other`.
    let rows = [
        card(20, "X0", 5, "code", "todo", "{}").replace("\"project_id\": 1", "\"project_id\": 2"),
        card(
            21,
            "X1",
            3,
            "code",
            "todo",
            r#"{"links": {"items": [{"to": 20, "kind": "start"}]}}"#,
        )
        .replace("\"project_id\": 1", "\"project_id\": 2"),
    ];
    for statement in [
        "INSERT INTO plan (id, project_id, slug, title, workflow_id, status, created_at, updated_at)
           VALUES (5, 2, 'old', 'Old', 1, 'archived', 't', 't')"
            .to_owned(),
        format!("INSERT INTO card (id, title, fields) VALUES {}", rows.join(", ")),
    ] {
        sqlx::query(AssertSqlSafe(statement.clone()))
            .execute(s.store.pool())
            .await
            .unwrap_or_else(|e| panic!("{e}: {statement}"));
    }
    s.store.rebuild_index(&|_| vec![]).await.unwrap();
    let (_, blocked) = s.get("/api/v1/blocked", &s.owner).await;
    assert_eq!(
        codes(&blocked["waiting"]),
        ["A2", "A3", "B2", "X1"],
        "{blocked}"
    );
    assert_eq!(
        blocked["waiting"][3]["waits_on"],
        json!([{"ref": "other/X0", "state": "todo"}])
    );
}

#[tokio::test]
async fn bad_data_leaves_a_card_out_but_an_active_card_shows_and_sources_count_once() {
    let s = setup().await;
    for sql in [
        // A5 starts after a card that does not exist: its readiness is unknown.
        r#"UPDATE card SET fields = json_set(fields, '$.links.items',
             json('[{"to": 999, "kind": "start"}]')) WHERE id = 7"#,
        // A0 has no claim (an imported active card) and the same bad link.
        r#"UPDATE card SET fields = json_set(fields, '$.workflow.claim_hash', NULL,
             '$.workflow.claimed_at', NULL,
             '$.links.items', json('[{"to": 999, "kind": "start"}]')) WHERE id = 3"#,
        // A3 names A1 twice.
        r#"UPDATE card SET fields = json_set(fields, '$.links.items',
             json('[{"to": 1, "kind": "start"}, {"to": 1, "kind": "start"}]')) WHERE id = 5"#,
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    s.store.rebuild_index(&|_| vec![]).await.unwrap();
    let (_, next) = s.get("/api/v1/next", &s.owner).await;
    assert_eq!(
        codes(&next["cards"]),
        ["A4", "O1", "A1", "D1", "B1"],
        "{next}"
    );
    assert_eq!(next["cards"][2]["unlocks"], 2, "A3 once, B2 once");
    let (_, blocked) = s.get("/api/v1/blocked", &s.owner).await;
    assert_eq!(
        blocked["active"],
        json!([{"ref": "demo/A0", "code": "A0", "title": "Title A0", "plan": "demo/p1",
                "lane": null, "state": "review", "claimed": false, "claimed_at": null}]),
        "{blocked}"
    );
}

#[tokio::test]
async fn a_plan_with_bad_type_settings_sends_its_cards_to_no_one() {
    let s = setup().await;
    sqlx::query(
        "INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at)
           VALUES (1, 2, 'type', '{\"types\": 1}', 1, 't')",
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (_, next) = s.get("/api/v1/next", &s.owner).await;
    let b1 = &next["cards"][5];
    assert_eq!(b1["code"], "B1", "{next}");
    assert_eq!((&b1["who"], &b1["decide"]), (&Value::Null, &json!(false)));
    let (_, agent) = s.get("/api/v1/next?who=agent", &s.owner).await;
    assert_eq!(codes(&agent["cards"]), ["A4", "A1", "A5"]);
}

#[tokio::test]
async fn a_link_to_a_card_of_another_project_resolves_to_nothing() {
    let s = setup().await;
    // X1 (project `other`) is in the sweep; A5 names its id in a start link.
    // X3 (project `other`) names A1's id in a start link: it does not count for A1.
    for statement in [
        card(21, "X1", 3, "code", "merged", "{}").replace("\"project_id\": 1", "\"project_id\": 2"),
        card(
            23,
            "X3",
            3,
            "code",
            "todo",
            r#"{"links": {"items": [{"to": 1, "kind": "start"}]}}"#,
        )
        .replace("\"project_id\": 1", "\"project_id\": 2"),
    ] {
        let statement = format!("INSERT INTO card (id, title, fields) VALUES {statement}");
        sqlx::query(AssertSqlSafe(statement))
            .execute(s.store.pool())
            .await
            .unwrap();
    }
    sqlx::query(
        r#"UPDATE card SET fields = json_set(fields, '$.links.items',
             json('[{"to": 21, "kind": "start"}]')) WHERE id = 7"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    s.store.rebuild_index(&|_| vec![]).await.unwrap();
    // Like the plan listing: A5's readiness is unknown, so it is not ready.
    let (_, next) = s.get("/api/v1/next", &s.owner).await;
    assert_eq!(
        codes(&next["cards"]),
        ["A4", "O1", "A1", "D1", "B1"],
        "{next}"
    );
    assert_eq!(next["cards"][2]["unlocks"], 2, "A3 and B2, not X3: {next}");
}

#[tokio::test]
async fn a_card_of_a_type_its_settings_do_not_define_goes_to_no_one() {
    let s = setup().await;
    sqlx::query(r#"UPDATE card SET fields = json_set(fields, '$.type.name', 'gone') WHERE id = 8"#)
        .execute(s.store.pool())
        .await
        .unwrap();
    s.store.rebuild_index(&|_| vec![]).await.unwrap();
    let (_, next) = s.get("/api/v1/next", &s.owner).await;
    assert_eq!(next["cards"][1]["code"], "O1", "{next}");
    assert_eq!(next["cards"][1]["who"], Value::Null, "{next}");
    let (_, you) = s.get("/api/v1/next?who=you", &s.owner).await;
    assert_eq!(codes(&you["cards"]), ["D1"]);
}

#[tokio::test]
async fn a_lane_the_plan_does_not_define_sorts_last() {
    let s = setup().await;
    sqlx::query(r#"UPDATE card SET fields = json_set(fields, '$.plan.lane', 'zzz') WHERE id = 6"#)
        .execute(s.store.pool())
        .await
        .unwrap();
    s.store.rebuild_index(&|_| vec![]).await.unwrap();
    let (_, next) = s.get("/api/v1/next", &s.owner).await;
    assert_eq!(
        codes(&next["cards"]),
        ["O1", "A1", "A5", "A4", "D1", "B1"],
        "{next}"
    );
}

#[tokio::test]
async fn plans_count_their_cards_by_readiness() {
    let s = setup().await;
    // In p1, A6 is done and A7 merged into A1; in p2, B3 is deferred.
    let rows = [
        card(13, "A6", 1, "code", "merged", "{}"),
        card(
            14,
            "A7",
            1,
            "code",
            "todo",
            r#"{"lifecycle": {"merged_into": 1}}"#,
        ),
        card(15, "B3", 2, "code", "deferred", "{}"),
    ];
    let statement = format!(
        "INSERT INTO card (id, title, fields) VALUES {}",
        rows.join(", ")
    );
    sqlx::query(AssertSqlSafe(statement))
        .execute(s.store.pool())
        .await
        .unwrap();
    // The archived A9 is not counted; D1, a ready decision card, counts once, as to
    // decide.
    let p1 = json!({"open": 7, "ready": 4, "to_decide": 1, "wait": 2, "doing": 1,
                    "later": 0, "closed": 2, "done": 1, "merged": 1, "unknown": 0});
    let p2 = json!({"open": 2, "ready": 1, "to_decide": 0, "wait": 1, "doing": 0,
                    "later": 1, "closed": 0, "done": 0, "merged": 0, "unknown": 0});
    let (code, plan) = s.get("/api/v1/plans/demo/p1", &s.owner).await;
    assert_eq!(code, StatusCode::OK, "{plan}");
    assert_eq!(plan["stats"], p1);
    let (_, plan) = s.get("/api/v1/plans/demo/p2", &s.owner).await;
    assert_eq!(plan["stats"], p2);
    let (code, list) = s.get("/api/v1/plans?project=demo", &s.owner).await;
    assert_eq!(code, StatusCode::OK, "{list}");
    let stats: Vec<&Value> = list["plans"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| &p["stats"])
        .collect();
    assert_eq!(stats[..2], [&p1, &p2]);
    // A session reading p1 gets the same counts.
    let (_, list) = s.get("/api/v1/plans?project=demo", SESSION).await;
    assert_eq!(list["plans"][0]["stats"], p1, "{list}");
}

#[tokio::test]
async fn bad_stored_data_counts_as_unknown_and_bad_type_settings_change_nothing() {
    let s = setup().await;
    // A state outside the workflow and a start link to no card of the project.
    let rows = [
        card(13, "X1", 1, "code", "nowhere", "{}"),
        card(
            14,
            "X2",
            1,
            "code",
            "todo",
            r#"{"links": {"items": [{"to": 999, "kind": "start"}]}}"#,
        ),
    ];
    let statement = format!(
        "INSERT INTO card (id, title, fields) VALUES {}",
        rows.join(", ")
    );
    sqlx::query(AssertSqlSafe(statement))
        .execute(s.store.pool())
        .await
        .unwrap();
    let (_, plan) = s.get("/api/v1/plans/demo/p1", &s.owner).await;
    assert_eq!(plan["stats"]["unknown"], 2, "{plan}");
    assert_eq!(plan["stats"]["to_decide"], 1, "{plan}");
    // Type settings for p1 that do not parse: the workflow still tells D1 is a decision.
    sqlx::query(
        "INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at)
           VALUES (1, 1, 'type', '{\"types\": 3}', 1, 't')",
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (_, plan) = s.get("/api/v1/plans/demo/p1", &s.owner).await;
    assert_eq!(
        (&plan["stats"]["to_decide"], &plan["stats"]["ready"]),
        (&json!(1), &json!(4)),
        "{plan}"
    );
}
