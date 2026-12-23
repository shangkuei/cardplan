//! Applying a plan file: `POST /api/v1/plans/{project}/{plan}/apply`, and `?check=1`.

mod common;

use axum::http::StatusCode;
use common::{SESSION, server};
use serde_json::{Value, json};

const APPLY: &str = "/api/v1/plans/demo/p1/apply";
const CHECK: &str = "/api/v1/plans/demo/p1/apply?check=1";
/// An apply against the fixture plan's version, as setting a successor needs.
const APPLY_AT: &str = "/api/v1/plans/demo/p1/apply?ifVersion=4";

/// p1 gains a lane, a link, a plan-layer schema extension, a milestone waiting on A1, a
/// free decision, one A1 recorded, and a finding; its version is 4.
async fn rows() -> common::Server {
    let s = server().await;
    for sql in [
        "UPDATE plan SET kicker = 'K', version = 4 WHERE id = 1",
        "INSERT INTO lane (plan_id, key, title, note, ord) VALUES (1, 'a', 'First', 'n', 1)",
        "INSERT INTO plan_link (plan_id, ord, label, url) VALUES (1, 1, 'One', 'https://example.com/1')",
        r#"INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at) VALUES
             (1, 1, 'extra', '{"properties": {"model": {"type": "string", "x-indexed": true}}}', 2, 't')"#,
        "INSERT INTO milestone (id, plan_id, code, title, body, lane_key) VALUES (1, 1, 'M1', 'Device test', NULL, 'a')",
        "INSERT INTO milestone_dep (milestone_id, card_id) VALUES (1, 1)",
        "INSERT INTO decision (id, plan_id, ord, title, body, decided_at, ref, card_id, reopened_at,
           superseded_by) VALUES
           (1, 1, 1, 'Old', 'b1', '2026-12-01T00:00:00.000Z', 'd-1', NULL, NULL, NULL),
           (2, 1, 2, 'From A1', 'b2', '2026-12-02T00:00:00.000Z', NULL, 1, NULL, NULL)",
        "INSERT INTO finding (id, plan_id, ord, item, result, said, card_id) VALUES
           (1, 1, 1, 'Login', 'fail', 'slow', 1)",
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    s
}

/// The plan's export as text.
async fn exported(s: &common::Server) -> String {
    let (status, _, body) = s.get_raw("/api/v1/plans/demo/p1/export", &s.owner).await;
    assert_eq!(status, StatusCode::OK);
    String::from_utf8(body.to_vec()).unwrap()
}

async fn version(s: &common::Server) -> i64 {
    sqlx::query_scalar("SELECT version FROM plan WHERE id = 1")
        .fetch_one(s.store.pool())
        .await
        .unwrap()
}

fn nothing() -> Value {
    json!({
        "plan": [], "schemas": [],
        "milestones": {"added": [], "changed": []},
        "decisions": {"added": [], "superseded": []},
        "findings": {"added": [], "changed": []},
        "cards": {"added": [], "changed": [], "reserved": []},
    })
}

#[tokio::test]
async fn an_exported_plan_applies_with_no_change() {
    let s = rows().await;
    let text = exported(&s).await;
    let events = s.events().await.len();
    let (status, body) = s.post_text(CHECK, &s.owner, None, &text).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"version": 4, "changes": nothing()}));
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w1"), &text).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"version": 4, "changes": nothing()}));
    // No event, only the receipt: the same write answers the same.
    assert_eq!(s.events().await.len(), events);
    assert_eq!(version(&s).await, 4);
    let again = s.post_text(APPLY, &s.owner, Some("w1"), &text).await;
    assert_eq!(again, (StatusCode::OK, body));
}

/// A file that changes a setting, upserts a lane and a link, adds a phase, edits the
/// milestone and adds one in the new lane, edits the finding and adds one.
const CHANGES: &str = r#"
plan:
  project: demo
  slug: p1
  title: P1 renamed
lanes:
  - {key: b, title: Second, note: null}
  - {key: a, title: First again, note: "n"}
phases:
  - {key: read, title: Read, note: null}
links:
  - {label: One renamed, url: "https://example.com/1"}
  - {label: Two, url: "https://example.com/2"}
milestones:
  - {code: M2, title: Field test, lane: b, deps: [A1, B1]}
  - {code: M1, title: Device test, body: "On the phone"}
findings:
  - {ord: 1, result: pass}
  - {ord: 4, item: Logout, result: new, said: null, card: B1}
