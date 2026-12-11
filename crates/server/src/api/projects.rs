//! `/api/v1/projects` and `/api/v1/plans`.

use super::{ApiError, Shared, Store, caller, json_response, write_request, written};
use crate::app::project;
use crate::store::Route;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// `GET /api/v1/projects`: the projects the caller may read.
pub async fn list<S: Store>(State(app): State<Shared<S>>, headers: HeaderMap) -> Response {
    let run = async {
        let caller = caller(app.store(), &headers).await?;
        let rows = project::projects(app.store(), &caller).await?;
        let list: Vec<Value> = rows.iter().map(project::project_json).collect();
        Ok::<_, ApiError>(json_response(200, &json!({ "projects": list })))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `POST /api/v1/projects`: adds a project (owner).
pub async fn add<S: Store>(
    State(app): State<Shared<S>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let run = async {
        let caller = caller(app.store(), &headers).await?;
        let request = write_request(&caller, Route::default(), &method, &uri, &headers, &body)?;
        Ok::<_, ApiError>(written(project::add_project(&app, &request).await))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `GET /api/v1/plans[?project=SLUG]`: the plans the caller may read.
pub async fn plans<S: Store>(
    State(app): State<Shared<S>>,
    Query(query): Query<BTreeMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let run = async {
        if let Some(key) = query.keys().find(|k| *k != "project") {
            return Err(ApiError::new(400, "field_invalid")
                .with_detail(json!({"path": format!("?{key}"), "reason": "unknown parameter"})));
        }
        let caller = caller(app.store(), &headers).await?;
        let project = query.get("project").map(String::as_str);
        let rows = project::plans(app.store(), &caller, project).await?;
        let list: Vec<Value> = rows.iter().map(project::plan_json).collect();
        Ok(json_response(200, &json!({ "plans": list })))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `POST /api/v1/plans`: adds a plan to the project the body names (owner).
pub async fn add_plan<S: Store>(
    State(app): State<Shared<S>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let run = async {
        let caller = caller(app.store(), &headers).await?;
        let route = Route {
            project: project::plan_route(&body),
            card: None,
        };
        // A body naming no project routes nowhere; the logic still answers in order
        // (scope, then body).
        let request = write_request(&caller, route, &method, &uri, &headers, &body)?;
        Ok::<_, ApiError>(written(project::add_plan(&app, &request).await))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}
