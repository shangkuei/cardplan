use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use cardplan_server::api;
use cardplan_server::app::secret::Secret;
use cardplan_server::app::token;
use cardplan_server::app::write::App;
use cardplan_server::store::{AdminStore, SqliteStore};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::Row;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tower::ServiceExt;

const SESSION: &str = "cps_session-secret";
const WHOLE: &str = "cps_whole-project";

fn temp_db() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "cardplan-api-schemas-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("db.sqlite")
}

struct Server {
    router: Router,
    store: SqliteStore,
    owner: String,
}

/// Projects `demo` (plans `p1`, `p2`) and `other` (plan `x`), a session token bound to
/// `demo/p1`, project type settings where `code` applies `extra`, and cards A1 (p1) and
/// B1 (p2) of type `code` with `extra.model` set on A1 only.
async fn server() -> Server {
    let store = SqliteStore::open(&temp_db(), Duration::from_secs(5))
        .await
        .unwrap();
    store.migrate().await.unwrap();
    let owner = token::bootstrap(&store, "owner").await.unwrap().token;
    for sql in [
        "INSERT INTO project (id, slug, name, created_at) VALUES
           (1, 'demo', 'Demo', 't'), (2, 'other', 'Other', 't')",
        "INSERT INTO plan (id, project_id, slug, title, workflow_id, created_at, updated_at)
           VALUES (1, 1, 'p1', 'P1', 1, 't', 't'), (2, 1, 'p2', 'P2', 2, 't', 't'),
                  (3, 2, 'x', 'X', 1, 't', 't')",
    ] {
        sqlx::query(sql).execute(store.pool()).await.unwrap();
    }
    sqlx::query("INSERT INTO token (id, actor, hash, scope, created_at) VALUES (9, 'sess', ?, 'session', 't')")
        .bind(token::hash(SESSION))
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO token_scope (token_id, project_id, plan_id) VALUES (9, 1, 1)")
        .execute(store.pool())
        .await
        .unwrap();
    for sql in [
        r#"INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at) VALUES
             (1, NULL, 'type', '{"types": {"code": {"schemas": ["extra"]}, "op": {"schemas": []}}}', 1, 't'),
             (1, NULL, 'extra', '{"properties": {"model": {"type": "string"}}}', 1, 't')"#,
        r#"INSERT INTO card (id, code, title, fields) VALUES
             (1, 'A1', 'A1', '{"plan": {"_v": 1, "project_id": 1, "plan_id": 1},
               "type": {"_v": 1, "name": "code"}, "workflow": {"_v": 1, "state": "todo"},
               "lifecycle": {"_v": 1}, "links": {"_v": 1, "items": []},
               "extra": {"_v": 1, "model": "m1"},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}'),
             (2, 'B1', 'B1', '{"plan": {"_v": 1, "project_id": 1, "plan_id": 2},
               "type": {"_v": 1, "name": "code"}, "workflow": {"_v": 1, "state": "todo"},
               "lifecycle": {"_v": 1}, "links": {"_v": 1, "items": []},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}')"#,
    ] {
        sqlx::query(sql).execute(store.pool()).await.unwrap();
    }
    let secret = Secret::new("s".repeat(32)).unwrap();
    let app = Arc::new(App::new(store.clone(), secret));
    Server {
        router: api::router(app),
        store,
        owner,
    }
}

