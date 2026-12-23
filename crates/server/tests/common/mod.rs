//! The schema endpoint harness: projects, plans, a session token, type settings, a
//! data schema and two cards.
#![allow(dead_code)]

pub mod web;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use cardplan_core::module::CardModule;
use cardplan_server::api;
use cardplan_server::app::plugins;
use cardplan_server::app::secret::Secret;
use cardplan_server::app::token;
use cardplan_server::app::write::App;
use cardplan_server::store::{AdminStore, Reads, SqliteStore};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::Row;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tower::ServiceExt;

pub const SESSION: &str = "cps_session-secret";
pub const WHOLE: &str = "cps_whole-project";

fn temp_db() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "cardplan-api-schema-layers-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("db.sqlite")
}

pub struct Server {
    pub router: Router,
    pub store: SqliteStore,
    pub owner: String,
}

/// Projects `demo` (plans `p1`, `p2`) and `other` (plan `x`), a session token bound to
/// `demo/p1`, project type settings where `code` applies `extra`, and cards A1 (p1) and
/// B1 (p2) of type `code` with `extra.model` set on A1 only.
pub async fn server() -> Server {
    server_with(vec![]).await
}

/// [`server`], with these plugins registered the way the server registers them at start.
pub async fn server_with(plugins: Vec<Box<dyn CardModule>>) -> Server {
    let (store, owner) = seeded().await;
    let registry = plugins::registry(&store.read().await.unwrap(), plugins)
        .await
        .unwrap();
    let secret = Secret::new("s".repeat(32)).unwrap();
    let app = Arc::new(App::with_registry(store.clone(), secret, registry));
    Server {
        router: api::router(app),
        store,
        owner,
    }
}

/// The store [`server`] serves, and the owner's token.
pub async fn seeded() -> (SqliteStore, String) {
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
        r#"INSERT INTO card (id, title, fields) VALUES
             (1, 'A1', '{"code": {"_v": 1, "value": "A1"}, "plan": {"_v": 1, "project_id": 1, "plan_id": 1},
               "type": {"_v": 1, "name": "code"}, "workflow": {"_v": 1, "state": "todo"},
               "lifecycle": {"_v": 1}, "links": {"_v": 1, "items": []},
               "extra": {"_v": 1, "model": "m1"},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}'),
             (2, 'B1', '{"code": {"_v": 1, "value": "B1"}, "plan": {"_v": 1, "project_id": 1, "plan_id": 2},
               "type": {"_v": 1, "name": "code"}, "workflow": {"_v": 1, "state": "todo"},
               "lifecycle": {"_v": 1}, "links": {"_v": 1, "items": []},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}')"#,
    ] {
        sqlx::query(sql).execute(store.pool()).await.unwrap();
    }
    (store, owner)
}

impl Server {
    /// Changes stored rows behind the API's back.
    pub async fn sql(&self, sql: &'static str) {
        sqlx::query(sql).execute(self.store.pool()).await.unwrap();
    }

    pub async fn send(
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

    /// A `POST` of `text` as it is (a plan file), answered as JSON.
    pub async fn post_text(
        &self,
        uri: &str,
        token: &str,
        key: Option<&str>,
        text: &str,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method("POST")
            .uri(uri)
            .header("authorization", format!("Bearer {token}"));
        if let Some(key) = key {
            request = request.header("idempotency-key", key);
        }
        let request = request.body(Body::from(text.to_owned())).unwrap();
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    /// A `GET` whose answer is returned as it came: status, content type and body.
    pub async fn get_raw(&self, uri: &str, token: &str) -> (StatusCode, Option<String>, Vec<u8>) {
        let request = Request::builder()
            .method("GET")
            .uri(uri)
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let kind = response
            .headers()
            .get("content-type")
            .map(|v| v.to_str().unwrap().to_owned());
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, kind, bytes.to_vec())
    }

    pub async fn put(&self, uri: &str, token: &str, key: &str, body: Value) -> (StatusCode, Value) {
        self.send("PUT", uri, Some(token), Some(key), Some(body))
            .await
    }

    pub async fn index(&self, card: i64) -> Vec<(String, String)> {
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
    pub async fn whole_project_session(&self) {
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

    pub async fn get(&self, uri: &str, token: &str) -> (StatusCode, Value) {
        self.send("GET", uri, Some(token), None, None).await
    }

    pub async fn payloads(&self) -> Vec<Value> {
        sqlx::query("SELECT payload FROM event ORDER BY id")
            .fetch_all(self.store.pool())
            .await
            .unwrap()
            .iter()
            .map(|r| serde_json::from_str(&r.get::<String, _>(0)).unwrap())
            .collect()
    }

    pub async fn events(&self) -> Vec<(String, Option<i64>, Option<i64>)> {
        sqlx::query("SELECT kind, project_id, plan_id FROM event ORDER BY id")
            .fetch_all(self.store.pool())
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect()
    }
}

pub fn extra(props: Value) -> Value {
    json!({ "properties": props })
}

pub fn names(list: &Value) -> Vec<(String, String)> {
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

/// Makes the cards of type `ty` in plan `plan_id` follow the workflow `workflow`.
pub async fn follow(s: &Server, plan_id: i64, ty: &str, workflow: &str) {
    sqlx::query(
        "INSERT INTO plan_workflow (plan_id, type, workflow_id)
         SELECT ?1, ?2, id FROM workflow WHERE name = ?3",
    )
    .bind(plan_id)
    .bind(ty)
    .bind(workflow)
    .execute(s.store.pool())
    .await
    .unwrap();
}

/// The states a prime's `allowed_next` offers, in order.
pub fn moves(prime: &Value) -> Value {
    let next = prime["allowed_next"].as_array().unwrap().iter();
    next.map(|m| m["to"].clone()).collect()
}
