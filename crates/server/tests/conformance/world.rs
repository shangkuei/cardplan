//! A running app on a store under test, driven the way clients drive it: over the REST
//! router, and through the app's write path for what has no route yet (tokens, web and
//! import writes).

use super::backend::Backend;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use cardplan_server::api;
use cardplan_server::app::secret::Secret;
use cardplan_server::app::token::{self, Caller};
use cardplan_server::app::write::{App, Incoming, prepare};
use cardplan_server::store::{Identity, Outcome, Reads, Route, WriteRequest};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

/// The secret the server starts with unless a case changes it.
pub const SECRET: &str = "conformance-secret-conformance-secret";

/// The lock wait the server starts with.
pub const BUSY: Duration = Duration::from_secs(5);

/// A short lock wait, for the case that runs into a held lock.
pub const SHORT_BUSY: Duration = Duration::from_millis(200);

pub fn secret(value: &str) -> Secret {
    Secret::new(value).unwrap()
}

/// An answer: status and JSON body (null when empty).
pub type Answer = (StatusCode, Value);

pub struct World<B: Backend> {
    // Dropped before the backend, which removes the store's files.
    pub app: Arc<App<B::Store>>,
    router: Router,
    /// The owner's token secret.
    pub owner: String,
    owner_caller: Caller,
    pub backend: B,
}

impl<B: Backend> World<B> {
    /// A new store, an owner token from `token bootstrap`, and the server started on it.
    pub async fn new() -> Self {
        let backend = B::create().await;
        let owner = token::bootstrap(&backend.store(), "owner")
            .await
            .unwrap()
            .token;
        let app = Arc::new(backend.start(secret(SECRET), BUSY).await);
        let owner_caller = token::authenticate(&app.store().read().await.unwrap(), &owner)
            .await
            .unwrap()
            .unwrap();
        Self {
            router: api::router(app.clone()),
            app,
            backend,
            owner,
            owner_caller,
        }
    }

    /// Project `demo` with plans `p1` (workflow `merge`, lane `l1`, phases `f1` and `f2`)
    /// and `p2` (workflow `deferrable`), and types: `code` (a PR in review, finish links
    /// only to `decide`, data schema `extra` with an x-indexed `model` and a `tag` not
    /// indexed), `op`, `decide` (records a decision when done) and `task` (finish links
    /// only to `op`).
    pub async fn demo() -> Self {
        let w = Self::new().await;
        w.ok(w.post("/api/v1/projects", "seed-project", json!({"slug": "demo"})))
            .await;
        for (slug, workflow) in [("p1", "merge"), ("p2", "deferrable")] {
            let body = json!({"project": "demo", "slug": slug, "title": slug, "workflows": {
                "default": workflow, "code": format!("{workflow}-pr"), "decide": "deferrable-decide"}});
            w.ok(w.post("/api/v1/plans", &format!("seed-{slug}"), body))
                .await;
        }
        let plan = json!({
            "ifVersion": {"plan": 1},
            "lanes": [{"key": "l1", "title": "L1"}],
            "phases": [{"key": "f1", "title": "F1"}, {"key": "f2", "title": "F2"}],
        });
        w.ok(w.patch("/api/v1/plans/demo/p1", "seed-lanes", plan))
            .await;
        let extra = json!({"properties": {
            "model": {"type": "string", "x-indexed": true},
            "tag": {"type": "string"},
        }});
        w.ok(w.put_schema("extra", "seed-extra", extra, 0)).await;
        let types = json!({"types": {
            "code": {"schemas": ["extra"], "handled_by": "session", "finish_targets": ["decide"]},
            "op": {"schemas": []},
            "decide": {"schemas": []},
            "task": {"schemas": [], "finish_targets": ["op"]},
        }});
        w.ok(w.put_schema("type", "seed-types", types, 0)).await;
        w
    }

    /// Starts a new server on the same store with `secret`, in place of the running one,
    /// which is dropped once the new one runs.
    pub async fn restart(&mut self, with: &str) {
        self.restart_with(with, BUSY).await;
    }

