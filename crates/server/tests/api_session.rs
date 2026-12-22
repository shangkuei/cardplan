//! Session endpoints on one card: `POST /api/v1/cards/{project}/{code}/status`,
//! `GET .../prime` and `GET .../prompt`.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use cardplan_server::store::AdminStore;
use common::{SESSION, Server, WHOLE, follow, server};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const A1: &str = "/api/v1/cards/demo/A1";

/// The fixture with roles on `extra`, the `preamble` on `code`, a pull request in review for
/// `code`, preambles on p1, and in p1: A0 (`review`), A2 (waits on A1 and A0), A3 (waits
/// on A1 only), D1 (type `decide`, a finish link from A1 to it, decided), plus a start link
/// from B2 (p2) to A1, two decisions of p1 and reservations of A1.
async fn setup() -> Server {
    let s = server().await;
    follow(&s, 1, "code", "merge-pr").await;
    follow(&s, 1, "decide", "deferrable-decide").await;
    for sql in [
        r#"UPDATE schema_def SET body = '{"properties": {
             "model": {"type": "string", "x-role": "model"},
             "title_en": {"type": "string", "x-role": "title_en"},
             "asks": {"type": "array", "items": {"type": "string"}, "x-role": "asks"},
             "prompt": {"type": "string", "x-role": "prompt"}}}'
           WHERE name = 'extra'"#,
        r#"UPDATE schema_def SET body = '{"types": {
             "code": {"schemas": ["extra"], "preamble": "preamble", "handled_by": "session"},
             "op": {"schemas": [], "preamble": "op_preamble"},
             "decide": {"schemas": []}}}'
           WHERE name = 'type'"#,
        "UPDATE plan SET preamble = 'Work on {REF} ({TITLE}) in {PLAN}; done is {DONE_STATE}; page {PAGE_URL}.',
                         op_preamble = 'Run {CODE}.' WHERE id = 1",
        r#"UPDATE card SET fields = json_set(fields,
             '$.extra', json('{"_v": 2, "model": "Opus", "title_en": "First", "asks": ["Which wall?"],
                               "prompt": "Do {CODE}."}'),
             '$.links', json('{"_v": 2, "items": [{"to": 7, "kind": "finish"}]}'))
           WHERE id = 1"#,
        r#"INSERT INTO card (id, title, fields) VALUES
             (3, 'A0', '{"code": {"_v": 1, "value": "A0"}, "plan": {"_v": 1, "project_id": 1, "plan_id": 1},
               "type": {"_v": 1, "name": "op"}, "workflow": {"_v": 1, "state": "review"},
               "lifecycle": {"_v": 1}, "links": {"_v": 1, "items": []},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}'),
             (4, 'A2', '{"code": {"_v": 1, "value": "A2"}, "plan": {"_v": 1, "project_id": 1, "plan_id": 1},
               "type": {"_v": 1, "name": "code"}, "workflow": {"_v": 1, "state": "todo"},
               "lifecycle": {"_v": 1},
               "links": {"_v": 1, "items": [{"to": 1, "kind": "start"}, {"to": 3, "kind": "start"}]},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}'),
             (5, 'A3', '{"code": {"_v": 1, "value": "A3"}, "plan": {"_v": 1, "project_id": 1, "plan_id": 1},
               "type": {"_v": 1, "name": "code"}, "workflow": {"_v": 1, "state": "todo"},
               "lifecycle": {"_v": 1}, "links": {"_v": 1, "items": [{"to": 1, "kind": "start"}]},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}'),
             (6, 'B2', '{"code": {"_v": 1, "value": "B2"}, "plan": {"_v": 1, "project_id": 1, "plan_id": 2},
               "type": {"_v": 1, "name": "code"}, "workflow": {"_v": 1, "state": "todo"},
               "lifecycle": {"_v": 1}, "links": {"_v": 1, "items": [{"to": 1, "kind": "start"}]},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}'),
             (7, 'D1', '{"code": {"_v": 1, "value": "D1"}, "plan": {"_v": 1, "project_id": 1, "plan_id": 1},
               "type": {"_v": 1, "name": "decide"}, "workflow": {"_v": 1, "state": "todo"},
               "lifecycle": {"_v": 1}, "links": {"_v": 1, "items": []},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}')"#,
        "INSERT INTO decision (plan_id, ord, title, body, card_id, superseded_by) VALUES
           (1, 1, 'Old', 'old body', NULL, NULL), (1, 2, 'Kept', 'kept body', NULL, NULL),
           (1, 3, 'Gone', 'gone body', NULL, 1), (2, 1, 'Other plan', 'x', NULL, NULL)",
        "INSERT INTO decision (plan_id, ord, title, body, card_id, reopened_at) VALUES
           (1, 4, 'Reopened', 'r', 7, '2026-12-10T08:00:00.000Z')",
        "INSERT INTO reservation (namespace, value, value_key, card_id, reserved_at, released_at) VALUES
           ('device', 'DEV-18', 'DEV-18', 1, '2026-12-10T08:00:00.000Z', NULL),
           ('backlog', 'P-2', 'P-2', 1, '2026-12-10T08:00:01.000Z', NULL),
           ('backlog', 'P-1', 'P-1', 1, '2026-12-10T08:00:00.000Z', NULL),
           ('backlog', 'P-0', 'P-0', 1, '2026-12-10T07:00:00.000Z', '2026-12-10T07:30:00.000Z')",
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    s.store.rebuild_index(&|_| vec![]).await.unwrap();
    s
}

