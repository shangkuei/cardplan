//! Editing a plan's settings: `PATCH /api/v1/plans/{project}/{plan}`.

mod common;

use axum::http::StatusCode;
use common::{SESSION, Server, server};
use serde_json::{Value, json};

const P1: &str = "/api/v1/plans/demo/p1";

async fn patch(s: &Server, uri: &str, key: &str, body: Value) -> (StatusCode, Value) {
    s.send("PATCH", uri, Some(&s.owner), Some(key), Some(body))
        .await
}

async fn exec(s: &Server, sql: &'static str) {
    sqlx::query(sql).execute(s.store.pool()).await.unwrap();
}

async fn event_count(s: &Server) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM event")
        .fetch_one(s.store.pool())
        .await
        .unwrap()
}

async fn read(s: &Server, uri: &str) -> Value {
    let (status, plan) = s.get(uri, &s.owner).await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    plan
}

#[tokio::test]
async fn an_edit_rewrites_the_settings_and_raises_the_version() {
    let s = server().await;
    let body = json!({
        "ifVersion": {"plan": 1},
        "title": "  Round two ",
        "kicker": "K",
        "lede": "# Lede",
        "revision": "r2",
        "lane_label": "Order",
        "preamble": "pre",
        "op_preamble": "op",
        "lanes": [{"key": "b", "title": "Second"}, {"key": "a", "title": "First", "note": "n"}],
        "phases": [{"key": "read", "title": "Read"}],
        "links": [{"label": "Doc", "url": "https://example.com/doc"}],
    });
    let (status, answer) = patch(&s, P1, "w1", body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer, json!({"version": 2}));
    let plan = read(&s, P1).await;
    let settings = &plan["plan"];
    assert_eq!(settings["title"], "Round two");
    assert_eq!(settings["kicker"], "K");
    assert_eq!(settings["lede"], "# Lede");
    assert_eq!(settings["revision"], "r2");
    assert_eq!(settings["lane_label"], "Order");
    assert_eq!(settings["preamble"], "pre");
    assert_eq!(settings["op_preamble"], "op");
    assert_eq!(settings["version"], 2);
    assert_ne!(settings["updated_at"], "t");
    assert_eq!(
        plan["lanes"],
        json!([
            {"key": "b", "title": "Second", "note": null},
            {"key": "a", "title": "First", "note": "n"},
        ])
    );
    assert_eq!(
        plan["phases"],
        json!([{"key": "read", "title": "Read", "note": null}])
    );
    assert_eq!(
        plan["links"],
        json!([{"label": "Doc", "url": "https://example.com/doc"}])
    );
    let events = s.events().await;
    assert_eq!(
        events.last().unwrap(),
        &("plan".to_owned(), Some(1), Some(1))
    );
    assert_eq!(
        s.payloads().await.last().unwrap(),
        &json!({"op": "edit", "changed": [
            "kicker", "lane_label", "lanes", "lede", "links", "op_preamble", "phases",
            "preamble", "revision", "title",
        ]})
    );
    // The same write id replays the answer.
    let (status, again) = patch(&s, P1, "w1", body).await;
    assert_eq!((status, again), (StatusCode::OK, json!({"version": 2})));
    assert_eq!(event_count(&s).await, 1);
}

#[tokio::test]
async fn missing_keys_stay_and_null_clears() {
    let s = server().await;
    exec(
        &s,
        "UPDATE plan SET kicker = 'K', lede = 'L', preamble = 'P', version = 3 WHERE id = 1",
    )
    .await;
    exec(
        &s,
        "INSERT INTO lane (plan_id, key, title, note, ord) VALUES (1, 'a', 'A', NULL, 1)",
    )
    .await;
    let (status, answer) = patch(
        &s,
        P1,
        "w1",
        json!({"ifVersion": {"plan": 3}, "kicker": null, "lede": "L2"}),
    )
    .await;
    assert_eq!((status, answer), (StatusCode::OK, json!({"version": 4})));
    let plan = read(&s, P1).await;
    assert_eq!(plan["plan"]["kicker"], Value::Null);
    assert_eq!(plan["plan"]["lede"], "L2");
    assert_eq!(plan["plan"]["preamble"], "P");
    assert_eq!(plan["plan"]["title"], "P1");
    assert_eq!(
        plan["lanes"],
        json!([{"key": "a", "title": "A", "note": null}])
    );
    assert_eq!(
        s.payloads().await.last().unwrap(),
        &json!({"op": "edit", "changed": ["kicker", "lede"]})
    );
}