"#;

#[tokio::test]
async fn a_file_upserts_the_plans_rows_by_their_keys() {
    let s = rows().await;
    let events = s.events().await.len();
    let diff = json!({
        "plan": ["lanes", "links", "phases", "title"],
        "schemas": [],
        "milestones": {"added": ["M2"], "changed": ["M1"]},
        "decisions": {"added": [], "superseded": []},
        "findings": {"added": [4], "changed": [1]},
        "cards": {"added": [], "changed": [], "reserved": []},
    });
    let (status, body) = s.post_text(CHECK, &s.owner, None, CHANGES).await;
    assert_eq!(
        (status, body),
        (StatusCode::OK, json!({"version": 4, "changes": diff}))
    );
    // The check kept nothing.
    assert_eq!(s.events().await.len(), events);
    assert_eq!(version(&s).await, 4);

    let (status, body) = s.post_text(APPLY, &s.owner, Some("w1"), CHANGES).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // Plan edit, 2 milestones, 2 findings.
    assert_eq!(body, json!({"version": 9, "changes": diff}));
    assert_eq!(version(&s).await, 9);
    let payloads = s.payloads().await;
    assert_eq!(payloads.len(), events + 1, "one plan event");
    assert_eq!(
        payloads.last().unwrap(),
        &json!({
            "op": "apply",
            "changed": ["findings", "lanes", "links", "milestones", "phases", "title"],
            "rows": without_cards(&diff),
        })
    );

    let (_, _, text) = s.get_raw("/api/v1/plans/demo/p1/export", &s.owner).await;
    let doc: Value = serde_saphyr::from_slice(&text).unwrap();
    assert_eq!(doc["plan"]["title"], "P1 renamed");
    assert_eq!(
        doc["plan"]["kicker"], "K",
        "a setting the file leaves out is kept"
    );
    assert_eq!(
        doc["lanes"],
        json!([
            {"key": "a", "title": "First again", "note": "n"},
            {"key": "b", "title": "Second", "note": null},
        ])
    );
    assert_eq!(
        doc["links"],
        json!([
            {"label": "One renamed", "url": "https://example.com/1"},
            {"label": "Two", "url": "https://example.com/2"},
        ])
    );
    assert_eq!(
        doc["milestones"],
        json!([
            {"code": "M1", "title": "Device test", "body": "On the phone", "lane": "a", "deps": ["A1"]},
            {"code": "M2", "title": "Field test", "body": null, "lane": "b", "deps": ["A1", "B1"]},
        ])
    );
    assert_eq!(
        doc["findings"],
        json!([
            {"ord": 1, "item": "Login", "result": "pass", "said": "slow", "card": "A1"},
            {"ord": 4, "item": "Logout", "result": "new", "said": null, "card": "B1"},
        ])
    );

    // Applying the result again changes nothing.
    let (status, body) = s
        .post_text(APPLY, &s.owner, Some("w2"), &exported(&s).await)
        .await;
    assert_eq!(
        (status, body),
        (StatusCode::OK, json!({"version": 9, "changes": nothing()}))
    );
}

