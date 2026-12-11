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

fn temp_db() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "cardplan-api-{}-{}",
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

/// An empty database with an owner token, and projects `demo` (plans `p1`, `p2`) and
/// `other` (plan `x`), with a session token bound to `demo/p1`.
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

    async fn get(&self, uri: &str, token: &str) -> (StatusCode, Value) {
        self.send("GET", uri, Some(token), None, None).await
    }

    async fn post(&self, uri: &str, token: &str, key: &str, body: Value) -> (StatusCode, Value) {
        self.send("POST", uri, Some(token), Some(key), Some(body))
            .await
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

fn slugs(list: &Value, key: &str) -> Vec<String> {
    list[key]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| match p.get("project") {
            Some(project) => format!("{}/{}", project.as_str().unwrap(), p["slug"]),
            None => p["slug"].as_str().unwrap().to_owned(),
        })
        .map(|s| s.replace('"', ""))
        .collect()
}

#[tokio::test]
async fn requests_without_a_usable_token_are_refused_with_the_error_shape() {
    let s = server().await;
    for token in [None, Some("cpo_unknown")] {
        let (status, body) = s.send("GET", "/api/v1/projects", token, None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["code"], "token_invalid");
        assert!(body["message"].is_string());
        assert!(body.get("detail").is_none());
    }
}

#[tokio::test]
async fn unknown_routes_answer_not_found() {
    let s = server().await;
    let (status, body) = s.get("/api/v1/nothing", &s.owner).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "not_found");
}

#[tokio::test]
async fn an_owner_adds_a_project_once_per_write_id() {
    let s = server().await;
    let body = json!({"slug": "new-one", "repo": "someone/demo"});
    let (status, first) = s
        .post("/api/v1/projects", &s.owner, "w1", body.clone())
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        first,
        json!({"slug": "new-one", "name": "new-one", "repo": "someone/demo"})
    );
    let (status, again) = s
        .post("/api/v1/projects", &s.owner, "w1", body.clone())
        .await;
    assert_eq!((status, again), (StatusCode::CREATED, first));
    assert_eq!(s.events().await, [("project".into(), Some(3), None)]);

    let (status, err) = s
        .post("/api/v1/projects", &s.owner, "w1", json!({"slug": "else"}))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(err["code"], "write_id_reused");

    let (status, err) = s.post("/api/v1/projects", &s.owner, "w2", body).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(err["code"], "conflict");
    assert_eq!(err["detail"], json!({"constraint": "project_slug_taken"}));

    let (_, list) = s.get("/api/v1/projects", &s.owner).await;
    assert_eq!(slugs(&list, "projects"), ["demo", "new-one", "other"]);
    assert_eq!(list["projects"][1]["repo"], "someone/demo");
}

#[tokio::test]
async fn writes_need_a_well_formed_write_id() {
    let s = server().await;
    let body = json!({"slug": "new-one"});
    for key in [None, Some(""), Some("has space"), Some(&*"a".repeat(129))] {
        let (status, err) = s
            .send(
                "POST",
                "/api/v1/projects",
                Some(&s.owner),
                key,
                Some(body.clone()),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{key:?}");
        assert_eq!(err["code"], "write_id_missing");
    }
    assert!(s.events().await.is_empty());
}

#[tokio::test]
async fn project_bodies_are_checked() {
    let s = server().await;
    for (body, path) in [
        (json!([]), ""),
        (json!({}), "/slug"),
        (json!({"slug": "Bad"}), "/slug"),
        (json!({"slug": "ok", "name": " "}), "/name"),
        (json!({"slug": "ok", "repo": "nope"}), "/repo"),
        (json!({"slug": "ok", "extra": 1}), "/extra"),
    ] {
        let (status, err) = s
            .post("/api/v1/projects", &s.owner, "w", body.clone())
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(err["code"], "field_invalid");
        assert_eq!(err["detail"]["path"], path, "{body}");
    }
}

#[tokio::test]
async fn sessions_cannot_add_projects_or_plans() {
    let s = server().await;
    let (status, err) = s
        .post("/api/v1/projects", SESSION, "w1", json!({"slug": "mine"}))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(err["code"], "out_of_scope");
    let plan = json!({"project": "demo", "slug": "p3", "title": "P3", "workflow": "merge"});
    let (status, err) = s.post("/api/v1/plans", SESSION, "w2", plan).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(err["code"], "out_of_scope");
    assert!(s.events().await.is_empty());
}

#[tokio::test]
async fn an_owner_adds_a_plan_with_a_builtin_workflow() {
    let s = server().await;
    let body =
        json!({"project": "demo", "slug": "p3", "title": " Third ", "workflow": "deferrable"});
    let (status, plan) = s.post("/api/v1/plans", &s.owner, "w1", body).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        plan,
        json!({"project": "demo", "slug": "p3", "title": "Third", "workflow": "deferrable",
               "status": "active", "version": 1})
    );
    assert_eq!(s.events().await, [("plan".into(), Some(1), Some(4))]);
    let (_, list) = s.get("/api/v1/plans?project=demo", &s.owner).await;
    assert_eq!(slugs(&list, "plans"), ["demo/p1", "demo/p2", "demo/p3"]);
    assert_eq!(list["plans"][2]["workflow"], "deferrable");

    let dup = json!({"project": "demo", "slug": "p3", "title": "T", "workflow": "merge"});
    let (status, err) = s.post("/api/v1/plans", &s.owner, "w2", dup).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(err["detail"], json!({"constraint": "plan_slug_taken"}));
}

#[tokio::test]
async fn plan_bodies_are_checked() {
    let s = server().await;
    let (status, err) = s
        .post(
            "/api/v1/plans",
            &s.owner,
            "w1",
            json!({"project": "nope", "slug": "a", "title": "A", "workflow": "merge"}),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(err["code"], "not_found");
    for (body, path) in [
        (
            json!({"slug": "a", "title": "A", "workflow": "merge"}),
            "/project",
        ),
        (
            json!({"project": 1, "slug": "a", "title": "A", "workflow": "merge"}),
            "/project",
        ),
        (
            json!({"project": "demo", "slug": "a", "workflow": "merge"}),
            "/title",
        ),
        (
            json!({"project": "demo", "slug": "a", "title": "A"}),
            "/workflow",
        ),
        (
            json!({"project": "demo", "slug": "a", "title": "A", "workflow": "custom"}),
            "/workflow",
        ),
    ] {
        let (status, err) = s.post("/api/v1/plans", &s.owner, "w2", body.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(err["detail"]["path"], path, "{body}");
    }
    assert!(s.events().await.is_empty());
}

#[tokio::test]
async fn listings_show_only_what_the_caller_may_read() {
    let s = server().await;
    let (_, list) = s.get("/api/v1/projects", SESSION).await;
    assert_eq!(slugs(&list, "projects"), ["demo"]);
    let (_, list) = s.get("/api/v1/plans", SESSION).await;
    assert_eq!(slugs(&list, "plans"), ["demo/p1"]);
    let (_, list) = s.get("/api/v1/plans?project=other", SESSION).await;
    assert_eq!(slugs(&list, "plans"), Vec::<String>::new());
    let (_, list) = s.get("/api/v1/plans", &s.owner).await;
    assert_eq!(slugs(&list, "plans"), ["demo/p1", "demo/p2", "other/x"]);
    let (status, err) = s.get("/api/v1/plans?state=todo", &s.owner).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(err["code"], "field_invalid");
}
