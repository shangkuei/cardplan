//! `/api/v1/schemas/{project}[/plans/{plan}]` and their `PUT …/{name}`.

use super::{
    ApiError, Segments, Shared, Store, body, json_response, owner_writer, query, reader, segments,
    write_request, written,
};
use crate::app::schema;
use crate::store::Route;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::json;

type Params = Result<Query<Vec<(String, String)>>, QueryRejection>;

async fn listing<S: Store>(
    app: Shared<S>,
    headers: HeaderMap,
    params: Params,
    path: Segments<(String, Option<String>)>,
) -> Response {
    let run = async {
        let (read, caller) = reader(&app, &headers).await?;
        let query = query(params, &["raw"])?;
        let raw = match query.get("raw").map(String::as_str) {
            None | Some("0") => false,
            Some("1") => true,
            Some(_) => {
                return Err(ApiError::new(422, "field_invalid")
                    .with_detail(json!({"path": "?raw", "reason": "expected 0 or 1"})));
            }
        };
        let (project, plan) = segments(path, &caller)?;
        let listed = schema::list(
            &read,
            app.registry(),
            &caller,
            &project,
            plan.as_deref(),
            raw,
        )
        .await?
        .map_err(ApiError::from)?;
        Ok(json_response(200, &listed))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `GET /api/v1/schemas/{project}`: the project's merged schemas.
pub async fn of_project<S: Store>(
    State(app): State<Shared<S>>,
    path: Segments<String>,
    params: Params,
    headers: HeaderMap,
) -> Response {
    let path = path.map(|Path(project)| Path((project, None)));
    listing(app, headers, params, path).await
}

/// `GET /api/v1/schemas/{project}/plans/{plan}`: a plan's merged schemas.
pub async fn of_plan<S: Store>(
    State(app): State<Shared<S>>,
    path: Segments<(String, String)>,
    params: Params,
    headers: HeaderMap,
) -> Response {
    let path = path.map(|Path((project, plan))| Path((project, Some(plan))));
    listing(app, headers, params, path).await
}

async fn writing<S: Store>(
    app: Shared<S>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Params,
    raw: Result<Bytes, BytesRejection>,
    path: Segments<(String, Option<String>, String)>,
) -> Response {
    let run = async {
        let caller = owner_writer(&app, &headers).await?;
        query(params, &[])?;
        let raw = body(raw)?;
        let (project, plan, name) = segments(path, &caller)?;
        let route = Route {
            project: Some(project),
            card: None,
            plan: None,
            inbox: None,
            reservation: None,
        };
        let request = write_request(&caller, route, &method, &uri, &headers, &raw)?;
        let registry = app.registry();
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
    path: Segments<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Params,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    let path = path.map(|Path((project, name))| Path((project, None, name)));
    writing(app, method, uri, headers, params, raw, path).await
}

/// `PUT /api/v1/schemas/{project}/plans/{plan}/{name}`: writes a plan's extension, or the plan's
/// own type settings for the name `type` (owner).
pub async fn put_plan<S: Store>(
    State(app): State<Shared<S>>,
    path: Segments<(String, String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Params,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    let path = path.map(|Path((project, plan, name))| Path((project, Some(plan), name)));
    writing(app, method, uri, headers, params, raw, path).await
}
