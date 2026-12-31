//! `/api/v1/projects` and `/api/v1/plans`.

use super::{
    ApiError, Segments, Shared, Store, body, check_request, json_response, owner_writer, query,
    reader, segments, write_request, written,
};
use crate::app::{apply, export, plan, project, stats};
use crate::store::Route;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, QueryRejection};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, Method, Uri, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

/// The media type of a plan export.
pub const YAML: &str = "application/yaml; charset=utf-8";

/// `GET /api/v1/projects`: the projects the caller may read.
pub async fn list<S: Store>(
    State(app): State<Shared<S>>,
    raw: Result<Query<Vec<(String, String)>>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let run = async {
        let (read, caller) = reader(&app, &headers).await?;
        query(raw, &[])?;
        let rows = project::projects(&read, &caller).await?;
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
    params: Result<Query<Vec<(String, String)>>, QueryRejection>,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    let run = async {
        let caller = owner_writer(&app, &headers).await?;
        query(params, &[])?;
        let raw = body(raw)?;
        let request = write_request(&caller, Route::default(), &method, &uri, &headers, &raw)?;
        Ok::<_, ApiError>(written(project::add_project(&app, &request).await))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `GET /api/v1/plans[?project=SLUG]`: the plans the caller may read. A project the
/// caller cannot reach is `not_found` for owners and `out_of_scope` for sessions.
pub async fn plans<S: Store>(
    State(app): State<Shared<S>>,
    raw: Result<Query<Vec<(String, String)>>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let run = async {
        let (read, caller) = reader(&app, &headers).await?;
        let query = query(raw, &["project"])?;
        let project = query.get("project").map(String::as_str);
        if project.is_some_and(|p| !project::valid_slug(p)) {
            return Err(ApiError::new(422, "field_invalid")
                .with_detail(json!({"path": "?project", "reason": "expected a project slug"})));
        }
        let rows = project::plans(&read, &caller, project)
            .await?
            .map_err(ApiError::from)?;
        let list: Vec<Value> = stats::with_stats(&read, &rows).await?;
        Ok::<_, ApiError>(json_response(200, &json!({ "plans": list })))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `GET /api/v1/plans/{project}/{plan}`: one plan with its lanes, phases, links,
/// milestones, decisions and cards.
pub async fn one<S: Store>(
    State(app): State<Shared<S>>,
    path: Segments<(String, String)>,
    raw: Result<Query<Vec<(String, String)>>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let run = async {
        let (read, caller) = reader(&app, &headers).await?;
        query(raw, &[])?;
        let (project, slug) = segments(path, &caller)?;
        let found = plan::plan(&read, app.registry(), &caller, &project, &slug)
            .await?
            .map_err(ApiError::from)?;
        Ok::<_, ApiError>(json_response(200, &found))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `GET /api/v1/plans/{project}/{plan}/export`: the plan's content as YAML.
pub async fn export<S: Store>(
    State(app): State<Shared<S>>,
    path: Segments<(String, String)>,
    raw: Result<Query<Vec<(String, String)>>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let run = async {
        let (read, caller) = reader(&app, &headers).await?;
        query(raw, &[])?;
        let (project, slug) = segments(path, &caller)?;
        let text = export::export(&read, app.registry(), &caller, &project, &slug)
            .await?
            .map_err(ApiError::from)?;
        let kind = [(header::CONTENT_TYPE, YAML)];
        Ok::<_, ApiError>((kind, text).into_response())
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `POST /api/v1/plans/{project}/{plan}/apply`: applies a plan file (YAML) to the plan
/// (owner); with `?check=1`, answers only what it would change, and keeps nothing. With
/// `?ifVersion=N`, a plan whose version is not N answers 409 `version_conflict`.
pub async fn apply<S: Store>(
    State(app): State<Shared<S>>,
    path: Segments<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Result<Query<Vec<(String, String)>>, QueryRejection>,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    let run = async {
        let caller = owner_writer(&app, &headers).await?;
        let params = query(params, &["check", "ifVersion"])?;
        let refused = |path: &str, reason: &str| {
            ApiError::new(422, "field_invalid").with_detail(json!({"path": path, "reason": reason}))
        };
        let check = match params.get("check").map(String::as_str) {
            None => false,
            Some("1") => true,
            Some(_) => return Err(refused("?check", "expected 1")),
        };
        let if_version = match params.get("ifVersion") {
            None => None,
            Some(v) => Some(
                v.parse::<i64>()
                    .ok()
                    .filter(|n| *n >= 0)
                    .ok_or_else(|| refused("?ifVersion", "expected a version"))?,
            ),
        };
        let raw = body(raw)?;
        let (project, slug) = segments(path, &caller)?;
        let route = Route {
            project: Some(project),
            card: None,
            plan: Some(slug),
            inbox: None,
            reservation: None,
        };
        if check {
            let request = check_request(&caller, route, &method, &uri, &raw)?;
            return Ok(written(apply::check(&app, &request, if_version).await));
        }
        let request = write_request(&caller, route, &method, &uri, &headers, &raw)?;
        Ok::<_, ApiError>(written(apply::apply(&app, &request, if_version).await))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `PATCH /api/v1/plans/{project}/{plan}`: edits the plan's settings (owner).
pub async fn edit<S: Store>(
    State(app): State<Shared<S>>,
    path: Segments<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Result<Query<Vec<(String, String)>>, QueryRejection>,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    let run = async {
        let caller = owner_writer(&app, &headers).await?;
        query(params, &[])?;
        let raw = body(raw)?;
        let (project, slug) = segments(path, &caller)?;
        let route = Route {
            project: Some(project),
            card: None,
            plan: Some(slug),
            inbox: None,
            reservation: None,
        };
        let request = write_request(&caller, route, &method, &uri, &headers, &raw)?;
        Ok::<_, ApiError>(written(plan::edit(&app, &request).await))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `POST /api/v1/plans`: adds a plan to the project the body names (owner).
pub async fn add_plan<S: Store>(
    State(app): State<Shared<S>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Result<Query<Vec<(String, String)>>, QueryRejection>,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    let run = async {
        let caller = owner_writer(&app, &headers).await?;
        query(params, &[])?;
        let raw = body(raw)?;
        let route = Route {
            project: project::plan_route(&raw),
            card: None,
            plan: None,
            inbox: None,
            reservation: None,
        };
        // A body naming no project routes nowhere; the logic still answers in order
        // (scope, then body).
        let request = write_request(&caller, route, &method, &uri, &headers, &raw)?;
        Ok::<_, ApiError>(written(project::add_plan(&app, &request).await))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}
