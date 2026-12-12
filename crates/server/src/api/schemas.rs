//! `/api/v1/schemas/{project}[/{plan}]` and their `PUT …/{name}`.

use super::{
    ApiError, Shared, Store, body, caller, json_response, query, read, write_request, writer,
    written,
};
use crate::app::schema;
use crate::store::{Route, StoreError};
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use cardplan_core::module::Registry;
use serde_json::json;
use std::sync::LazyLock;

/// No plugins are registered yet: the built-in modules provide every behaviour.
pub(super) static REGISTRY: LazyLock<Result<Registry, String>> =
    LazyLock::new(|| Registry::new(vec![], &[]).map_err(|e| format!("registry: {e:?}")));

type Params = Result<Query<Vec<(String, String)>>, QueryRejection>;

async fn listing<S: Store>(
    app: Shared<S>,
    headers: HeaderMap,
    params: Params,
    project: String,
    plan: Option<String>,
) -> Response {
    let run = async {
        let read = read(&app).await?;
        let caller = caller(&read, &headers).await?;
        let query = query(params, &["raw"])?;
        let raw = match query.get("raw").map(String::as_str) {
            None | Some("0") => false,
            Some("1") => true,
            Some(_) => {
                return Err(ApiError::new(422, "field_invalid")
                    .with_detail(json!({"path": "?raw", "reason": "expected 0 or 1"})));
            }
        };
        let listed = schema::list(&read, &caller, &project, plan.as_deref(), raw)
            .await?
            .map_err(ApiError::from)?;
        Ok(json_response(200, &listed))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `GET /api/v1/schemas/{project}`: the project's merged schemas.
pub async fn of_project<S: Store>(
    State(app): State<Shared<S>>,
    Path(project): Path<String>,
    params: Params,
    headers: HeaderMap,
) -> Response {
    listing(app, headers, params, project, None).await
}

/// `GET /api/v1/schemas/{project}/{plan}`: a plan's merged schemas.
pub async fn of_plan<S: Store>(
    State(app): State<Shared<S>>,
    Path((project, plan)): Path<(String, String)>,
    params: Params,
    headers: HeaderMap,
) -> Response {
    listing(app, headers, params, project, Some(plan)).await
}

#[allow(clippy::too_many_arguments)]
async fn writing<S: Store>(
    app: Shared<S>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Params,
    raw: Result<Bytes, BytesRejection>,
    project: String,
    plan: Option<String>,
    name: String,
) -> Response {
    let run = async {
        let caller = writer(&app, &headers).await?;
        query(params, &[])?;
        let raw = body(raw)?;
        let route = Route {
            project: Some(project),
            card: None,
            plan: None,
        };
        let request = write_request(&caller, route, &method, &uri, &headers, &raw)?;
        let registry = REGISTRY
            .as_ref()
            .map_err(|e| ApiError::from(StoreError::Internal(e.clone())))?;
        Ok::<_, ApiError>(written(
            schema::put(&app, registry, &request, plan, name).await,
        ))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `PUT /api/v1/schemas/{project}/{name}`: writes a project-layer data schema, or the
/// project's type settings for the name `type` (owner).
pub async fn put_project<S: Store>(
    State(app): State<Shared<S>>,
    Path((project, name)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Params,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    writing(app, method, uri, headers, params, raw, project, None, name).await
}

/// `PUT /api/v1/schemas/{project}/{plan}/{name}`: writes a plan's extension, or the plan's
/// own type settings for the name `type` (owner).
pub async fn put_plan<S: Store>(
    State(app): State<Shared<S>>,
    Path((project, plan, name)): Path<(String, String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Params,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    writing(
        app,
        method,
        uri,
        headers,
        params,
        raw,
        project,
        Some(plan),
        name,
    )
    .await
}