impl Server {
    async fn send(
        &self,
        method: &str,
        uri: &str,
        token: Option<&str>,
        key: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        if let Some(key) = key {
            request = request.header("idempotency-key", key);
        }
        let body = match body {
            Some(v) => Body::from(v.to_string()),
            None => Body::empty(),
        };
        let response = self
            .router
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, value)
    }

    async fn put(&self, uri: &str, token: &str, key: &str, body: Value) -> (StatusCode, Value) {
        self.send("PUT", uri, Some(token), Some(key), Some(body))
            .await
    }

    async fn index(&self, card: i64) -> Vec<(String, String)> {
        sqlx::query("SELECT path, value FROM card_index WHERE card_id = ? ORDER BY path, value")
            .bind(card)
            .fetch_all(self.store.pool())
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect()
    }

    /// Adds a session token, [`WHOLE`], bound to the whole of project `demo`.
    async fn whole_project_session(&self) {
        for sql in [
            "INSERT INTO token (id, actor, hash, scope, created_at) VALUES (10, 'all', ?, 'session', 't')",
            "INSERT INTO token_scope (token_id, project_id, plan_id) VALUES (10, 1, NULL)",
        ] {
            sqlx::query(sql)
                .bind(token::hash(WHOLE))
                .execute(self.store.pool())
                .await
                .unwrap();
        }
    }

    async fn get(&self, uri: &str, token: &str) -> (StatusCode, Value) {
        self.send("GET", uri, Some(token), None, None).await
    }

    async fn payloads(&self) -> Vec<Value> {
        sqlx::query("SELECT payload FROM event ORDER BY id")
            .fetch_all(self.store.pool())
            .await
            .unwrap()
            .iter()
            .map(|r| serde_json::from_str(&r.get::<String, _>(0)).unwrap())
            .collect()
    }

    async fn events(&self) -> Vec<(String, Option<i64>, Option<i64>)> {
        sqlx::query("SELECT kind, project_id, plan_id FROM event ORDER BY id")
            .fetch_all(self.store.pool())
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect()
    }
}

fn extra(props: Value) -> Value {
    json!({ "properties": props })
}