#[tokio::test]
async fn a_file_is_refused_before_anything_is_written() {
    let s = rows().await;
    for (file, path) in [
        ("", ""),
        ("- a list", ""),
        ("a: 1\na: 2", ""),
        ("plan: {}\n---\nplan: {}", ""),
        ("other: 1", "/other"),
        ("plan: {slug: p2}", "/plan/slug"),
        (
            "plan: {slug: p2}\nproject_schemas: {risk: {version: 1, body: {}}}",
            "/plan/slug",
        ),
        ("milestones: [{title: t}, {title: t}]", "/milestones/0/code"),
        ("plan: {project: other}", "/plan/project"),
        ("plan: {title: ''}", "/plan/title"),
        ("plan: {status: archived}", "/plan/status"),
        ("lanes: [{key: '', title: t}]", "/lanes/0/key"),
        ("milestones: [{code: m1, title: t}]", "/milestones/0/code"),
        (
            "milestones: [{code: M2, title: t, lane: zz}]",
            "/milestones/0/lane",
        ),
        (
            "milestones: [{code: M2, title: t, deps: [X9]}]",
            "/milestones/0/deps/0",
        ),
        (
            "milestones: [{code: M2, title: t}, {code: M2, title: t}]",
            "/milestones/1/code",
        ),
        (
            "findings: [{ord: 2, item: i, result: maybe}]",
            "/findings/0/result",
        ),
        ("findings: [{ord: 1}, {ord: 1}]", "/findings/1/ord"),
        ("cards: [{code: a1}]", "/cards/0/code"),
        ("decisions: [{ord: 1}, {ord: 1}]", "/decisions/1/ord"),
        (
            "decisions: [{ord: 1000000001, title: t, body: b}]",
            "/decisions/0/ord",
        ),
        ("schemas: [extra]", "/schemas"),
        (
            "project_schemas: {extra: {version: 1}}",
            "/project_schemas/extra/body",
        ),
    ] {
        let (status, body) = s.post_text(APPLY, &s.owner, Some("w"), file).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{file}: {body}");
        assert_eq!(body["code"], "field_invalid", "{file}: {body}");
        assert_eq!(body["detail"]["path"], path, "{file}: {body}");
    }
    let file = "plan: {workflows: {default: merge, code: deferrable-decide}}";
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w"), file).await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::UNPROCESSABLE_ENTITY, &json!("workflow_locked"))
    );
    assert_eq!(body["detail"], json!({"types": ["code"]}));
    let (status, body) = s.post_text(APPLY, SESSION, Some("w"), "plan: {}").await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::FORBIDDEN, &json!("out_of_scope"))
    );
    let (status, body) = s.post_text(APPLY, &s.owner, None, "plan: {}").await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::BAD_REQUEST, &json!("write_id_missing"))
    );
    let (status, body) = s
        .post_text(
            "/api/v1/plans/demo/p1/apply?check=yes",
            &s.owner,
            None,
            "plan: {}",
        )
        .await;
    assert_eq!(
        (status, &body["detail"]["path"]),
        (StatusCode::UNPROCESSABLE_ENTITY, &json!("?check"))
    );
    let (status, _) = s
        .post_text(
            "/api/v1/plans/demo/nope/apply",
            &s.owner,
            Some("w"),
            "plan: {}",
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    sqlx::query("UPDATE plan SET status = 'archived' WHERE id = 1")
        .execute(s.store.pool())
        .await
        .unwrap();
    let (status, body) = s.post_text(CHECK, &s.owner, None, "plan: {}").await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::UNPROCESSABLE_ENTITY, &json!("plan_archived"))
    );
    assert_eq!(version(&s).await, 4);
}

#[tokio::test]
async fn cards_that_left_the_project_apply_as_exported() {
    let s = rows().await;
    // B1 leaves the project, but finding 1 and milestone M1 still name it.
    for sql in [
        "INSERT INTO milestone_dep (milestone_id, card_id) VALUES (1, 2)",
        "UPDATE finding SET card_id = 2 WHERE id = 1",
        "UPDATE card SET fields = json_set(fields, '$.plan.project_id', 2, '$.plan.plan_id', 3) WHERE id = 2",
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    let text = exported(&s).await;
    assert!(text.contains("- null"), "{text}");
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w1"), &text).await;
    assert_eq!(
        (status, body),
        (StatusCode::OK, json!({"version": 4, "changes": nothing()}))
    );
}

#[tokio::test]
async fn an_apply_may_name_the_version_it_was_checked_against() {
    let s = rows().await;
    let file = "plan: {title: Renamed}";
    let uri = format!("{APPLY}?ifVersion=4");
    let (status, body) = s
        .post_text(&format!("{CHECK}&ifVersion=4"), &s.owner, None, file)
        .await;
    assert_eq!((status, &body["version"]), (StatusCode::OK, &json!(4)));
    sqlx::query("UPDATE plan SET version = 5 WHERE id = 1")
        .execute(s.store.pool())
        .await
        .unwrap();
    let (status, body) = s.post_text(&uri, &s.owner, Some("w1"), file).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "version_conflict");
    assert_eq!(body["detail"]["versions"], json!({"plan": 5}));
    let (status, body) = s
        .post_text(&format!("{APPLY}?ifVersion=5"), &s.owner, Some("w2"), file)
        .await;
    assert_eq!((status, &body["version"]), (StatusCode::OK, &json!(6)));
    let (status, body) = s
        .post_text(&format!("{APPLY}?ifVersion=-1"), &s.owner, Some("w3"), file)
        .await;
    assert_eq!(
        (status, &body["detail"]["path"]),
        (StatusCode::UNPROCESSABLE_ENTITY, &json!("?ifVersion"))
    );
}