    /// [`World::restart`] with `busy` as the lock wait.
    pub async fn restart_with(&mut self, with: &str, busy: Duration) {
        let app = Arc::new(self.backend.start(secret(with), busy).await);
        self.router = api::router(app.clone());
        self.app = app;
    }

    pub async fn send(
        &self,
        method: &str,
        uri: &str,
        token: Option<&str>,
        key: Option<&str>,
        body: Option<Value>,
    ) -> Answer {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        if let Some(key) = key {
            request = request.header("idempotency-key", key);
        }
        let body = body.map_or_else(Body::empty, |v| Body::from(v.to_string()));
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

    /// An owner POST.
    pub async fn post(&self, uri: &str, key: &str, body: Value) -> Answer {
        self.send("POST", uri, Some(&self.owner), Some(key), Some(body))
            .await
    }

    /// An owner PATCH.
    pub async fn patch(&self, uri: &str, key: &str, body: Value) -> Answer {
        self.send("PATCH", uri, Some(&self.owner), Some(key), Some(body))
            .await
    }

    /// An owner GET.
    pub async fn get(&self, uri: &str) -> Answer {
        self.send("GET", uri, Some(&self.owner), None, None).await
    }

    /// Puts the project layer of the data schema `name` (`type` for type settings).
    pub async fn put_schema(
        &self,
        name: &str,
        key: &str,
        definition: Value,
        version: i64,
    ) -> Answer {
        let body = json!({"definition": definition, "ifVersion": version});
        self.send(
            "PUT",
            &format!("/api/v1/schemas/demo/{name}"),
            Some(&self.owner),
            Some(key),
            Some(body),
        )
        .await
    }

    /// Panics unless the answer is a success; returns its body.
    pub async fn ok(&self, answer: impl std::future::IntoFuture<Output = Answer>) -> Value {
        let (status, body) = answer.await;
        assert!(status.is_success(), "{status}: {body}");
        body
    }

    /// Adds card `code` of type `ty` to plan `plan` with these links (`[[to, kind], ..]`).
    pub async fn add(&self, plan: &str, code: &str, ty: &str, links: &[(&str, &str)]) {
        let items: Vec<Value> = links
            .iter()
            .map(|(to, kind)| json!({"to": to, "kind": kind}))
            .collect();
        let body = json!({
            "code": code,
            "title": format!("Card {code}"),
            "fields": {"type": {"name": ty}, "links": {"items": items}},
        });
        self.ok(self.post(
            &format!("/api/v1/plans/demo/{plan}/cards"),
            &format!("add-{code}"),
            body,
        ))
        .await;
    }

    /// The card `code` as the owner reads it.
    pub async fn card(&self, code: &str) -> Value {
        self.ok(self.get(&format!("/api/v1/cards/demo/{code}")))
            .await
    }

    /// A status or note write to `code` with `token`.
    pub async fn status(&self, token: &str, code: &str, key: &str, body: Value) -> Answer {
        self.send(
            "POST",
            &format!("/api/v1/cards/demo/{code}/status"),
            Some(token),
            Some(key),
            Some(body),
        )
        .await
    }

    /// A content edit of `code` by the owner.
    pub async fn edit(&self, code: &str, key: &str, body: Value) -> Answer {
        self.patch(&format!("/api/v1/cards/demo/{code}"), key, body)
            .await
    }

    /// Archives (`archive`) or unarchives `code` as the owner, sending `lifecycle` as
    /// `ifVersion.lifecycle`.
    pub async fn archive(&self, code: &str, archive: bool, key: &str, lifecycle: u64) -> Answer {
        let action = if archive { "archive" } else { "unarchive" };
        self.post(
            &format!("/api/v1/cards/demo/{code}/{action}"),
            key,
            json!({"ifVersion": {"lifecycle": lifecycle}}),
        )
        .await
    }

    /// The versions of `code`.
    pub async fn versions(&self, code: &str) -> Value {
        self.card(code).await["versions"].clone()
    }

    /// `ifVersion` naming the current versions of `keys` of `code`.
    pub async fn if_version(&self, code: &str, keys: &[&str]) -> Value {
        let versions = self.versions(code).await;
        Value::Object(
            keys.iter()
                .map(|k| ((*k).to_owned(), versions[*k].clone()))
                .collect(),
        )
    }

    /// A write request from the owner's token through the app, as a route without a
    /// project (token management).
    fn owner_request(&self, key: &str, path: &str, body: Value) -> WriteRequest {
        let body = body.to_string().into_bytes();
        prepare(Incoming {
            write_id: Some(key),
            identity: self.owner_caller.identity("cli"),
            route: Route::default(),
            method: "POST",
            path_and_query: path,
            body,
        })
        .unwrap()
    }

    /// Issues a session token bound to `plans` (`project/plan`); returns `(id, secret)`.
    pub async fn session(&self, key: &str, plans: &[&str]) -> (i64, String) {
        let body = json!({"actor": format!("session-{key}"), "scope": "session", "plans": plans});
        match self.issue(key, body).await {
            Outcome::Applied { response, .. } => (
                response["id"].as_i64().unwrap(),
                response["token"].as_str().unwrap().to_owned(),
            ),
            other => panic!("{other:?}"),
        }
    }

    /// Sends a token issue with `body` as the owner.
    pub async fn issue(&self, key: &str, body: Value) -> Outcome {
        token::issue(&self.app, &self.owner_request(key, "/api/v1/tokens", body))
            .await
            .unwrap()
    }

    /// Binds token `id` to more `plans` as the owner.
    pub async fn bind(&self, key: &str, id: i64, plans: &[&str]) -> Outcome {
        token::bind(
            &self.app,
            &self.owner_request(
                key,
                &format!("/api/v1/tokens/{id}/bind"),
                json!({"plans": plans}),
            ),
            id,
        )
        .await
        .unwrap()
    }

    /// Revokes token `id` as the owner.
    pub async fn revoke(&self, key: &str, id: i64) -> Outcome {
        token::revoke(
            &self.app,
            &self.owner_request(key, &format!("/api/v1/tokens/{id}/revoke"), json!({})),
            id,
        )
        .await
        .unwrap()
    }

    /// A status write to `code` from the web: no token, the owner's identity.
    pub fn web_status(&self, key: &str, code: &str, body: &Value) -> WriteRequest {
        let path = format!("/api/v1/cards/demo/{code}/status");
        prepare(Incoming {
            write_id: Some(key),
            identity: Identity {
                token_id: None,
                via: "web".into(),
                actor: "owner".into(),
            },
            route: Route {
                project: Some("demo".into()),
                card: Some(code.into()),
                plan: None,
                inbox: None,
                reservation: None,
            },
            method: "POST",
            path_and_query: &path,
            body: body.to_string().into_bytes(),
        })
        .unwrap()
    }

    /// The owner's identity on writes that come in through the app directly.
    pub fn owner_identity(&self, via: &str) -> Identity {
        self.owner_caller.identity(via)
    }

    /// The open inbox items, as the owner reads them.
    pub async fn inbox(&self) -> Vec<Value> {
        self.ok(self.get("/api/v1/inbox")).await["items"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }
}

/// The error code of a refused answer.
pub fn code(answer: &Answer) -> &str {
    answer.1["code"].as_str().unwrap_or_default()
}

/// Runs `a` and `b` on tasks of their own, released together by a barrier, so the
/// runtime's worker threads run them in parallel; returns both results.
pub async fn at_once<B, Fa, Fb, Ta, Tb>(
    w: &Arc<World<B>>,
    a: impl FnOnce(Arc<World<B>>) -> Fa,
    b: impl FnOnce(Arc<World<B>>) -> Fb,
) -> (Ta, Tb)
where
    B: Backend,
    Fa: std::future::Future<Output = Ta> + Send + 'static,
    Fb: std::future::Future<Output = Tb> + Send + 'static,
    Ta: Send + 'static,
    Tb: Send + 'static,
{
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let (fa, fb) = (a(w.clone()), b(w.clone()));
    let (ba, bb) = (barrier.clone(), barrier);
    let (a, b) = tokio::join!(
        tokio::spawn(async move {
            ba.wait().await;
            fa.await
        }),
        tokio::spawn(async move {
            bb.wait().await;
            fb.await
        }),
    );
    (a.unwrap(), b.unwrap())
}