fn names(list: &Value) -> Vec<(String, String)> {
    list["schemas"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["name"].as_str().unwrap().to_owned(),
                s["kind"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[tokio::test]
async fn an_owner_adds_and_extends_a_project_schema() {
    let s = server().await;
    let def = extra(
        json!({"model": {"type": "string"}, "effort": {"type": "string", "enum": ["S", "M"]}}),
    );
    let body = json!({"definition": def, "ifVersion": 1});
    let (status, answer) = s
        .put("/api/v1/schemas/demo/extra", &s.owner, "w1", body.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer, json!({"name": "extra", "plan": null, "version": 2}));
    let (status, again) = s
        .put("/api/v1/schemas/demo/extra", &s.owner, "w1", body)
        .await;
    assert_eq!((status, &again), (StatusCode::OK, &answer));
    assert_eq!(s.events().await, [("schema".into(), Some(1), None)]);
    assert_eq!(
        s.payloads().await,
        [json!({"name": "extra", "version": 2, "plan": null})]
    );

    let (status, list) = s.get("/api/v1/schemas/demo?raw=1", &s.owner).await;
    assert_eq!(status, StatusCode::OK);
    let raw = &list["schemas"].as_array().unwrap();
    assert_eq!(raw.len(), 2);
    assert_eq!(raw[0]["name"], "extra");
    assert_eq!(raw[0]["version"], 2);
    assert_eq!(raw[0]["definition"], def);
    assert_eq!(raw[1]["kind"], "config");

    // Sending the same definition again changes nothing.
    let (status, same) = s
        .put(
            "/api/v1/schemas/demo/extra",
            &s.owner,
            "w2",
            json!({"definition": def, "ifVersion": 2}),
        )
        .await;
    assert_eq!(
        (status, same["version"].clone()),
        (StatusCode::OK, json!(2))
    );
    assert_eq!(s.events().await.len(), 1);

    let (status, created) = s
        .put(
            "/api/v1/schemas/demo/notes",
            &s.owner,
            "w3",
            json!({"definition": extra(json!({"text": {"type": "string"}})), "ifVersion": 0}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(created["version"], 1);
}

#[tokio::test]
async fn versions_are_checked() {
    let s = server().await;
    let def = extra(json!({"model": {"type": "string"}, "more": {"type": "string"}}));
    let (status, err) = s
        .put(
            "/api/v1/schemas/demo/extra",
            &s.owner,
            "w1",
            json!({"definition": def}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(err["code"], "if_version_missing");
    let (status, err) = s
        .put(
            "/api/v1/schemas/demo/extra",
            &s.owner,
            "w2",
            json!({"definition": def, "ifVersion": 0}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(err["code"], "version_conflict");
    assert_eq!(err["detail"]["mismatches"][0]["actual"], 1);
    assert_eq!(err["detail"]["versions"], json!({"extra": 1}));
    // The version is checked before an unchanged definition is answered.
    let (status, err) = s
        .put(
            "/api/v1/schemas/demo/extra",
            &s.owner,
            "w3",
            json!({"definition": extra(json!({"model": {"type": "string"}})), "ifVersion": 0}),
        )
        .await;
    assert_eq!(
        (status, &err["code"]),
        (StatusCode::CONFLICT, &json!("version_conflict"))
    );
    let (status, err) = s
        .send(
            "PUT",
            "/api/v1/schemas/demo/extra",
            Some(&s.owner),
            None,
            Some(json!({"definition": def, "ifVersion": 1})),
        )
        .await;
    assert_eq!(
        (status, &err["code"]),
        (StatusCode::BAD_REQUEST, &json!("write_id_missing"))
    );
    assert!(s.events().await.is_empty());
}

#[tokio::test]
async fn incompatible_changes_are_refused() {
    let s = server().await;
    for (name, def, reason) in [
        ("extra", extra(json!({})), "field_removed"),
        (
            "extra",
            extra(json!({"model": {"type": "integer"}})),
            "type_changed",
        ),
        ("type", json!({"types": {}}), "reserved_name"),
        (
            "extra",
            json!({"properties": {"model": {"type": "string"}}, "$ref": "x"}),
            "unsupported_keyword",
        ),
    ] {
        let (status, err) = s
            .put(
                &format!("/api/v1/schemas/demo/{name}"),
                &s.owner,
                "w",
                json!({"definition": def, "ifVersion": 1}),
            )
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{def}");
        assert_eq!(err["code"], "schema_incompatible");
        assert_eq!(err["detail"]["issues"][0]["reason"], reason, "{err}");
    }
    assert!(s.events().await.is_empty());
}

/// An archived card (B3) and a card merged into B1 (B4), both in p2, of a type that
/// lists `extra`, and with no field values: conformance checks still cover them.
const ARCHIVED_AND_MERGED: &str = r#"INSERT INTO card (id, code, title, fields) VALUES
     (4, 'B3', 'B3', '{"plan": {"_v": 1, "project_id": 1, "plan_id": 2},
       "type": {"_v": 1, "name": "code"}, "workflow": {"_v": 1, "state": "todo"},
       "lifecycle": {"_v": 1, "archived_at": "2026-12-10T09:00:00.000Z"},
       "links": {"_v": 1, "items": []},
       "audit": {"updated_at": "2026-12-10T09:00:00.000Z"}}'),
     (5, 'B4', 'B4', '{"plan": {"_v": 1, "project_id": 1, "plan_id": 2},
       "type": {"_v": 1, "name": "code"}, "workflow": {"_v": 1, "state": "todo"},
       "lifecycle": {"_v": 1, "merged_into": 2}, "links": {"_v": 1, "items": []},
       "audit": {"updated_at": "2026-12-10T09:00:00.000Z"}}')"#;

#[tokio::test]
async fn a_plan_extension_must_fit_the_cards_it_applies_to() {
    let s = server().await;
    let narrow = json!({"definition": {"properties": {}, "required": ["model"]}, "ifVersion": 0});
    // B2 in p2 is of a type without the schema, so it does not count.
    sqlx::query(
        r#"INSERT INTO card (id, code, title, fields) VALUES
             (3, 'B2', 'B2', '{"plan": {"_v": 1, "project_id": 1, "plan_id": 2},
               "type": {"_v": 1, "name": "op"}, "workflow": {"_v": 1, "state": "todo"},
               "lifecycle": {"_v": 1}, "links": {"_v": 1, "items": []},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}')"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    sqlx::query(ARCHIVED_AND_MERGED)
        .execute(s.store.pool())
        .await
        .unwrap();
    // B1, archived B3 and merged B4 in p2 have no model.
    let (status, err) = s
        .put(
            "/api/v1/schemas/demo/p2/extra",
            &s.owner,
            "w1",
            narrow.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(err["detail"]["issues"][0]["reason"], "cards_do_not_conform");
    assert_eq!(
        err["detail"]["issues"][0]["detail"],
        json!(["B1", "B3", "B4"])
    );
    // A1 in p1 has one.
    let (status, ok) = s
        .put("/api/v1/schemas/demo/p1/extra", &s.owner, "w2", narrow)
        .await;
    assert_eq!(status, StatusCode::CREATED, "{ok}");
    assert_eq!(ok, json!({"name": "extra", "plan": "p1", "version": 1}));
    assert_eq!(s.events().await, [("schema".into(), Some(1), Some(1))]);

    // A plan cannot extend a schema the project does not define.
    let (status, err) = s
        .put(
            "/api/v1/schemas/demo/p1/nothing",
            &s.owner,
            "w3",
            json!({"definition": extra(json!({})), "ifVersion": 0}),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(err["detail"]["issues"][0]["reason"], "no_project_schema");
    assert_eq!(err["detail"]["issues"][0]["plan"], "p1");
    // Only the project layer carries a title.
    let (status, err) = s
        .put(
            "/api/v1/schemas/demo/p2/extra",
            &s.owner,
            "w5",
            json!({"definition": {"title": "x", "properties": {}}, "ifVersion": 0}),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(
        err["detail"]["issues"][0]["reason"],
        "keyword_not_for_layer"
    );
    assert_eq!(err["detail"]["issues"][0]["plan"], "p2");

    // A plan of another project is not found here.
    for uri in [
        "/api/v1/schemas/demo/nope/extra",
        "/api/v1/schemas/demo/x/extra",
    ] {
        let (status, err) = s
            .put(
                uri,
                &s.owner,
                "w4",
                json!({"definition": extra(json!({})), "ifVersion": 0}),
            )
            .await;
        assert_eq!(
            (status, err["code"].as_str()),
            (StatusCode::NOT_FOUND, Some("not_found")),
            "{uri}"
        );
    }
}

#[tokio::test]
async fn a_schema_listed_before_it_is_defined_can_be_written() {
    let s = server().await;
    for sql in [
        r#"UPDATE schema_def SET body = '{"types": {"code": {"schemas": ["extra", "later"]}}}'
           WHERE name = 'type'"#,
        r#"UPDATE card SET fields = json_set(fields, '$.later', json('{"_v": 1, "n": "v"}'))
           WHERE id = 1"#,
        ARCHIVED_AND_MERGED,
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    let indexed = extra(json!({"model": {"type": "string", "x-indexed": true}}));
    let (status, err) = s
        .put(
            "/api/v1/schemas/demo/extra",
            &s.owner,
            "w1",
            json!({"definition": indexed, "ifVersion": 1}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{err}");
    assert_eq!(s.index(1).await, [("extra.model".into(), "m1".into())]);
    // The new schema applies at once to the cards of types that list it, archived and
    // merged ones included: B1, B3 and B4 have no value.
    let (status, err) = s
        .put(
            "/api/v1/schemas/demo/later",
            &s.owner,
            "w2",
            json!({"definition": {"properties": {"n": {"type": "string"}}, "required": ["n"]},
                   "ifVersion": 0}),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(
        err["detail"]["issues"],
        json!([{"reason": "cards_do_not_conform", "detail": ["B1", "B3", "B4"], "path": "", "plan": "p2"}])
    );
    // Its indexed fields are backfilled for those cards.
    let (status, err) = s
        .put(
            "/api/v1/schemas/demo/later",
            &s.owner,
            "w3",
            json!({"definition": extra(json!({"n": {"type": "string", "x-indexed": true}})),
                   "ifVersion": 0}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{err}");
    assert_eq!(
        s.index(1).await,
        [
            ("extra.model".into(), "m1".into()),
            ("later.n".into(), "v".into())
        ]
    );
}

#[tokio::test]
async fn a_role_is_checked_against_a_plans_own_types() {
    let s = server().await;
    for sql in [
        r#"INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at) VALUES
             (1, NULL, 'more', '{"properties": {"m": {"type": "string", "x-role": "model"}}}', 1, 't'),
             (1, 2, 'type', '{"types": {"pt": {"schemas": ["extra", "more"]}}}', 1, 't')"#,
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    let (status, err) = s
        .put(
            "/api/v1/schemas/demo/extra",
            &s.owner,
            "w1",
            json!({"definition": extra(json!({"model": {"type": "string", "x-role": "model"}})),
                   "ifVersion": 1}),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    let issue = &err["detail"]["issues"][0];
    assert_eq!(issue["reason"], "duplicate_role", "{err}");
    assert_eq!(issue["plan"], "p2", "{err}");
}

#[tokio::test]
async fn a_plan_layer_role_may_not_repeat_one_of_the_type() {
    let s = server().await;
    for sql in [
        r#"INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at)
           VALUES (1, NULL, 'more', '{"properties": {"m": {"type": "string", "x-role": "model"}}}', 1, 't')"#,
        r#"UPDATE schema_def SET body = '{"types": {"code": {"schemas": ["extra", "more"]}}}'
           WHERE name = 'type'"#,
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    let (status, err) = s
        .put(
            "/api/v1/schemas/demo/p1/extra",
            &s.owner,
            "w1",
            json!({"definition": {"properties": {"model": {"x-role": "model"}}}, "ifVersion": 0}),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    let issue = &err["detail"]["issues"][0];
    assert_eq!(issue["reason"], "duplicate_role", "{err}");
    assert_eq!(issue["plan"], "p1", "{err}");
}

#[tokio::test]
async fn adding_and_removing_x_indexed_rewrites_the_index() {
    let s = server().await;
    sqlx::query(
        r#"UPDATE card SET fields = json_set(fields, '$.plan.lane', 'L1',
             '$.links.items', json('[{"kind": "start", "to": 2}]'))
           WHERE id = 1"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let paths =
        |rows: Vec<(String, String)>| -> Vec<String> { rows.into_iter().map(|(p, _)| p).collect() };
    let indexed = extra(json!({"model": {"type": "string", "x-indexed": true}}));
    let (status, _) = s
        .put(
            "/api/v1/schemas/demo/extra",
            &s.owner,
            "w1",
            json!({"definition": indexed, "ifVersion": 1}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    // The built-in rows are written again alongside the schema's.
    assert_eq!(
        paths(s.index(1).await),
        ["extra.model", "links.start", "plan.lane"]
    );
    assert!(s.index(2).await.is_empty());

    let plain = extra(json!({"model": {"type": "string"}}));
    let (status, _) = s
        .put(
            "/api/v1/schemas/demo/extra",
            &s.owner,
            "w2",
            json!({"definition": plain, "ifVersion": 2}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(paths(s.index(1).await), ["links.start", "plan.lane"]);
}

#[tokio::test]
async fn an_index_stays_while_any_layer_marks_it() {
    let s = server().await;
    sqlx::query(
        r#"UPDATE card SET fields = json_set(fields, '$.extra', json('{"_v": 1, "model": "m2"}'))
           WHERE id = 2"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let marked = json!({"properties": {"model": {"x-indexed": true}}});
    let (status, err) = s
        .put(
            "/api/v1/schemas/demo/p1/extra",
            &s.owner,
            "w1",
            json!({"definition": marked, "ifVersion": 0}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{err}");
    assert_eq!(s.index(1).await, [("extra.model".into(), "m1".into())]);
    assert!(s.index(2).await.is_empty());

    let indexed = extra(json!({"model": {"type": "string", "x-indexed": true}}));
    let (status, _) = s
        .put(
            "/api/v1/schemas/demo/extra",
            &s.owner,
            "w2",
            json!({"definition": indexed, "ifVersion": 1}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(s.index(2).await, [("extra.model".into(), "m2".into())]);

    let plain = extra(json!({"model": {"type": "string"}}));
    let (status, _) = s
        .put(
            "/api/v1/schemas/demo/extra",
            &s.owner,
            "w3",
            json!({"definition": plain, "ifVersion": 2}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(s.index(1).await, [("extra.model".into(), "m1".into())]);
    assert!(s.index(2).await.is_empty());
}

#[tokio::test]
async fn a_role_may_appear_once_per_type() {
    let s = server().await;
    sqlx::query(
        r#"INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at)
           VALUES (1, NULL, 'more', '{"properties": {"m": {"type": "string"}}}', 1, 't')"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    sqlx::query(
        r#"UPDATE schema_def SET body = '{"types": {"code": {"schemas": ["extra", "more"]}}}'
           WHERE name = 'type'"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (status, _) = s
        .put(
            "/api/v1/schemas/demo/extra",
            &s.owner,
            "w1",
            json!({"definition": extra(json!({"model": {"type": "string", "x-role": "model"}})), "ifVersion": 1}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, err) = s
        .put(
            "/api/v1/schemas/demo/more",
            &s.owner,
            "w2",
            json!({"definition": extra(json!({"m": {"type": "string", "x-role": "model"}})), "ifVersion": 1}),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(err["detail"]["issues"][0]["reason"], "duplicate_role");
}

#[tokio::test]
async fn listings_merge_the_layers_and_follow_the_read_scope() {
    let s = server().await;
    let (status, _) = s
        .put(
            "/api/v1/schemas/demo/p1/extra",
            &s.owner,
            "w1",
            json!({"definition": {"properties": {"model": {"enum": ["m1"]}}}, "ifVersion": 0}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, list) = s.get("/api/v1/schemas/demo/p1", SESSION).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        names(&list),
        [
            ("plan", "builtin"),
            ("type", "builtin"),
            ("workflow", "builtin"),
            ("lifecycle", "builtin"),
            ("links", "builtin"),
            ("audit", "builtin"),
            ("type", "config"),
            ("extra", "data"),
        ]
        .map(|(a, b)| (a.to_owned(), b.to_owned()))
    );
    let extra_def = &list["schemas"][7]["definition"];
    assert_eq!(
        extra_def["properties"]["model"],
        json!({"type": "string", "enum": ["m1"]})
    );
    assert_eq!(
        list["schemas"][6]["definition"]["types"]["code"]["schemas"],
        json!(["extra"])
    );
    let (_, project) = s.get("/api/v1/schemas/demo", SESSION).await;
    assert_eq!(
        project["schemas"][7]["definition"]["properties"]["model"],
        json!({"type": "string"})
    );
    for (uri, token, code) in [
        ("/api/v1/schemas/demo/p2", SESSION, "out_of_scope"),
        ("/api/v1/schemas/other", SESSION, "out_of_scope"),
        ("/api/v1/schemas/demo/nope", &*s.owner, "not_found"),
        ("/api/v1/schemas/nope", &*s.owner, "not_found"),
    ] {
        let (_, err) = s.get(uri, token).await;
        assert_eq!(err["code"], code, "{uri}");
    }
    let (status, _) = s.get("/api/v1/schemas/demo?raw=2", &s.owner).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let (status, raw) = s.get("/api/v1/schemas/demo/p1?raw=1", SESSION).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        raw["schemas"],
        json!([{"name": "extra", "kind": "data", "version": 1,
                "definition": {"properties": {"model": {"enum": ["m1"]}}}}])
    );
    let (status, _) = s.get("/api/v1/schemas/demo/p2?raw=1", SESSION).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // A session bound to the whole project learns nothing about plans that do not exist.
    s.whole_project_session().await;
    let (status, err) = s.get("/api/v1/schemas/demo/nope", WHOLE).await;
    assert_eq!(
        (status, &err["code"]),
        (StatusCode::FORBIDDEN, &json!("out_of_scope"))
    );
    let (status, _) = s.get("/api/v1/schemas/demo/p2", WHOLE).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn type_settings_are_listed_only_where_they_apply() {
    let s = server().await;
    sqlx::query("UPDATE schema_def SET plan_id = 2 WHERE name = 'type'")
        .execute(s.store.pool())
        .await
        .unwrap();
    let (_, p1) = s.get("/api/v1/schemas/demo/p1", &s.owner).await;
    assert!(!names(&p1).contains(&("type".into(), "config".into())));
    let (_, project) = s.get("/api/v1/schemas/demo", &s.owner).await;
    assert!(!names(&project).contains(&("type".into(), "config".into())));
    let (status, p2) = s.get("/api/v1/schemas/demo/p2", &s.owner).await;
    assert_eq!(status, StatusCode::OK, "{p2}");
    assert!(names(&p2).contains(&("type".into(), "config".into())));
}

#[tokio::test]
async fn sessions_cannot_write_schemas() {
    let s = server().await;
    s.whole_project_session().await;
    let (status, err) = s
        .put(
            "/api/v1/schemas/demo/p1/extra",
            SESSION,
            "w1",
            json!({"definition": extra(json!({})), "ifVersion": 0}),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(err["code"], "out_of_scope");
    let body = json!({"definition": extra(json!({})), "ifVersion": 1});
    for (uri, token, status) in [
        ("/api/v1/schemas/demo/extra", SESSION, StatusCode::FORBIDDEN),
        (
            "/api/v1/schemas/other/extra",
            SESSION,
            StatusCode::FORBIDDEN,
        ),
        (
            "/api/v1/schemas/nope/extra",
            &*s.owner,
            StatusCode::NOT_FOUND,
        ),
        (
            "/api/v1/schemas/demo/p1/type",
            &*s.owner,
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        ("/api/v1/schemas/demo/extra", WHOLE, StatusCode::FORBIDDEN),
        (
            "/api/v1/schemas/demo/p1/extra",
            WHOLE,
            StatusCode::FORBIDDEN,
        ),
    ] {
        let (got, _) = s.put(uri, token, "w2", body.clone()).await;
        assert_eq!(got, status, "{uri}");
    }
    assert!(s.events().await.is_empty());
}

#[tokio::test]
async fn bodies_are_checked() {
    let s = server().await;
    let def = extra(json!({"model": {"type": "string"}}));
    for (i, body) in [
        json!({"definition": def, "ifVersion": 1, "x": 1}),
        json!({"ifVersion": 1}),
        json!({"definition": def, "ifVersion": -1}),
        json!({"definition": def, "ifVersion": "1"}),
        json!([def]),
    ]
    .into_iter()
    .enumerate()
    {
        let (status, err) = s
            .put(
                "/api/v1/schemas/demo/extra",
                &s.owner,
                &format!("w{i}"),
                body.clone(),
            )
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(err["code"], "field_invalid", "{body}");
    }
    assert!(s.events().await.is_empty());
}

#[tokio::test]
async fn a_plan_layer_changes_later_within_its_rules() {
    let s = server().await;
    let first = json!({"properties": {"model": {"enum": ["m1", "m2"], "x-indexed": true}}});
    let (status, answer) = s
        .put(
            "/api/v1/schemas/demo/p1/extra",
            &s.owner,
            "w1",
            json!({"definition": first, "ifVersion": 0}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    assert_eq!(answer, json!({"name": "extra", "plan": "p1", "version": 1}));
    assert_eq!(s.events().await, [("schema".into(), Some(1), Some(1))]);
    assert_eq!(s.index(1).await, [("extra.model".into(), "m1".into())]);

    let unmarked = json!({"properties": {"model": {"enum": ["m1", "m2"]}}});
    let (status, answer) = s
        .put(
            "/api/v1/schemas/demo/p1/extra",
            &s.owner,
            "w2",
            json!({"definition": unmarked, "ifVersion": 1}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["version"], 2);
    assert!(s.index(1).await.is_empty());
    let (_, raw) = s.get("/api/v1/schemas/demo/p1?raw=1", &s.owner).await;
    assert_eq!(raw["schemas"][0]["version"], 2);
    assert_eq!(raw["schemas"][0]["definition"], unmarked);

    let (status, err) = s
        .put(
            "/api/v1/schemas/demo/p1/extra",
            &s.owner,
            "w3",
            json!({"definition": {"properties": {"model": {"enum": ["m1"]}}}, "ifVersion": 2}),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    let issue = &err["detail"]["issues"][0];
    assert_eq!(issue["reason"], "enum_narrowed", "{err}");
    assert_eq!(issue["plan"], "p1", "{err}");

    // A project change that breaks the extension names the plan by its slug.
    let (status, err) = s
        .put(
            "/api/v1/schemas/demo/extra",
            &s.owner,
            "w4",
            json!({"definition": extra(json!({"model": {"type": "integer"}})), "ifVersion": 1}),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert!(
        err["detail"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["plan"] == "p1"),
        "{err}"
    );
    assert_eq!(s.events().await.len(), 2);
}