#[tokio::test]
async fn a_check_keeps_nothing_it_wrote() {
    let s = rows().await;
    let file = "milestones: [{code: M2, title: Field test}]\nplan: {title: Renamed}\n";
    // A check sent with a write id keeps no receipt under it.
    let (status, body) = s.post_text(CHECK, &s.owner, Some("w1"), file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changes"]["milestones"]["added"], json!(["M2"]));
    let milestones: i64 = sqlx::query_scalar("SELECT count(*) FROM milestone")
        .fetch_one(s.store.pool())
        .await
        .unwrap();
    assert_eq!(milestones, 1, "the check rolled back");
    let (status, body) = s
        .post_text(APPLY, &s.owner, Some("w1"), "plan: {title: Other}")
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changes"]["plan"], json!(["title"]));
    // A session check is refused as an apply is.
    let (status, body) = s.post_text(CHECK, SESSION, None, file).await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::FORBIDDEN, &json!("out_of_scope"))
    );
}

#[tokio::test]
async fn rows_keep_what_they_leave_out() {
    let s = rows().await;
    for sql in [
        "INSERT INTO phase (plan_id, key, title, note, ord) VALUES (1, 'read', 'Read', 'r', 1)",
        "INSERT INTO plan_link (plan_id, ord, label, url) VALUES (1, 2, 'Again', 'https://example.com/1')",
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    // An export with two links on one url applies back unchanged.
    let text = exported(&s).await;
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w1"), &text).await;
    assert_eq!(
        (status, body),
        (StatusCode::OK, json!({"version": 4, "changes": nothing()}))
    );
    let file = r#"
lanes: [{key: a}]
phases: [{key: read, title: Reading}]
links:
  - {url: "https://example.com/1"}
  - {label: Second, url: "https://example.com/1"}
  - {label: Third, url: "https://example.com/1"}
"#;
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w2"), file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changes"]["plan"], json!(["links", "phases"]));
    let (_, _, text) = s.get_raw("/api/v1/plans/demo/p1/export", &s.owner).await;
    let doc: Value = serde_saphyr::from_slice(&text).unwrap();
    assert_eq!(
        doc["lanes"],
        json!([{"key": "a", "title": "First", "note": "n"}])
    );
    assert_eq!(
        doc["phases"],
        json!([{"key": "read", "title": "Reading", "note": "r"}])
    );
    assert_eq!(
        doc["links"],
        json!([
            {"label": "One", "url": "https://example.com/1"},
            {"label": "Second", "url": "https://example.com/1"},
            {"label": "Third", "url": "https://example.com/1"},
        ])
    );
}

#[tokio::test]
async fn a_check_answers_as_the_apply_would() {
    let s = rows().await;
    let stale = format!("{CHECK}&ifVersion=3");
    let (status, body) = s.post_text(&stale, &s.owner, None, "plan: {}").await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::CONFLICT, &json!("version_conflict"))
    );
    // A new finding's number past the limit is refused, so adding the next stays safe.
    let (status, body) = s
        .post_text(
            CHECK,
            &s.owner,
            None,
            "findings: [{ord: 1000000001, item: i, result: new}]",
        )
        .await;
    assert_eq!(
        (status, &body["detail"]["path"]),
        (StatusCode::UNPROCESSABLE_ENTITY, &json!("/findings/0/ord"))
    );
}

#[tokio::test]
async fn stored_rows_apply_back_whatever_their_number() {
    let s = rows().await;
    for sql in [
        "INSERT INTO finding (id, plan_id, ord, item, result) VALUES (2, 1, 1000000001, 'Far', 'new')",
        "INSERT INTO plan_link (plan_id, ord, label, url) VALUES (1, 2, 'Again', 'https://example.com/1')",
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    let text = exported(&s).await;
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w1"), &text).await;
    assert_eq!(
        (status, body),
        (StatusCode::OK, json!({"version": 4, "changes": nothing()}))
    );
    // A row sent as stored keeps its place, even behind another on its url.
    let file = "links: [{label: Again, url: \"https://example.com/1\"}]\ncard_decisions: [{ord: 2, title: Not read}, 5]\nplan: {project: null, slug: null}\n";
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w2"), file).await;
    assert_eq!(
        (status, body),
        (StatusCode::OK, json!({"version": 4, "changes": nothing()}))
    );
    // A session is refused before its file is read.
    let (status, body) = s.post_text(APPLY, SESSION, Some("w3"), "{{{").await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::FORBIDDEN, &json!("out_of_scope"))
    );
}