async fn post(s: &Server, uri: &str, token: &str, key: &str, body: Value) -> (StatusCode, Value) {
    s.send("POST", uri, Some(token), Some(key), Some(body))
        .await
}

/// The raw answer to a GET: status, content type and body text.
async fn get_text(s: &Server, uri: &str, token: &str) -> (StatusCode, String, String) {
    let request = Request::builder()
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let response = s.router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let kind = response
        .headers()
        .get("content-type")
        .map(|v| v.to_str().unwrap().to_owned())
        .unwrap_or_default();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, kind, String::from_utf8(bytes.to_vec()).unwrap())
}

/// A GET as the session, with `claim-id` set when `claim` is given.
async fn get_claimed(s: &Server, uri: &str, claim: Option<&str>) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .uri(uri)
        .header("authorization", format!("Bearer {SESSION}"));
    if let Some(claim) = claim {
        request = request.header("claim-id", claim);
    }
    let response = s
        .router
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn a_session_is_offered_moves_on_a_claimed_card_only_with_its_claim() {
    let s = setup().await;
    let (code, answer) = post(
        &s,
        &format!("{A1}/status"),
        SESSION,
        "w1",
        json!({"to": "doing", "ifVersion": {"workflow": 1}}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{answer}");
    let claim = answer["claimId"].as_str().expect("a claim id").to_owned();
    let prime = format!("{A1}/prime");
    let (code, got) = get_claimed(&s, &prime, Some(&claim)).await;
    assert_eq!(code, StatusCode::OK, "{got}");
    assert_eq!(got["allowed_next"], json!(["review"]), "{got}");
    for other in [None, Some("not-the-claim")] {
        let (code, got) = get_claimed(&s, &prime, other).await;
        assert_eq!(code, StatusCode::OK, "{got}");
        assert_eq!(got["allowed_next"], json!([]), "{other:?}: {got}");
    }
    // The owner moves without a claim.
    let (_, got) = s.get(&prime, &s.owner).await;
    assert_eq!(got["allowed_next"], json!(["review"]), "{got}");
}

#[tokio::test]
async fn a_session_claims_moves_and_notes_its_card() {
    let s = setup().await;
    let status = format!("{A1}/status");
    let (code, answer) = post(
        &s,
        &status,
        SESSION,
        "w1",
        json!({"to": "doing", "ifVersion": {"workflow": 1}}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{answer}");
    assert_eq!(answer["versions"]["workflow"], 2, "{answer}");
    let claim = answer["claimId"].as_str().expect("a claim id").to_owned();

    // A note-only write omits `to` and keeps the state.
    let (code, answer) = post(
        &s,
        &status,
        SESSION,
        "w2",
        json!({"note": "started", "ifVersion": {"workflow": 2}, "claimId": claim}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{answer}");
    assert!(answer.get("claimId").is_none(), "{answer}");
    let (_, card) = s.get(A1, &s.owner).await;
    assert_eq!(card["fields"]["workflow"]["state"], "doing");
    assert_eq!(card["fields"]["workflow"]["note"], "started");

    // The same write id with another request is refused.
    let (code, answer) = post(
        &s,
        &status,
        SESSION,
        "w2",
        json!({"note": "other", "ifVersion": {"workflow": 3}, "claimId": claim}),
    )
    .await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(answer["code"], "write_id_reused");
}

#[tokio::test]
async fn a_session_may_not_force_or_ignore_gates() {
    let s = setup().await;
    let status = format!("{A1}/status");
    for (key, flag) in [("f1", "force"), ("f2", "ignoreGates")] {
        let mut body = json!({"to": "doing", "ifVersion": {"workflow": 1}});
        body[flag] = Value::Bool(true);
        let (code, answer) = post(&s, &status, SESSION, key, body).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{flag}: {answer}");
        assert_eq!(answer["code"], "out_of_scope", "{flag}");
    }
    // The owner may force.
    let (code, answer) = post(
        &s,
        &status,
        &s.owner,
        "f3",
        json!({"to": "review", "ifVersion": {"workflow": 1}, "force": true, "pr": 7}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{answer}");
}

#[tokio::test]
async fn status_writes_need_a_write_id_and_take_no_query() {
    let s = setup().await;
    let body = json!({"to": "doing", "ifVersion": {"workflow": 1}});
    let (code, answer) = s
        .send(
            "POST",
            &format!("{A1}/status"),
            Some(SESSION),
            None,
            Some(body.clone()),
        )
        .await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(answer["code"], "write_id_missing");
    let (code, answer) = post(&s, &format!("{A1}/status?x=1"), SESSION, "q1", body).await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["code"], "field_invalid");
}

#[tokio::test]
async fn prime_gives_the_session_everything_at_once() {
    let s = setup().await;
    let (code, prime) = s.get(&format!("{A1}/prime"), SESSION).await;
    assert_eq!(code, StatusCode::OK, "{prime}");
    let keys: Vec<&str> = prime
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "allowed_next",
            "blocks",
            "card",
            "decisions",
            "gates_open",
            "handled_by",
            "plan",
            "readiness",
            "ref",
            "reserved",
            "roles",
            "unlocks",
            "versions",
            "waits_on",
        ],
        "{prime}"
    );
    assert_eq!(prime["ref"], "demo/A1");
    assert_eq!(
        prime["plan"],
        json!({"project": "demo", "plan": "p1", "workflow": "merge-pr", "done_state": "merged"})
    );
    let card = &prime["card"];
    assert_eq!(card["code"], "A1");
    assert_eq!(card["title"], "A1");
    assert_eq!(
        card.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["code", "fields", "title"]
    );
    // Fields keep their versions; the claim shows only as `claimed`; links name codes.
    assert_eq!(
        card["fields"]["workflow"],
        json!({"_v": 1, "state": "todo", "claimed": false})
    );
    assert_eq!(
        card["fields"]["links"],
        json!({"_v": 2, "items": [{"to": "D1", "kind": "finish"}]})
    );
    assert_eq!(card["fields"]["extra"]["_v"], 2);
    assert_eq!(prime["versions"]["extra"], 2);
    assert_eq!(prime["versions"]["title"], 1);
    assert_eq!(prime["handled_by"], "session");
    assert_eq!(
        prime["roles"],
        json!({"asks": ["Which wall?"], "model": "Opus", "prompt": "Do {CODE}.", "title_en": "First"})
    );
    assert_eq!(prime["readiness"], "ready");
    assert_eq!(prime["waits_on"], json!([]));
    assert_eq!(
        prime["gates_open"],
        json!([{"ref": "demo/D1", "state": "todo", "kind": "finish"}])
    );
    // A2 also waits on A0, A3 waits on A1 alone; B2 is in a plan the session cannot read.
    assert_eq!(
        prime["blocks"],
        json!([
            {"ref": "demo/A2", "kind": "start"},
            {"ref": "demo/A3", "kind": "start"},
            {"hidden": true, "kind": "start"},
        ])
    );
    // Whether hidden B2 turns ready depends on cards the session cannot read.
    assert_eq!(prime["unlocks"], json!([{"ref": "demo/A3"}]));
    assert_eq!(
        prime["reserved"],
        json!({"backlog": ["P-1", "P-2"], "device": ["DEV-18"]})
    );
    assert_eq!(
        prime["decisions"],
        json!([{"title": "Old", "body": "old body"}, {"title": "Kept", "body": "kept body"}])
    );
    // Gates are open, so the done class is left out; todo -> doing is the claim.
    assert_eq!(prime["allowed_next"], json!(["doing"]));
}

#[tokio::test]
async fn prime_of_a_waiting_card_may_not_start() {
    let s = setup().await;
    let (code, prime) = s.get("/api/v1/cards/demo/A2/prime", SESSION).await;
    assert_eq!(code, StatusCode::OK, "{prime}");
    assert_eq!(prime["readiness"], "wait");
    assert_eq!(
        prime["waits_on"],
        json!([{"ref": "demo/A1", "state": "todo"}, {"ref": "demo/A0", "state": "review"}])
    );
    // The card's workflow has no parked state, so starting was the only move.
    assert_eq!(prime["allowed_next"], json!([]));
    assert_eq!(prime["gates_open"], json!([]));
    assert_eq!(prime["reserved"], json!({}));
}

#[tokio::test]
async fn prime_leaves_the_done_class_in_once_gates_are_met() {
    let s = setup().await;
    for sql in [
        "UPDATE card SET fields = json_set(fields, '$.workflow.state', 'done') WHERE id = 7",
        "INSERT INTO decision (plan_id, ord, title, body, card_id) VALUES (1, 5, 'D', 'd', 7)",
        "UPDATE card SET fields = json_set(fields, '$.workflow.state', 'review') WHERE id = 1",
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    let (_, prime) = s.get(&format!("{A1}/prime"), &s.owner).await;
    assert_eq!(prime["gates_open"], json!([]), "{prime}");
    assert_eq!(prime["readiness"], "doing");
    assert_eq!(prime["allowed_next"], json!(["doing", "merged"]));
    // The owner sees cards in every plan.
    assert_eq!(
        prime["unlocks"],
        json!([{"ref": "demo/A3"}, {"ref": "demo/B2"}])
    );
}

#[tokio::test]
async fn prime_of_an_archived_or_merged_card_allows_nothing() {
    let s = setup().await;
    sqlx::query(
        "UPDATE card SET fields = json_set(fields, '$.lifecycle.archived_at', '2026-12-10T09:00:00.000Z')
          WHERE id = 1",
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (_, prime) = s.get(&format!("{A1}/prime"), SESSION).await;
    assert_eq!(prime["allowed_next"], json!([]), "{prime}");
    sqlx::query(
        "UPDATE card SET fields = json_set(fields, '$.lifecycle.merged_into', 5) WHERE id = 3",
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (_, prime) = s.get("/api/v1/cards/demo/A0/prime", SESSION).await;
    assert_eq!(prime["readiness"], "closed", "{prime}");
    assert_eq!(prime["allowed_next"], json!([]));
}

#[tokio::test]
async fn prime_is_scoped_like_card_reads() {
    let s = setup().await;
    let (code, answer) = s.get("/api/v1/cards/demo/B1/prime", SESSION).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{answer}");
    assert_eq!(answer["code"], "out_of_scope");
    let (code, _) = s.get("/api/v1/cards/demo/ZZ/prime", SESSION).await;
    assert_eq!(code, StatusCode::FORBIDDEN);
    let (code, answer) = s.get("/api/v1/cards/demo/ZZ/prime", &s.owner).await;
    assert_eq!(code, StatusCode::NOT_FOUND, "{answer}");
    s.whole_project_session().await;
    let (code, _) = s.get("/api/v1/cards/demo/B1/prime", WHOLE).await;
    assert_eq!(code, StatusCode::OK);
    let (code, answer) = s.get(&format!("{A1}/prime?x=1"), SESSION).await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    let (code, answer) = s.get(&format!("{A1}/prime"), "cps_nope").await;
    assert_eq!(code, StatusCode::UNAUTHORIZED, "{answer}");
}

#[tokio::test]
async fn prompt_composes_the_opening_text() {
    let s = setup().await;
    let (code, kind, text) = get_text(&s, &format!("{A1}/prompt"), SESSION).await;
    assert_eq!(code, StatusCode::OK, "{text}");
    assert!(kind.starts_with("text/plain"), "{kind}");
    assert_eq!(
        text,
        "Work on demo/A1 (First) in demo/p1; done is merged; page /cards/demo/A1.\n\n\
         Item A1: First\n\nDo A1."
    );
    let (code, _, text) = get_text(&s, "/api/v1/cards/demo/A0/prompt", SESSION).await;
    assert_eq!(code, StatusCode::OK, "{text}");
    assert_eq!(text, "Run A0.");
    let (code, _, _) = get_text(&s, "/api/v1/cards/demo/B1/prompt", SESSION).await;
    assert_eq!(code, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_whole_project_session_sees_cards_in_every_plan() {
    let s = setup().await;
    s.whole_project_session().await;
    let (_, prime) = s.get(&format!("{A1}/prime"), WHOLE).await;
    assert_eq!(
        prime["unlocks"],
        json!([{"ref": "demo/A3"}, {"ref": "demo/B2"}]),
        "{prime}"
    );
}

#[tokio::test]
async fn hidden_start_targets_each_show_in_waits_on() {
    let s = setup().await;
    // A3 also waits on B1 and B2, both in p2.
    sqlx::query(
        r#"UPDATE card SET fields = json_set(fields, '$.links.items',
             json('[{"to": 1, "kind": "start"}, {"to": 2, "kind": "start"}, {"to": 6, "kind": "start"}]'))
           WHERE id = 5"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    s.store.rebuild_index(&|_| vec![]).await.unwrap();
    let (_, prime) = s.get("/api/v1/cards/demo/A3/prime", SESSION).await;
    assert_eq!(
        prime["waits_on"],
        json!([{"ref": "demo/A1", "state": "todo"}, {"hidden": true}, {"hidden": true}]),
        "{prime}"
    );
}

#[tokio::test]
async fn a_linked_card_with_bad_data_allows_nothing() {
    let s = setup().await;
    for sql in [
        "UPDATE card SET fields = json_set(fields, '$.workflow.state', 'nowhere') WHERE id = 7",
        "UPDATE card SET fields = json_set(fields, '$.workflow.state', 'review') WHERE id = 1",
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    let (code, prime) = s.get(&format!("{A1}/prime"), &s.owner).await;
    assert_eq!(code, StatusCode::OK, "{prime}");
    assert_eq!(prime["gates_open"], json!([]));
    assert_eq!(prime["allowed_next"], json!([]));
}

#[tokio::test]
async fn a_session_is_offered_no_move_on_an_unclaimed_active_card() {
    let s = setup().await;
    sqlx::query(
        "UPDATE card SET fields = json_set(fields, '$.workflow.state', 'doing') WHERE id = 1",
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (_, prime) = s.get(&format!("{A1}/prime"), SESSION).await;
    assert_eq!(prime["allowed_next"], json!([]), "{prime}");
    let (_, prime) = s.get(&format!("{A1}/prime"), &s.owner).await;
    assert_eq!(prime["allowed_next"], json!(["review"]), "{prime}");
}

#[tokio::test]
async fn the_prompt_reads_past_bad_type_settings() {
    let s = setup().await;
    sqlx::query("UPDATE schema_def SET body = '{\"types\": 1}' WHERE name = 'type'")
        .execute(s.store.pool())
        .await
        .unwrap();
    let (code, _, text) = get_text(&s, &format!("{A1}/prompt"), &s.owner).await;
    assert_eq!(code, StatusCode::OK, "{text}");
    assert_eq!(text, "");
    let (code, prime) = s.get(&format!("{A1}/prime"), &s.owner).await;
    assert_eq!(code, StatusCode::OK, "{prime}");
    assert_eq!(prime["handled_by"], json!(null));
    assert_eq!(prime["allowed_next"], json!([]));
    let (code, _, _) = get_text(&s, "/api/v1/cards/demo/ZZ/prompt", &s.owner).await;
    assert_eq!(code, StatusCode::NOT_FOUND);
    let (code, _, _) = get_text(&s, "/api/v1/cards/demo/ZZ/prompt", SESSION).await;
    assert_eq!(code, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_type_listing_an_undefined_schema_allows_nothing() {
    let s = setup().await;
    // A3 waits on A1 only; once A1 is merged A3 is ready.
    sqlx::query(
        "UPDATE card SET fields = json_set(fields, '$.workflow.state', 'merged') WHERE id = 1",
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let a3 = "/api/v1/cards/demo/A3";
    let (_, prime) = s.get(&format!("{a3}/prime"), &s.owner).await;
    assert_eq!(prime["allowed_next"], json!(["doing"]), "{prime}");
    // `code` now lists `later`, which has a plan layer only.
    for sql in [
        r#"UPDATE schema_def SET body = json_set(body, '$.types.code.schemas',
             json('["extra", "later"]')) WHERE name = 'type'"#,
        r#"INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at)
             VALUES (1, 1, 'later', '{"properties": {}}', 1, 't')"#,
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    let (code, prime) = s.get(&format!("{a3}/prime"), &s.owner).await;
    assert_eq!(code, StatusCode::OK, "{prime}");
    assert_eq!(prime["allowed_next"], json!([]), "{prime}");
    let (code, answer) = post(
        &s,
        &format!("{a3}/status"),
        &s.owner,
        "w1",
        json!({"to": "doing", "ifVersion": {"workflow": 1}}),
    )
    .await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["code"], "schema_incompatible", "{answer}");
}

#[tokio::test]
async fn bad_data_behind_a_start_target_or_a_schema_allows_nothing() {
    let s = setup().await;
    // A3 waits on A1 only; once A1 is merged A3 is ready.
    sqlx::query(
        "UPDATE card SET fields = json_set(fields, '$.workflow.state', 'merged') WHERE id = 1",
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (_, prime) = s.get("/api/v1/cards/demo/A3/prime", &s.owner).await;
    assert_eq!(prime["allowed_next"], json!(["doing"]), "{prime}");
    // A plan layer of `extra` that does not merge with the project layer.
    sqlx::query(
        "INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at)
         VALUES (1, 1, 'extra', '{\"properties\": {\"model\": {\"type\": \"integer\"}}}', 1, 't')",
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (code, prime) = s.get("/api/v1/cards/demo/A3/prime", &s.owner).await;
    assert_eq!(code, StatusCode::OK, "{prime}");
    assert_eq!(prime["allowed_next"], json!([]), "{prime}");

    // B2 (p2) waits on A1 (p1); p1's own type settings are fine but A1's plan layer of
    // type settings does not parse.
    sqlx::query("DELETE FROM schema_def WHERE plan_id = 1")
        .execute(s.store.pool())
        .await
        .unwrap();
    let (_, prime) = s.get("/api/v1/cards/demo/B2/prime", &s.owner).await;
    assert_eq!(
        prime["allowed_next"],
        json!(["doing", "deferred"]),
        "{prime}"
    );
    sqlx::query(
        "INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at)
         VALUES (1, 1, 'type', '{\"types\": 1}', 1, 't')",
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (code, prime) = s.get("/api/v1/cards/demo/B2/prime", &s.owner).await;
    assert_eq!(code, StatusCode::OK, "{prime}");
    assert_eq!(prime["allowed_next"], json!([]), "{prime}");
}

#[tokio::test]
async fn an_archived_plan_takes_no_status_write_and_offers_no_move() {
    let s = setup().await;
    sqlx::query("UPDATE plan SET status = 'archived' WHERE id = 1")
        .execute(s.store.pool())
        .await
        .unwrap();
    let (_, prime) = s.get(&format!("{A1}/prime"), SESSION).await;
    assert_eq!(prime["allowed_next"], json!([]), "{prime}");
    let (code, answer) = post(
        &s,
        &format!("{A1}/status"),
        SESSION,
        "a1",
        json!({"to": "doing", "ifVersion": {"workflow": 1}}),
    )
    .await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["code"], "plan_archived");
}

#[tokio::test]
async fn the_page_url_starts_with_the_public_url() {
    let mut s = setup().await;
    let secret = cardplan_server::app::secret::Secret::new("s".repeat(32)).unwrap();
    let app = cardplan_server::app::write::App::new(s.store.clone(), secret).with_public_url(
        cardplan_server::app::prime::PublicUrl::parse("https://plan.example.com"),
    );
    s.router = cardplan_server::api::router(std::sync::Arc::new(app));
    let (code, _, text) = get_text(&s, &format!("{A1}/prompt"), SESSION).await;
    assert_eq!(code, StatusCode::OK, "{text}");
    assert!(
        text.contains("page https://plan.example.com/cards/demo/A1."),
        "{text}"
    );
}
