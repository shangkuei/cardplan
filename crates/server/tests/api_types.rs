mod common;

use axum::http::StatusCode;
use common::{Server, extra, names, server};
use serde_json::{Value, json};

impl Server {
    async fn put_types(
        &self,
        at: &str,
        key: &str,
        types: Value,
        version: i64,
    ) -> (StatusCode, Value) {
        self.put(
            &format!("/api/v1/schemas/demo/{at}"),
            &self.owner,
            key,
            json!({"definition": {"types": types}, "ifVersion": version}),
        )
        .await
    }

    async fn sql(&self, sql: &'static str) {
        sqlx::query(sql).execute(self.store.pool()).await.unwrap();
    }
}

fn first_issue(err: &Value) -> (&str, &str, &Value) {
    let issue = &err["detail"]["issues"][0];
    (
        issue["reason"].as_str().unwrap_or_default(),
        issue["path"].as_str().unwrap_or_default(),
        &issue["plan"],
    )
}

/// The type settings the fixture starts with, as a project layer.
fn seeded() -> Value {
    json!({"code": {"schemas": ["extra"]}, "op": {"schemas": []}})
}

#[tokio::test]
async fn an_owner_adds_types_at_both_layers() {
    let s = server().await;
    let mut types = seeded();
    types["task"] = json!({"schemas": ["extra"], "behaviours": ["pr_on_review"],
                           "preamble": "op_preamble", "finish_targets": ["op"]});
    let (status, answer) = s.put_types("type", "w1", types, 1).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer, json!({"name": "type", "plan": null, "version": 2}));

    let (status, answer) = s
        .put_types(
            "plans/p1/type",
            "w2",
            json!({"local": {"finish_targets": ["task"]}}),
            0,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    assert_eq!(answer, json!({"name": "type", "plan": "p1", "version": 1}));

    let (_, list) = s.get("/api/v1/schemas/demo/plans/p1", &s.owner).await;
    let config = list["schemas"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "config")
        .unwrap();
    let mut listed: Vec<&str> = config["definition"]["types"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    listed.sort();
    assert_eq!(listed, ["code", "local", "op", "task"]);
    let (_, p2) = s.get("/api/v1/schemas/demo/plans/p2?raw=1", &s.owner).await;
    assert!(names(&p2).is_empty());
    assert_eq!(
        s.events().await,
        [
            ("schema".into(), Some(1), None),
            ("schema".into(), Some(1), Some(1))
        ]
    );
    assert_eq!(
        s.payloads().await,
        [
            json!({"name": "type", "version": 2, "plan": null}),
            json!({"name": "type", "version": 1, "plan": "p1"})
        ]
    );
}

#[tokio::test]
async fn a_behaviour_setting_is_listed_and_applies_to_the_types_cards() {
    let s = server().await;
    let on = json!([{"name": "pr_on_review", "settings": {"stage": "done"}}]);
    let mut types = seeded();
    types["task"] = json!({"behaviours": on});
    types["plain"] = json!({"behaviours": ["pr_on_review"]});
    let (status, answer) = s.put_types("type", "w1", types, 1).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (_, list) = s.get("/api/v1/schemas/demo/plans/p1", &s.owner).await;
    let listed = list["schemas"].as_array().unwrap().iter();
    let config = listed.clone().find(|e| e["kind"] == "config").unwrap();
    let types = &config["definition"]["types"];
    assert_eq!(types["task"]["behaviours"], on);
    assert_eq!(types["plain"]["behaviours"], json!(["pr_on_review"]));

    let post = async |path: &str, key: &str, body: Value| {
        let path = format!("/api/v1/{path}");
        s.send("POST", &path, Some(&s.owner), Some(key), Some(body))
            .await
    };
    let new = json!({"code": "T1", "title": "T", "fields": {"type": {"name": "task"}}});
    let (status, answer) = post("plans/demo/p1/cards", "w2", new).await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    let to = |state: &str, pr: Value, version: u64| json!({"to": state, "pr": pr, "ifVersion": {"workflow": version}});
    for (key, state, version) in [("w3", "doing", 1), ("w4", "review", 2)] {
        let body = to(state, json!(null), version);
        let (status, answer) = post("cards/demo/T1/status", key, body).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }
    let finish = |pr: Value| to("merged", pr, 3);
    let (status, err) = post("cards/demo/T1/status", "w5", finish(json!(null))).await;
    assert_eq!(
        (status, &err["code"]),
        (StatusCode::UNPROCESSABLE_ENTITY, &json!("pr_required")),
        "{err}"
    );
    let (status, answer) = post("cards/demo/T1/status", "w6", finish(json!(12))).await;
    assert_eq!(status, StatusCode::OK, "{answer}");

    let (_, card) = s.get("/api/v1/cards/demo/T1", &s.owner).await;
    assert_eq!(card["behaviours"], json!(["pr_on_review"]));
    let (_, prime) = s.get("/api/v1/cards/demo/T1/prime", &s.owner).await;
    assert_eq!(prime["behaviours"], json!(["pr_on_review"]));
}

#[tokio::test]
async fn a_status_write_follows_the_stored_rules_and_callers() {
    let s = server().await;
    s.sql("UPDATE plan SET workflow_id = (SELECT id FROM workflow WHERE name = 'merge-pr')")
        .await;
    s.sql(
        r#"UPDATE workflow_transition SET owner_ok = 0, rules =
             '[{"rule": "require_field", "field": "workflow.note", "this_write": true}]'
           WHERE from_key = 'review' AND to_key = 'doing'"#,
    )
    .await;
    let post = async |path: &str, key: &str, body: Value| {
        let path = format!("/api/v1/{path}");
        let answer = s.send("POST", &path, Some(&s.owner), Some(key), Some(body));
        let (status, body) = answer.await;
        (status.as_u16(), body)
    };
    let new = json!({"code": "T1", "title": "T", "fields": {"type": {"name": "op"}}});
    assert_eq!(post("plans/demo/p1/cards", "w1", new).await.0, 201);
    let path = "cards/demo/T1/status";
    let to = |state: &str, version: u64| json!({"to": state, "ifVersion": {"workflow": version}});
    assert_eq!(post(path, "w2", to("doing", 1)).await.0, 200);
    let (status, err) = post(path, "w3", to("review", 2)).await;
    assert_eq!((status, &err["code"]), (422, &json!("field_required")));
    assert_eq!(err["detail"]["message"], "workflow.pr");
    let mut with_pr = to("review", 2);
    with_pr["pr"] = json!(12);
    assert_eq!(post(path, "w4", with_pr).await.0, 200);
    let (status, err) = post(path, "w5", to("doing", 3)).await;
    assert_eq!((status, &err["code"]), (422, &json!("bad_transition")));

    s.sql("UPDATE workflow_transition SET owner_ok = 1").await;
    let (status, err) = post(path, "w6", to("doing", 3)).await;
    assert_eq!((status, &err["code"]), (422, &json!("field_required")));
    assert_eq!(err["detail"]["message"], "workflow.note");

    // A rule no module provides, on any state, stops every move, and none is offered.
    let next = async || {
        let (_, prime) = s.get("/api/v1/cards/demo/T1/prime", &s.owner).await;
        prime["allowed_next"].clone()
    };
    assert_eq!(next().await, json!(["doing", "merged"]));
    s.sql(r#"UPDATE workflow_state SET rules = '[{"rule": "gone.rule"}]' WHERE key = 'todo'"#)
        .await;
    assert_eq!(next().await, json!([]));
    let (status, err) = post(path, "w7", to("merged", 3)).await;
    assert_eq!((status, &err["code"]), (500, &json!("internal")));
    let (_, card) = s.get("/api/v1/cards/demo/T1", &s.owner).await;
    assert_eq!(card["fields"]["workflow"]["state"], "review");
}

#[tokio::test]
async fn layers_never_share_a_type_name() {
    let s = server().await;
    let (status, err) = s
        .put_types("plans/p1/type", "w1", json!({"code": {}}), 0)
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(
        first_issue(&err),
        ("type_exists", "/types/code", &json!("p1"))
    );

    let (status, _) = s
        .put_types(
            "plans/p1/type",
            "w2",
            json!({"local": {"finish_targets": ["op"]}}),
            0,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    // A project type named like a plan's, or dropping one a plan's finish targets name.
    let mut types = seeded();
    types["local"] = json!({});
    let (status, err) = s.put_types("type", "w3", types, 1).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(
        first_issue(&err),
        ("type_exists", "/types/local", &json!("p1"))
    );
    let (status, err) = s
        .put_types("type", "w4", json!({"code": {"schemas": ["extra"]}}), 1)
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(
        first_issue(&err),
        (
            "unknown_type",
            "/types/local/finish_targets/0",
            &json!("p1")
        )
    );
}

#[tokio::test]
async fn settings_name_only_known_schemas_and_behaviours() {
    let s = server().await;
    for (types, reason, path) in [
        (
            json!({"code": {"schemas": ["extra", "nope"]}}),
            "unknown_schema",
            "/types/code/schemas/1",
        ),
        (
            json!({"code": {"schemas": ["extra"], "behaviours": ["fly"]}, "op": {}}),
            "unknown_behaviour",
            "/types/code/behaviours/0",
        ),
        (
            json!({"x": {"behaviours": [{"name": "pr_on_review", "settings": {"when": "x"}}]}}),
            "bad_setting",
            "/types/x/behaviours/0/settings/when",
        ),
        (
            json!({"code": {"schemas": "extra"}}),
            "malformed",
            "/types/code/schemas",
        ),
        (json!({"Code": {}}), "bad_name", "/types/Code"),
        (
            json!({"x": {"finish_targets": ["y"]}}),
            "unknown_type",
            "/types/x/finish_targets/0",
        ),
    ] {
        let (status, err) = s.put_types("type", "w", types.clone(), 1).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{types}");
        let (got, at, _) = first_issue(&err);
        assert_eq!((got, at), (reason, path), "{err}");
    }
    let (status, err) = s
        .put_types("plans/p1/type", "w", json!({"t": {"schemas": ["nope"]}}), 0)
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        first_issue(&err),
        ("unknown_schema", "/types/t/schemas/0", &json!("p1"))
    );
    assert!(s.events().await.is_empty());
}

#[tokio::test]
async fn types_with_cards_keep_their_rules() {
    let s = server().await;
    s.sql(
        r#"INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at) VALUES
             (1, NULL, 'strict', '{"properties": {"s": {"type": "string"}}, "required": ["s"]}', 1, 't'),
             (1, NULL, 'loose', '{"properties": {"l": {"type": "string"}}}', 1, 't')"#,
    )
    .await;
    for (code, reason, path) in [
        (json!(null), "type_in_use", "/types/code"),
        (
            json!({"schemas": ["extra"], "behaviours": ["pr_on_review"]}),
            "behaviours_changed",
            "/types/code/behaviours",
        ),
        (
            json!({"schemas": []}),
            "schema_removed",
            "/types/code/schemas",
        ),
        (
            json!({"schemas": ["extra", "strict"]}),
            "cards_do_not_conform",
            "/types/code/schemas/1",
        ),
    ] {
        let mut types = seeded();
        if code.is_null() {
            types.as_object_mut().unwrap().remove("code");
        } else {
            types["code"] = code;
        }
        let (status, err) = s.put_types("type", "w", types, 1).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
        let (got, at, _) = first_issue(&err);
        assert_eq!((got, at), (reason, path), "{err}");
    }
    // Optional schemas and a new preamble are fine, and `op` has no cards.
    let types = json!({"code": {"schemas": ["loose", "extra"], "preamble": "preamble"}});
    let (status, err) = s.put_types("type", "w2", types, 1).await;
    assert_eq!(status, StatusCode::OK, "{err}");
}

#[tokio::test]
async fn finish_targets_tighten_only_over_conforming_links() {
    let s = server().await;
    s.sql(
        r#"UPDATE card SET fields = json_set(fields, '$.links.items',
             json('[{"kind": "finish", "to": 2}]')) WHERE id = 1"#,
    )
    .await;
    let mut types = seeded();
    types["code"]["finish_targets"] = json!(["op"]);
    let (status, err) = s.put_types("type", "w1", types, 1).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(err["detail"]["issues"][0]["reason"], "links_do_not_conform");
    assert_eq!(err["detail"]["issues"][0]["detail"], json!(["A1"]));
    let mut types = seeded();
    types["code"]["finish_targets"] = json!(["code"]);
    let (status, err) = s.put_types("type", "w2", types, 1).await;
    assert_eq!(status, StatusCode::OK, "{err}");
}

#[tokio::test]
async fn new_schemas_on_a_type_are_indexed_and_role_checked() {
    let s = server().await;
    s.sql(
        r#"INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at) VALUES
             (1, NULL, 'tagged', '{"properties": {"t": {"type": "string", "x-indexed": true}}}', 1, 't'),
             (1, NULL, 'roled', '{"properties": {"m": {"type": "string", "x-role": "model"}}}', 1, 't')"#,
    )
    .await;
    s.sql(
        r#"UPDATE card SET fields = json_set(fields, '$.tagged', json('{"_v": 1, "t": "v"}'))
           WHERE id = 1"#,
    )
    .await;
    let mut types = seeded();
    types["code"]["schemas"] = json!(["extra", "tagged"]);
    let (status, err) = s.put_types("type", "w1", types, 1).await;
    assert_eq!(status, StatusCode::OK, "{err}");
    assert_eq!(s.index(1).await, [("tagged.t".into(), "v".into())]);

    let (status, _) = s
        .put(
            "/api/v1/schemas/demo/extra",
            &s.owner,
            "w2",
            json!({"definition": extra(json!({"model": {"type": "string", "x-role": "model"}})),
                   "ifVersion": 1}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, err) = s
        .put_types(
            "plans/p1/type",
            "w3",
            json!({"pt": {"schemas": ["extra", "roled"]}}),
            0,
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(err["detail"]["issues"][0]["reason"], "duplicate_role");
    assert_eq!(err["detail"]["issues"][0]["plan"], "p1");
}

#[tokio::test]
async fn type_settings_follow_the_write_rules() {
    let s = server().await;
    let body = json!({"definition": {"types": seeded()}, "ifVersion": 1});
    for uri in [
        "/api/v1/schemas/demo/type",
        "/api/v1/schemas/demo/plans/p1/type",
    ] {
        let (status, _) = s.put(uri, common::SESSION, "w1", body.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
    }
    let (status, err) = s
        .put(
            "/api/v1/schemas/demo/type",
            &s.owner,
            "w2",
            json!({"definition": {"types": seeded()}}),
        )
        .await;
    assert_eq!(
        (status, &err["code"]),
        (StatusCode::BAD_REQUEST, &json!("if_version_missing"))
    );
    let (status, err) = s.put_types("type", "w3", seeded(), 0).await;
    assert_eq!(
        (status, &err["code"]),
        (StatusCode::CONFLICT, &json!("version_conflict"))
    );
    let (status, same) = s.put_types("type", "w4", seeded(), 1).await;
    assert_eq!((status, &same["version"]), (StatusCode::OK, &json!(1)));
    assert!(s.events().await.is_empty());
}

#[tokio::test]
async fn plan_types_with_cards_keep_their_rules() {
    let s = server().await;
    let (status, _) = s
        .put_types(
            "plans/p1/type",
            "w1",
            json!({"pt": {"finish_targets": null}}),
            0,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    // An archived card of the plan type, linked to a `code` card.
    s.sql(
        r#"INSERT INTO card (id, code, title, fields) VALUES
             (3, 'P1', 'P1', '{"plan": {"_v": 1, "project_id": 1, "plan_id": 1},
               "type": {"_v": 1, "name": "pt"}, "workflow": {"_v": 1, "state": "todo"},
               "lifecycle": {"_v": 1, "archived_at": "2026-12-10T08:00:00.000Z"},
               "links": {"_v": 1, "items": [{"kind": "finish", "to": 1}]},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}')"#,
    )
    .await;
    let (status, err) = s.put_types("plans/p1/type", "w2", json!({}), 1).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(
        first_issue(&err),
        ("type_in_use", "/types/pt", &json!("p1"))
    );
    let (status, err) = s
        .put_types(
            "plans/p1/type",
            "w3",
            json!({"pt": {"finish_targets": ["op"]}}),
            1,
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(
        first_issue(&err),
        (
            "links_do_not_conform",
            "/types/pt/finish_targets",
            &json!("p1")
        )
    );
    let (status, err) = s
        .put_types(
            "plans/p1/type",
            "w4",
            json!({"pt": {"finish_targets": null, "behaviours": ["pr_on_review"]}}),
            1,
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(
        first_issue(&err),
        ("behaviours_changed", "/types/pt/behaviours", &json!("p1"))
    );
    // A new indexed schema on the plan type reindexes its cards.
    s.sql(
        r#"INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at)
           VALUES (1, NULL, 'tagged', '{"properties": {"t": {"type": "string", "x-indexed": true}}}', 1, 't')"#,
    )
    .await;
    s.sql(r#"UPDATE card SET fields = json_set(fields, '$.tagged', json('{"_v": 1, "t": "v"}')) WHERE id = 3"#)
        .await;
    let (status, err) = s
        .put_types(
            "plans/p1/type",
            "w5",
            json!({"pt": {"finish_targets": ["code"], "schemas": ["tagged"]}}),
            1,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{err}");
    assert!(s.index(3).await.contains(&("tagged.t".into(), "v".into())));
}

#[tokio::test]
async fn a_project_write_checks_roles_in_every_plan() {
    let s = server().await;
    s.sql(
        r#"INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at) VALUES
             (1, NULL, 'roled', '{"properties": {"m": {"type": "string"}}}', 1, 't'),
             (1, 2, 'roled', '{"properties": {"m": {"x-role": "model"}}}', 1, 't'),
             (1, NULL, 'other', '{"properties": {"o": {"type": "string", "x-role": "model"}}}', 1, 't')"#,
    )
    .await;
    let mut types = seeded();
    types["both"] = json!({"schemas": ["roled", "other"]});
    let (status, err) = s.put_types("type", "w1", types, 1).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    let issue = &err["detail"]["issues"][0];
    assert_eq!(
        (&issue["reason"], &issue["plan"]),
        (&json!("duplicate_role"), &json!("p2"))
    );
}

#[tokio::test]
async fn schemas_are_judged_where_the_cards_are() {
    let s = server().await;
    // `loose` is optional at the project layer, required in p2's extension; `op` gets a
    // card in p1 only.
    s.sql(
        r#"INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at) VALUES
             (1, NULL, 'loose', '{"properties": {"l": {"type": "string"}}}', 1, 't'),
             (1, 2, 'loose', '{"properties": {}, "required": ["l"]}', 1, 't')"#,
    )
    .await;
    s.sql(
        r#"INSERT INTO card (id, code, title, fields) VALUES
             (3, 'O1', 'O1', '{"plan": {"_v": 1, "project_id": 1, "plan_id": 1},
               "type": {"_v": 1, "name": "op"}, "workflow": {"_v": 1, "state": "todo"},
               "lifecycle": {"_v": 1}, "links": {"_v": 1, "items": []},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}')"#,
    )
    .await;
    let mut types = seeded();
    types["op"]["schemas"] = json!(["loose"]);
    let (status, err) = s.put_types("type", "w1", types, 1).await;
    assert_eq!(status, StatusCode::OK, "{err}");
    // `code` has a card in p2, where `loose` is required.
    let mut types = seeded();
    types["op"]["schemas"] = json!(["loose"]);
    types["code"]["schemas"] = json!(["extra", "loose"]);
    let (status, err) = s.put_types("type", "w2", types, 2).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(
        first_issue(&err),
        (
            "cards_do_not_conform",
            "/types/code/schemas/1",
            &Value::Null
        )
    );
    assert_eq!(err["detail"]["issues"][0]["detail"], json!(["B1"]));
}

#[tokio::test]
async fn more_refusals_name_their_scope() {
    let s = server().await;
    // Two project types defined by two plans are both reported.
    for sql in [
        r#"INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at) VALUES
             (1, 1, 'type', '{"types": {"x": {}}}', 1, 't'),
             (1, 2, 'type', '{"types": {"x": {}}}', 1, 't'),
             (1, NULL, 'other', '{"properties": {"o": {"type": "string", "x-role": "model"}}}', 1, 't'),
             (1, NULL, 'strict', '{"properties": {"s": {"type": "string"}}, "required": ["s"]}', 1, 't')"#,
    ] {
        s.sql(sql).await;
    }
    let mut types = seeded();
    types["x"] = json!({});
    let (status, err) = s.put_types("type", "w1", types, 1).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    let plans: Vec<&Value> = err["detail"]["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| &i["plan"])
        .collect();
    assert_eq!(plans, [&json!("p1"), &json!("p2")]);

    // A role clash at the project layer itself.
    s.sql(
        r#"UPDATE schema_def SET body = '{"properties": {"model": {"type": "string", "x-role": "model"}}}'
           WHERE name = 'extra'"#,
    )
    .await;
    let mut types = seeded();
    types["new"] = json!({"schemas": ["extra", "other"]});
    let (status, err) = s.put_types("type", "w2", types, 1).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    let issue = &err["detail"]["issues"][0];
    assert_eq!(
        (&issue["reason"], &issue["plan"]),
        (&json!("duplicate_role"), &Value::Null)
    );

    // Plan-layer refusals name the plan.
    s.sql(
        r#"INSERT INTO card (id, code, title, fields) VALUES
             (3, 'X1', 'X1', '{"plan": {"_v": 1, "project_id": 1, "plan_id": 1},
               "type": {"_v": 1, "name": "x"}, "workflow": {"_v": 1, "state": "todo"},
               "lifecycle": {"_v": 1}, "links": {"_v": 1, "items": []},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}')"#,
    )
    .await;
    for (x, reason, path) in [
        (
            json!({"schemas": ["strict"]}),
            "cards_do_not_conform",
            "/types/x/schemas/0",
        ),
        (
            json!({"behaviours": ["fly"]}),
            "unknown_behaviour",
            "/types/x/behaviours/0",
        ),
    ] {
        let (status, err) = s.put_types("plans/p1/type", "w3", json!({"x": x}), 1).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
        assert_eq!(first_issue(&err), (reason, path, &json!("p1")));
    }

    // A type without cards may go.
    let (status, err) = s
        .put_types("type", "w4", json!({"code": {"schemas": ["extra"]}}), 1)
        .await;
    assert_eq!(status, StatusCode::OK, "{err}");
}

#[tokio::test]
async fn a_project_type_write_reindexes_each_plan_by_its_own_layers() {
    let s = server().await;
    // `tagged.t` is indexed only by p2's extension; both cards hold a value.
    for sql in [
        r#"INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at) VALUES
             (1, NULL, 'tagged', '{"properties": {"t": {"type": "string"}}}', 1, 't'),
             (1, 2, 'tagged', '{"properties": {"t": {"x-indexed": true}}}', 1, 't')"#,
        r#"UPDATE card SET fields = json_set(fields, '$.tagged', json('{"_v": 1, "t": "v"}'))"#,
    ] {
        s.sql(sql).await;
    }
    let mut types = seeded();
    types["code"]["schemas"] = json!(["extra", "tagged"]);
    let (status, err) = s.put_types("type", "w1", types, 1).await;
    assert_eq!(status, StatusCode::OK, "{err}");
    assert!(s.index(1).await.is_empty());
    assert_eq!(s.index(2).await, [("tagged.t".into(), "v".into())]);
}

#[tokio::test]
async fn unchanged_schema_lists_keep_the_roles_they_had() {
    let s = server().await;
    // Stored data already gives `code` two `model` roles; a preamble change still passes.
    for sql in [
        r#"INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at) VALUES
             (1, NULL, 'other', '{"properties": {"o": {"type": "string", "x-role": "model"}}}', 1, 't')"#,
        r#"UPDATE schema_def SET body = '{"properties": {"model": {"type": "string", "x-role": "model"}}}'
           WHERE name = 'extra'"#,
        r#"UPDATE schema_def SET body = '{"types": {"code": {"schemas": ["extra", "other"]}, "op": {"schemas": []}}}'
           WHERE name = 'type'"#,
    ] {
        s.sql(sql).await;
    }
    let types = json!({"code": {"schemas": ["extra", "other"], "preamble": "preamble"},
                       "op": {"schemas": []}});
    let (status, err) = s.put_types("type", "w1", types, 1).await;
    assert_eq!(status, StatusCode::OK, "{err}");
}

#[tokio::test]
async fn existing_values_are_checked_when_a_type_gains_a_schema() {
    let s = server().await;
    // A1 already holds a fitting `strict` value, B1 a wrong one.
    for sql in [
        r#"INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at) VALUES
             (1, NULL, 'strict', '{"properties": {"s": {"type": "string"}}, "required": ["s"]}', 1, 't')"#,
        r#"UPDATE card SET fields = json_set(fields, '$.strict', json('{"_v": 1, "s": "ok"}'))
           WHERE code = 'A1'"#,
        r#"UPDATE card SET fields = json_set(fields, '$.strict', json('{"_v": 1, "s": 5}'))
           WHERE code = 'B1'"#,
    ] {
        s.sql(sql).await;
    }
    let mut types = seeded();
    types["code"]["schemas"] = json!(["extra", "strict"]);
    let (status, err) = s.put_types("type", "w1", types.clone(), 1).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(
        first_issue(&err),
        (
            "cards_do_not_conform",
            "/types/code/schemas/1",
            &Value::Null
        )
    );
    assert_eq!(err["detail"]["issues"][0]["detail"], json!(["B1"]));
    // Once every card fits, the required field is no reason to refuse.
    s.sql(r#"UPDATE card SET fields = json_set(fields, '$.strict.s', 'fine') WHERE code = 'B1'"#)
        .await;
    let (status, err) = s.put_types("type", "w2", types, 1).await;
    assert_eq!(status, StatusCode::OK, "{err}");
}