#[tokio::test]
async fn whole_rows_pair_first_and_limits_hold_on_the_result() {
    let s = rows().await;
    sqlx::query("INSERT INTO plan_link (plan_id, ord, label, url) VALUES (1, 2, 'Again', 'https://example.com/1')")
        .execute(s.store.pool())
        .await
        .unwrap();
    // The whole row pairs with its own stored row; the partial one takes the other.
    let file =
        "links: [{url: \"https://example.com/1\"}, {label: One, url: \"https://example.com/1\"}]";
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w1"), file).await;
    assert_eq!(
        (status, body),
        (StatusCode::OK, json!({"version": 4, "changes": nothing()}))
    );
    // Plain YAML words stay text: `n` is a note, not false.
    let (status, body) = s
        .post_text(
            APPLY,
            &s.owner,
            Some("w2"),
            "lanes: [{key: a, title: First, note: n}]\nother: ~\n",
        )
        .await;
    assert_eq!(
        (status, &body["detail"]["path"]),
        (StatusCode::UNPROCESSABLE_ENTITY, &json!("/other"))
    );
    let (status, body) = s
        .post_text(
            APPLY,
            &s.owner,
            Some("w3"),
            "lanes: [{key: a, title: First, note: n}]",
        )
        .await;
    assert_eq!(
        (status, body),
        (StatusCode::OK, json!({"version": 4, "changes": nothing()}))
    );
    let many: Vec<String> = (2..=50)
        .map(|i| format!("{{label: L{i}, url: \"https://example.com/l{i}\"}}"))
        .collect();
    let file = format!("links: [{}]", many.join(", "));
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w4"), &file).await;
    assert_eq!(
        (status, &body["detail"]["path"]),
        (StatusCode::UNPROCESSABLE_ENTITY, &json!("/links"))
    );
    let (status, body) = s
        .post_text(
            &format!("{APPLY}?ifVersion=abc"),
            &s.owner,
            Some("w5"),
            "plan: {}",
        )
        .await;
    assert_eq!(
        (status, &body["detail"]["path"]),
        (StatusCode::UNPROCESSABLE_ENTITY, &json!("?ifVersion"))
    );
}

#[tokio::test]
async fn a_plan_with_no_cards_takes_another_workflow() {
    let s = rows().await;
    sqlx::query("INSERT INTO plan (id, project_id, slug, title, workflow_id, created_at, updated_at) VALUES (4, 1, 'p4', 'P4', 1, 't', 't')")
        .execute(s.store.pool())
        .await
        .unwrap();
    let (status, body) = s
        .post_text(
            "/api/v1/plans/demo/p4/apply",
            &s.owner,
            Some("w1"),
            "plan: {workflows: {default: deferrable}}",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changes"]["plan"], json!(["workflows"]));
    let payload = s.payloads().await.pop().unwrap();
    assert_eq!(
        (&payload["op"], &payload["changed"]),
        (&json!("apply"), &json!(["workflows"]))
    );
}

#[tokio::test]
async fn existing_rows_change_their_cards_and_parts_may_be_null() {
    let s = rows().await;
    let file =
        "milestones: [{code: M1, deps: [B1, A1]}]\nfindings: [{ord: 1, card: null}]\nlanes: null\n";
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w1"), file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changes"]["milestones"]["changed"], json!(["M1"]));
    assert_eq!(body["changes"]["findings"]["changed"], json!([1]));
    let (_, _, text) = s.get_raw("/api/v1/plans/demo/p1/export", &s.owner).await;
    let doc: Value = serde_saphyr::from_slice(&text).unwrap();
    assert_eq!(doc["milestones"][0]["deps"], json!(["A1", "B1"]));
    assert_eq!(doc["findings"][0]["card"], Value::Null);
    // The same set in another order is no change.
    let file = "milestones: [{code: M1, deps: [A1, B1]}]\nfindings: [{ord: 1, card: B1}]\n";
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w2"), file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changes"]["milestones"]["changed"], json!([]));
    assert_eq!(body["changes"]["findings"]["changed"], json!([1]));
    for (key, file, path) in [
        ("w3", "milestones: [{code: M1, id: 1}]", "/milestones/0/id"),
        ("w4", "findings: [{ord: 1, x: 1}]", "/findings/0/x"),
    ] {
        let (status, body) = s.post_text(APPLY, &s.owner, Some(key), file).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{file}: {body}");
        assert_eq!(body["detail"]["path"], path, "{file}: {body}");
    }
}