#[tokio::test]
async fn an_edit_that_changes_nothing_keeps_the_version() {
    let s = server().await;
    exec(
        &s,
        "INSERT INTO lane (plan_id, key, title, note, ord) VALUES (1, 'a', 'A', NULL, 1)",
    )
    .await;
    let (status, answer) = patch(
        &s,
        P1,
        "w1",
        json!({"ifVersion": {"plan": 1}, "title": "P1", "workflows": {"default": "merge"},
               "lanes": [{"key": "a", "title": "A", "note": null}], "links": []}),
    )
    .await;
    assert_eq!((status, answer), (StatusCode::OK, json!({"version": 1})));
    assert_eq!(event_count(&s).await, 0);
    assert_eq!(read(&s, P1).await["plan"]["updated_at"], "t");
}

#[tokio::test]
async fn the_version_must_match() {
    let s = server().await;
    let (status, err) = patch(
        &s,
        P1,
        "w1",
        json!({"ifVersion": {"plan": 2}, "title": "New"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{err}");
    assert_eq!(err["code"], "version_conflict");
    assert_eq!(
        err["detail"],
        json!({"mismatches": [{"key": "plan", "expected": 2, "actual": 1}],
               "versions": {"plan": 1}})
    );
    // As other writes answer: a missing version is 400 `if_version_missing`, an
    // unknown key 400 `if_version_unknown`, a malformed one 422 `field_invalid`.
    for (body, code, detail) in [
        (
            json!({"title": "New"}),
            "if_version_missing",
            json!({"keys": ["plan"]}),
        ),
        (
            json!({"ifVersion": null, "title": "New"}),
            "if_version_missing",
            json!({"keys": ["plan"]}),
        ),
        (
            json!({"ifVersion": {}, "title": "New"}),
            "if_version_missing",
            json!({"keys": ["plan"]}),
        ),
        (
            json!({"ifVersion": {"plan": 1, "title": 1, "a": 1}}),
            "if_version_unknown",
            json!({"keys": ["a", "title"]}),
        ),
    ] {
        let (status, err) = patch(&s, P1, "w2", body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {err}");
        assert_eq!(
            (&err["code"], &err["detail"]),
            (&json!(code), &detail),
            "{body}"
        );
    }
    // A bad version is named first, even beside an unknown key.
    for (body, path) in [
        (json!({"ifVersion": {"plan": "1"}}), "/ifVersion/plan"),
        (json!({"ifVersion": {"plan": -1}}), "/ifVersion/plan"),
        (json!({"ifVersion": {"plan": 1, "x": "1"}}), "/ifVersion/x"),
        (json!({"ifVersion": [1]}), "/ifVersion"),
    ] {
        let (status, err) = patch(&s, P1, "w3", body.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {err}");
        assert_eq!(err["detail"]["path"], path, "{body}");
    }
}

#[tokio::test]
async fn bad_values_are_refused() {
    let s = server().await;
    for (body, path) in [
        (json!({"slug": "x"}), "/slug"),
        (json!({"title": null}), "/title"),
        (json!({"title": " "}), "/title"),
        (json!({"lane_label": null}), "/lane_label"),
        (json!({"kicker": 3}), "/kicker"),
        (json!({"lede": "x".repeat(100_001)}), "/lede"),
        (
            json!({"workflows": {"default": "nope"}}),
            "/workflows/default",
        ),
        (
            json!({"workflows": {"code": "merge"}}),
            "/workflows/default",
        ),
        (
            json!({"workflows": {"default": "merge", "code": "nope"}}),
            "/workflows/code",
        ),
        (json!({"lanes": {}}), "/lanes"),
        (
            json!({"lanes": [{"key": "a b", "title": "A"}]}),
            "/lanes/0/key",
        ),
        (
            json!({"lanes": [{"key": "a", "title": "A"}, {"key": "a", "title": "B"}]}),
            "/lanes/1/key",
        ),
        (json!({"phases": [{"key": "a"}]}), "/phases/0/title"),
        (
            json!({"phases": [{"key": "a", "title": "A", "ord": 1}]}),
            "/phases/0/ord",
        ),
        (
            json!({"lanes": [{"key": "a", "title": "A", "note": "x".repeat(2_001)}]}),
            "/lanes/0/note",
        ),
        (
            json!({"links": [{"label": "L", "url": "ftp://x"}]}),
            "/links/0/url",
        ),
        (
            json!({"links": [{"label": "L", "url": "https://"}]}),
            "/links/0/url",
        ),
        (json!({"links": [{"url": "https://x"}]}), "/links/0/label"),
        (
            json!({"links": [{"label": "L", "url": "https://a@evil.test/"}]}),
            "/links/0/url",
        ),
        (
            json!({"links": [{"label": "L", "url": "https://:80/"}]}),
            "/links/0/url",
        ),
        (
            json!({"links": [{"label": "L", "url": "https://x.test/\u{202e}gro"}]}),
            "/links/0/url",
        ),
        (
            json!({"lanes": [{"key": "ui\u{200b}", "title": "UI"}]}),
            "/lanes/0/key",
        ),
        (
            json!({"lanes": (0..201).map(|i| json!({"key": i.to_string(), "title": "T"})).collect::<Vec<_>>()}),
            "/lanes",
        ),
        (
            json!({"links": (0..51).map(|_| json!({"label": "L", "url": "https://x.test"})).collect::<Vec<_>>()}),
            "/links",
        ),
        (
            json!({"phases": [{"key": "\u{2800}", "title": "Blank"}]}),
            "/phases/0/key",
        ),
        (
            json!({"lanes": [{"key": "a", "title": "A", "a/b": 1}]}),
            "/lanes/0/a~1b",
        ),
        (
            json!({"links": [{"label": "L", "url": "https://x.test:8a/"}]}),
            "/links/0/url",
        ),
        (
            json!({"links": [{"label": "L", "url": "https://x.test:99999/"}]}),
            "/links/0/url",
        ),
        (
            json!({"links": [{"label": "L", "url": "http://[::1]evil.test/"}]}),
            "/links/0/url",
        ),
        (
            json!({"links": [{"label": "L", "url": "https://[::1"}]}),
            "/links/0/url",
        ),
        (
            json!({"links": [{"label": "L", "url": "https://x.test:+80/"}]}),
            "/links/0/url",
        ),
        (
            json!({"links": [{"label": "L", "url": "http://[:]/"}]}),
            "/links/0/url",
        ),
        (
            json!({"links": [{"label": "L", "url": "http://[1.2.3]/"}]}),
            "/links/0/url",
        ),
        (
            json!({"links": [{"label": "L", "url": "https://a<b.test/"}]}),
            "/links/0/url",
        ),
        (
            json!({"links": [{"label": "L", "url": "https://user@x.test/"}]}),
            "/links/0/url",
        ),
        (json!({"links": ["https://x.test/"]}), "/links/0"),
        (json!({"lanes": [3]}), "/lanes/0"),
        (json!({"workflows": 3}), "/workflows"),
        (
            json!({"lanes": [{"key": "a", "title": "A", "n~o": 1}]}),
            "/lanes/0/n~0o",
        ),
        (
            json!({"phases": (0..201).map(|i| json!({"key": i.to_string(), "title": "T"})).collect::<Vec<_>>()}),
            "/phases",
        ),
    ] {
        let mut body = body;
        body["ifVersion"] = json!({"plan": 1});
        let (status, err) = patch(&s, P1, "w1", body.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {err}");
        assert_eq!(err["code"], "field_invalid", "{body}");
        assert_eq!(err["detail"]["path"], path, "{body}");
    }
    assert_eq!(event_count(&s).await, 0);
}

#[tokio::test]
async fn new_workflows_must_fit_the_plans_cards() {
    let s = server().await;
    let edit = async |key: &str, version: u64, workflows: Value| {
        let body = json!({"ifVersion": {"plan": version}, "workflows": workflows});
        patch(&s, P1, key, body).await
    };
    let state = async |state: &str| {
        let sql =
            format!("UPDATE card SET fields = json_set(fields, '$.workflow.state', '{state}')");
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(s.store.pool())
            .await
            .unwrap();
    };
    // p1 holds A1, a code card: `merged` is no state of the other workflow. An archived
    // card counts too.
    state("merged").await;
    exec(
        &s,
        r#"UPDATE card SET fields = json_set(fields, '$.lifecycle.archived_at',
             '2026-12-10T09:00:00.000Z')"#,
    )
    .await;
    for workflows in [
        json!({"default": "deferrable"}),
        json!({"default": "merge", "code": "deferrable"}),
    ] {
        let (status, err) = edit("w1", 1, workflows).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
        assert_eq!(err["code"], "workflow_locked");
        assert_eq!(err["detail"], json!({"types": ["code"]}));
    }
    // A state no workflow has fits none.
    state("gone").await;
    let (_, err) = edit("w1", 1, json!({"default": "merge-pr"})).await;
    assert_eq!(err["code"], "workflow_locked");
    state("merged").await;
    // Types with no cards, and a workflow with the same states, are free to change.
    let workflows = json!({"default": "deferrable", "code": "merge-pr"});
    let (status, answer) = edit("w2", 1, workflows.clone()).await;
    assert_eq!((status, answer), (StatusCode::OK, json!({"version": 2})));
    assert_eq!(read(&s, P1).await["plan"]["workflows"], workflows);
    // `todo` is in every workflow, but one that records decisions is another matter.
    state("todo").await;
    let decide = json!({"default": "deferrable", "code": "deferrable-decide"});
    let (_, err) = edit("w3", 2, decide).await;
    assert_eq!(err["code"], "workflow_locked");
    // The map is sent whole: a type left out follows the default again.
    let (status, answer) = edit("w4", 2, json!({"default": "deferrable"})).await;
    assert_eq!((status, answer), (StatusCode::OK, json!({"version": 3})));
    let left = json!({"default": "deferrable"});
    assert_eq!(read(&s, P1).await["plan"]["workflows"], left);
}

#[tokio::test]
async fn lanes_and_phases_in_use_stay() {
    let s = server().await;
    exec(
        &s,
        "INSERT INTO lane (plan_id, key, title, note, ord) VALUES
           (1, 'a', 'A', NULL, 1), (1, 'b', 'B', NULL, 2), (1, 'm', 'M', NULL, 3),
           (1, 'free', 'Free', NULL, 4)",
    )
    .await;
    exec(
        &s,
        "INSERT INTO phase (plan_id, key, title, note, ord) VALUES
           (1, 'read', 'Read', NULL, 1), (1, 'low', 'Low', NULL, 2)",
    )
    .await;
    exec(
        &s,
        r#"UPDATE card SET fields = json_set(fields, '$.plan.lane', 'a', '$.plan.phase', 'read',
             '$.lifecycle.archived_at', '2026-12-10T09:00:00.000Z') WHERE id = 1"#,
    )
    .await;
    exec(
        &s,
        "INSERT INTO milestone (id, plan_id, code, title, body, lane_key) VALUES
           (1, 1, 'M1', 'T', NULL, 'm')",
    )
    .await;
    for (body, path, keys) in [
        (
            json!({"lanes": [{"key": "b", "title": "B"}]}),
            "/lanes",
            json!(["a", "m"]),
        ),
        (json!({"phases": []}), "/phases", json!(["read"])),
    ] {
        let mut body = body;
        body["ifVersion"] = json!({"plan": 1});
        let (status, err) = patch(&s, P1, "w1", body.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {err}");
        assert_eq!(err["code"], "still_referenced");
        assert_eq!(err["detail"], json!({"path": path, "keys": keys}));
    }
    // Unused keys go; used ones are retitled and reordered; new ones are added.
    let (status, answer) = patch(
        &s,
        P1,
        "w2",
        json!({"ifVersion": {"plan": 1},
               "lanes": [{"key": "m", "title": "Mile"}, {"key": "new", "title": "New"},
                         {"key": "a", "title": "A2"}],
               "phases": [{"key": "read", "title": "Read"}]}),
    )
    .await;
    assert_eq!((status, answer), (StatusCode::OK, json!({"version": 2})));
    let plan = read(&s, P1).await;
    assert_eq!(
        plan["lanes"],
        json!([
            {"key": "m", "title": "Mile", "note": null},
            {"key": "new", "title": "New", "note": null},
            {"key": "a", "title": "A2", "note": null},
        ])
    );
    assert_eq!(
        plan["phases"],
        json!([{"key": "read", "title": "Read", "note": null}])
    );
    assert_eq!(plan["milestones"][0]["lane"], "m");
}

#[tokio::test]
async fn only_the_owner_edits_an_active_plan() {
    let s = server().await;
    let body = json!({"ifVersion": {"plan": 1}, "title": "New"});
    let (status, err) = s
        .send("PATCH", P1, Some(SESSION), Some("w1"), Some(body.clone()))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{err}");
    assert_eq!(err["code"], "out_of_scope");
    let (status, err) = patch(&s, "/api/v1/plans/demo/nope", "w2", body.clone()).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{err}");
    exec(&s, "UPDATE plan SET status = 'archived' WHERE id = 1").await;
    // A session is refused before the archived plan is.
    let (status, err) = s
        .send("PATCH", P1, Some(SESSION), Some("w4"), Some(body.clone()))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{err}");
    assert_eq!(err["code"], "out_of_scope");
    let (status, err) = patch(&s, P1, "w3", body).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(err["code"], "plan_archived");
    assert_eq!(event_count(&s).await, 0);
}

#[tokio::test]
async fn stored_lists_come_back_unchanged_and_links_are_rewritten() {
    let s = server().await;
    // Items stored before these rules (a key with a space, an untrimmed title, a
    // relative URL) still round-trip.
    exec(
        &s,
        "INSERT INTO lane (plan_id, key, title, note, ord) VALUES (1, 'wave 1', ' W1 ', NULL, 1)",
    )
    .await;
    exec(
        &s,
        "INSERT INTO plan_link (plan_id, ord, label, url) VALUES
           (1, 1, 'One', '/docs/1'), (1, 2, 'Two', 'https://example.com/2')",
    )
    .await;
    let (status, answer) = patch(
        &s,
        P1,
        "w1",
        json!({"ifVersion": {"plan": 1}, "title": "New",
               "lanes": [{"key": "wave 1", "title": " W1 "}],
               "links": [{"label": "One", "url": "/docs/1"},
                         {"label": "Two", "url": "https://example.com/2"}]}),
    )
    .await;
    assert_eq!((status, answer), (StatusCode::OK, json!({"version": 2})));
    assert_eq!(
        s.payloads().await.last().unwrap(),
        &json!({"op": "edit", "changed": ["title"]})
    );
    let (status, answer) = patch(
        &s,
        P1,
        "w2",
        json!({"ifVersion": {"plan": 2},
               "links": [{"label": "Two", "url": "HTTPS://example.com/2"}]}),
    )
    .await;
    assert_eq!((status, answer), (StatusCode::OK, json!({"version": 3})));
    assert_eq!(
        read(&s, P1).await["links"],
        json!([{"label": "Two", "url": "HTTPS://example.com/2"}])
    );
    let (status, _) = patch(&s, P1, "w3", json!({"ifVersion": {"plan": 3}, "links": []})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(read(&s, P1).await["links"], json!([]));
}

#[tokio::test]
async fn a_merged_cards_lane_stays_and_a_stored_workflow_is_no_change() {
    let s = server().await;
    exec(
        &s,
        "INSERT INTO lane (plan_id, key, title, note, ord) VALUES (1, 'a', 'A', NULL, 1)",
    )
    .await;
    exec(
        &s,
        r#"UPDATE card SET fields = json_set(fields, '$.plan.lane', 'a',
             '$.lifecycle.merged_into', 2) WHERE id = 1"#,
    )
    .await;
    let (status, err) = patch(&s, P1, "w1", json!({"ifVersion": {"plan": 1}, "lanes": []})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(err["detail"], json!({"path": "/lanes", "keys": ["a"]}));
    for sql in [
        "INSERT INTO workflow (id, name) VALUES (99, 'custom')",
        "INSERT INTO workflow_state (workflow_id, key, label, class, ord, is_initial, is_review, rules)
           SELECT 99, key, label, class, ord, is_initial, is_review, rules
             FROM workflow_state WHERE workflow_id = 1",
    ] {
        exec(&s, sql).await;
    }
    exec(&s, "UPDATE plan SET workflow_id = 99 WHERE id = 1").await;
    let (status, answer) = patch(
        &s,
        P1,
        "w2",
        json!({"ifVersion": {"plan": 1}, "workflows": {"default": "custom"}}),
    )
    .await;
    assert_eq!((status, answer), (StatusCode::OK, json!({"version": 1})));
    // A type may keep it as the default changes, but no type may take it up.
    let edit = async |key: &str, version: u64, workflows: Value| {
        let body = json!({"ifVersion": {"plan": version}, "workflows": workflows});
        patch(&s, P1, key, body).await
    };
    let own = json!({"default": "merge", "code": "custom"});
    assert_eq!(edit("w3", 1, own.clone()).await.0, StatusCode::OK);
    let mut spread = own;
    spread["op"] = json!("custom");
    let (_, err) = edit("w4", 2, spread).await;
    assert_eq!(err["detail"]["path"], "/workflows/op", "{err}");
}

#[tokio::test]
async fn checks_run_in_order() {
    let s = server().await;
    // A stale version with a bad body names the body.
    let (status, err) = patch(&s, P1, "w1", json!({"ifVersion": {"plan": 9}, "title": 3})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(err["detail"]["path"], "/title");
    // So does a missing version.
    let (status, err) = patch(&s, P1, "w5", json!({"title": 3})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(err["detail"]["path"], "/title");
    // A stale version on an edit that would change nothing is still a conflict.
    let (status, err) = patch(&s, P1, "w2", json!({"ifVersion": {"plan": 9}})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{err}");
    // Good links of each form.
    let (status, answer) = patch(
        &s,
        P1,
        "w3",
        json!({"ifVersion": {"plan": 1}, "links": [
            {"label": "Port", "url": "https://x.test:8443/a"},
            {"label": "Six", "url": "http://[::1]:80/"},
        ]}),
    )
    .await;
    assert_eq!((status, answer), (StatusCode::OK, json!({"version": 2})));
    // An archived plan refuses before the body is read.
    exec(&s, "UPDATE plan SET status = 'archived' WHERE id = 1").await;
    let (status, err) = patch(&s, P1, "w4", json!({"title": 3})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(err["code"], "plan_archived");
}

#[tokio::test]
async fn stored_settings_come_back_unchanged() {
    let s = server().await;
    // Settings stored before these rules (an untrimmed title, a kicker with a
    // newline) are no change when sent back.
    exec(
        &s,
        "UPDATE plan SET title = ' P1 ', kicker = 'a
b' WHERE id = 1",
    )
    .await;
    let (status, answer) = patch(
        &s,
        P1,
        "w1",
        json!({"ifVersion": {"plan": 1}, "title": " P1 ", "kicker": "a\nb"}),
    )
    .await;
    assert_eq!((status, answer), (StatusCode::OK, json!({"version": 1})));
    assert_eq!(event_count(&s).await, 0);
    // A new value still goes through the rules.
    let (status, err) = patch(
        &s,
        P1,
        "w2",
        json!({"ifVersion": {"plan": 1}, "kicker": "c\nd"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(err["detail"]["path"], "/kicker");
}

#[tokio::test]
async fn links_end_their_host_where_a_browser_does() {
    let s = server().await;
    let (status, _) = patch(
        &s,
        P1,
        "w1",
        json!({"ifVersion": {"plan": 1},
               "links": [{"label": "L", "url": "https://x.test\\path"},
                         {"label": "M", "url": "http://[::1]:8080/"},
                         {"label": "N", "url": "https://हिन्दी.test/"}]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}