#[tokio::test]
async fn plan_layer_schemas_follow_the_schema_write_rules() {
    let s = rows().await;
    let file = "schemas:\n  extra:\n    version: 2\n    body:\n      properties:\n        model: {type: string}\n        size: {type: integer}\n";
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w1"), file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changes"]["schemas"], json!(["extra"]));
    assert_eq!(
        body["version"], 4,
        "a schema write leaves the plan's version"
    );
    let stored: (String, i64) =
        sqlx::query_as("SELECT body, version FROM schema_def WHERE plan_id = 1 AND name = 'extra'")
            .fetch_one(s.store.pool())
            .await
            .unwrap();
    assert_eq!(stored.1, 3);
    let payloads = s.payloads().await;
    assert_eq!(
        payloads[payloads.len() - 2..],
        [
            json!({"name": "extra", "version": 3, "plan": "p1"}),
            json!({"op": "apply", "changed": ["schemas"], "rows": without_cards(&body["changes"])}),
        ]
    );
    // A file read before the layer changed is not written over it.
    let stale = "schemas:\n  extra:\n    version: 2\n    body:\n      properties:\n        model: {type: string}\n";
    let (status, body) = s.post_text(CHECK, &s.owner, None, stale).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body["detail"],
        json!({"schema": "extra", "versions": {"schema": 3}}),
        "{body}"
    );
    for (file, path) in [
        (
            "schemas: {extra: {version: x, body: {}}}",
            "/schemas/extra/version",
        ),
        ("schemas: {extra: {version: 3}}", "/schemas/extra/body"),
        (
            "schemas: {extra: {version: 3, body: {}, x: 1}}",
            "/schemas/extra/x",
        ),
    ] {
        let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{file}: {body}");
        assert_eq!(body["detail"]["path"], path, "{file}: {body}");
    }
    // A version for a layer the plan does not hold is stale too.
    let (status, body) = s
        .post_text(
            CHECK,
            &s.owner,
            None,
            "schemas: {risk: {version: 1, body: {}}}",
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["detail"]["versions"], json!({"schema": 0}));
    // A layer given as stored is no change, whatever version the file names.
    let same = "schemas:\n  extra:\n    version: 1\n    body:\n      properties:\n        model: {type: string}\n        size: {type: integer}\n";
    let (status, body) = s.post_text(CHECK, &s.owner, None, same).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changes"]["schemas"], json!([]));
    // An incompatible change answers as a schema write does.
    let file = "schemas:\n  extra:\n    version: 3\n    body:\n      properties:\n        model: {type: integer}\n";
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w2"), file).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "schema_incompatible");
}

#[tokio::test]
async fn project_schemas_are_checked_not_written() {
    let s = rows().await;
    let same =
        "project_schemas:\n  extra: {version: 9, body: {properties: {model: {type: string}}}}\n";
    let (status, body) = s.post_text(CHECK, &s.owner, None, same).await;
    assert_eq!(status, StatusCode::OK, "versions are not compared: {body}");
    // The project holds a superset of what the file was written against.
    let subset = "project_schemas:\n  extra: {version: 1, body: {properties: {}}}\n  type:\n    version: 1\n    body: {types: {code: {schemas: [extra], preamble: preamble}}}\n";
    let (status, body) = s.post_text(CHECK, &s.owner, None, subset).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let other = "project_schemas:\n  extra: {version: 1, body: {properties: {model: {type: integer}}}}\n  risk: {version: 1, body: {properties: {}}}\n  type:\n    version: 1\n    body: {types: {code: {schemas: []}, ops: {schemas: []}}}\n";
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w1"), other).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "schema_mismatch");
    let mismatches = body["detail"]["mismatches"].as_array().unwrap();
    assert_eq!(mismatches.len(), 4, "{body}");
    assert!(mismatches.contains(&json!({"name": "risk", "reason": "missing"})));
    assert!(
        mismatches.iter().any(|m| m["name"] == "extra"
            && m["reason"] == "incompatible"
            && m["issues"].as_array().is_some_and(|i| !i.is_empty())),
        "{body}"
    );
    assert!(mismatches.contains(&json!({"name": "type", "type": "code", "reason": "differs"})));
    assert!(mismatches.contains(&json!({"name": "type", "type": "ops", "reason": "missing"})));
}

#[tokio::test]
async fn project_types_compare_the_settings_of_their_behaviours() {
    let s = rows().await;
    let on = |behaviours: &str| {
        format!(
            "project_schemas:\n  type:\n    version: 1\n    body: {{types: {{code: {{schemas: [extra], behaviours: [{behaviours}]}}}}}}\n"
        )
    };
    sqlx::query(
        r#"UPDATE schema_def SET body = '{"types": {"code": {"schemas": ["extra"], "behaviours":
             ["decision_on_done", {"name": "pr_on_review", "settings": {"stage": "done"}}]}}}'
           WHERE name = 'type' AND plan_id IS NULL"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let same =
        "{name: pr_on_review, settings: {stage: done}}, {name: decision_on_done, settings: {}}";
    let (status, body) = s.post_text(CHECK, &s.owner, None, &on(same)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for other in [
        "decision_on_done, pr_on_review",
        "decision_on_done, {name: pr_on_review, settings: {stage: review}}",
    ] {
        let (status, body) = s.post_text(CHECK, &s.owner, None, &on(other)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(
            body["detail"]["mismatches"],
            json!([{"name": "type", "type": "code", "reason": "differs"}])
        );
    }
}

#[tokio::test]
async fn stored_decisions_never_change() {
    let s = rows().await;
    for (file, status, code) in [
        (
            "decisions: [{ord: 1, title: Changed}]",
            422,
            "decision_locked",
        ),
        ("decisions: [{ord: 1, ref: null}]", 422, "decision_locked"),
        (
            "decisions: [{ord: 2, title: From A1}]",
            422,
            "decision_locked",
        ),
    ] {
        let (got, body) = s.post_text(APPLY, &s.owner, Some("w"), file).await;
        assert_eq!(
            (got.as_u16(), &body["code"]),
            (status, &json!(code)),
            "{file}: {body}"
        );
    }
    // A successor once set stays; pointing it elsewhere is a change.
    sqlx::query("UPDATE decision SET superseded_by = 2 WHERE id = 1")
        .execute(s.store.pool())
        .await
        .unwrap();
    let (status, body) = s
        .post_text(
            APPLY,
            &s.owner,
            Some("w2"),
            "decisions: [{ord: 1, superseded_by: 3}, {ord: 3, title: t, body: b}]",
        )
        .await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::UNPROCESSABLE_ENTITY, &json!("decision_locked"))
    );
    let (status, body) = s
        .post_text(
            APPLY,
            &s.owner,
            Some("w3"),
            "decisions: [{ord: 1, superseded_by: null}]",
        )
        .await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::UNPROCESSABLE_ENTITY, &json!("decision_locked"))
    );
}

#[tokio::test]
async fn successors_name_another_decision_and_never_loop() {
    let s = rows().await;
    for (file, path) in [
        (
            "decisions: [{ord: 1, superseded_by: 1}]",
            "/decisions/0/superseded_by",
        ),
        (
            "decisions: [{ord: 1, superseded_by: 8}]",
            "/decisions/0/superseded_by",
        ),
        (
            "decisions: [{ord: 3, title: t, body: b, superseded_by: 1}, {ord: 1, superseded_by: 3}]",
            "/decisions/0/superseded_by",
        ),
    ] {
        let (status, body) = s.post_text(APPLY_AT, &s.owner, Some("w"), file).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{file}: {body}");
        assert_eq!(body["detail"]["path"], path, "{file}: {body}");
    }
    // Setting a successor needs the version it was read at.
    let file = "decisions: [{ord: 1, superseded_by: 2}]";
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w1"), file).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["detail"]["path"], "?ifVersion", "{body}");
    // A card's decision may be the successor.
    let (status, body) = s
        .post_text(
            APPLY_AT,
            &s.owner,
            Some("w2"),
            "decisions: [{ord: 1, superseded_by: 2}]",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changes"]["decisions"]["superseded"], json!([1]));
}

#[tokio::test]
async fn a_refused_plan_layer_names_its_schema() {
    let s = rows().await;
    let file = "schemas:\n  extra:\n    version: 2\n    body:\n      properties:\n        model: {type: integer}\n";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["detail"]["schema"], "extra", "{body}");
    let file = "project_schemas:\n  extra: {version: 1, body: {properties: 5}}\n";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["detail"]["path"], "/project_schemas/extra/body");
}

#[tokio::test]
async fn a_new_decision_takes_the_writes_time() {
    let s = rows().await;
    let file = "decisions: [{ord: 5, title: New, body: b, decided_at: \"2001-01-01T00:00:00Z\"}]";
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w"), file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changes"]["decisions"]["added"], json!([5]));
    let decided_at: String =
        sqlx::query_scalar("SELECT decided_at FROM decision WHERE plan_id = 1 AND ord = 5")
            .fetch_one(s.store.pool())
            .await
            .unwrap();
    assert!(!decided_at.starts_with("2001"), "{decided_at}");
}

#[tokio::test]
async fn project_schemas_compare_sets_and_report_what_does_not_parse() {
    let s = rows().await;
    sqlx::query(
        "UPDATE schema_def SET body = '{\"types\": {\"code\": {\"schemas\": [\"extra\", \"risk\"]}}}' \
         WHERE plan_id IS NULL AND name = 'type'",
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let file = "project_schemas:\n  type:\n    version: 1\n    body: {types: {code: {schemas: [risk, extra]}}}\n";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    sqlx::query("UPDATE schema_def SET body = '{\"properties\": 5}' WHERE plan_id IS NULL AND name = 'extra'")
        .execute(s.store.pool())
        .await
        .unwrap();
    let file = "project_schemas:\n  extra: {version: 1, body: {properties: {}}}\n";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(
        body["detail"]["mismatches"],
        json!([{"name": "extra", "reason": "stored layer does not parse"}])
    );
}

#[tokio::test]
async fn a_check_of_schemas_and_decisions_answers_as_the_apply() {
    let s = rows().await;
    let file = "schemas:\n  extra:\n    version: 2\n    body:\n      properties:\n        size: {type: integer}\ndecisions: [{ord: 5, title: New, body: b}, {ord: 1, superseded_by: 5}]\n";
    let (status, checked) = s
        .post_text(&format!("{CHECK}&ifVersion=4"), &s.owner, None, file)
        .await;
    assert_eq!(status, StatusCode::OK, "{checked}");
    let (status, applied) = s.post_text(APPLY_AT, &s.owner, Some("w"), file).await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(checked["changes"], applied["changes"]);
    assert_eq!(applied["changes"]["schemas"], json!(["extra"]));
    assert_eq!(
        applied["changes"]["decisions"],
        json!({"added": [5], "superseded": [1]})
    );
}

#[tokio::test]
async fn a_file_with_new_decisions_applies_twice_alike() {
    let s = rows().await;
    let file = "decisions: [{ord: 5, title: \" New \", body: b, ref: \" r \"}]";
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w1"), file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w2"), file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["changes"]["decisions"],
        json!({"added": [], "superseded": []})
    );
}

#[tokio::test]
async fn plan_data_layers_are_written_before_the_plan_type_layer() {
    let s = rows().await;
    let file = "schemas:\n  type: {body: {types: {local: {schemas: [extra]}}}}\n  extra:\n    version: 2\n    body:\n      properties:\n        size: {type: integer}\n";
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w"), file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changes"]["schemas"], json!(["extra", "type"]));
}

#[tokio::test]
async fn a_stored_decision_refuses_invalid_text_and_names_a_card() {
    let s = rows().await;
    let (status, body) = s
        .post_text(
            APPLY,
            &s.owner,
            Some("w1"),
            "decisions: [{ord: 1, ref: \"  \"}]",
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "field_invalid", "{body}");
    assert_eq!(body["detail"]["path"], "/decisions/0/ref", "{body}");
    let (status, body) = s
        .post_text(
            APPLY,
            &s.owner,
            Some("w2"),
            "decisions: [{ord: 2, title: From A1}]",
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(
        body["detail"],
        json!({"card": true, "path": "/decisions/0"})
    );
    let file = "project_schemas: {extra: {version: abc, body: {}}}";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["detail"]["path"], "/project_schemas/extra/version");
}

#[tokio::test]
async fn an_exported_plan_with_a_successor_applies_with_no_change() {
    let s = rows().await;
    sqlx::query("UPDATE decision SET superseded_by = 2 WHERE id = 1")
        .execute(s.store.pool())
        .await
        .unwrap();
    let file = exported(&s).await;
    let before = version(&s).await;
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w"), &file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changes"], nothing(), "{body}");
    assert_eq!(version(&s).await, before);
}

/// An answer's diff as the plan event lists it: cards have their own events.
fn without_cards(diff: &Value) -> Value {
    let mut rows = diff.clone();
    rows.as_object_mut().unwrap().remove("cards");
    rows
}
