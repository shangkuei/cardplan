//! `/api/v1/plans/{project}/{plan}/decisions`.

use super::{
    ApiError, Shared, Store, body, json_response, query, reader, write_request, writer, written,
};
use crate::app::decision;
use crate::store::Route;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};

/// `GET /api/v1/plans/{project}/{plan}/decisions`: every decision of the plan,
/// superseded ones included.
pub async fn list<S: Store>(
    State(app): State<Shared<S>>,
    Path((project, slug)): Path<(String, String)>,
    raw: Result<Query<Vec<(String, String)>>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let run = async {
        let (read, caller) = reader(&app, &headers).await?;
        query(raw, &[])?;
        let found = decision::list(&read, &caller, &project, &slug)
            .await?
            .map_err(ApiError::from)?;
        Ok::<_, ApiError>(json_response(200, &found))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

fn plan_route(project: String, plan: String) -> Route {
    Route {
        project: Some(project),
        plan: Some(plan),
        ..Route::default()
    }
}

/// `POST /api/v1/plans/{project}/{plan}/decisions`: adds a decision (owner).
pub async fn add<S: Store>(
    State(app): State<Shared<S>>,
    Path((project, slug)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Result<Query<Vec<(String, String)>>, QueryRejection>,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    let run = async {
        let caller = writer(&app, &headers).await?;
        query(params, &[])?;
        let raw = body(raw)?;
        let route = plan_route(project, slug);
        let request = write_request(&caller, route, &method, &uri, &headers, &raw)?;
        Ok::<_, ApiError>(written(decision::add(&app, &request).await))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// A decision id as the path writes it: a positive number without leading zeros.
fn id_of(segment: &str) -> Option<i64> {
    let digits = segment.bytes().all(|b| b.is_ascii_digit());
    match segment.parse::<i64>() {
        Ok(id) if digits && id > 0 && !segment.starts_with('0') => Some(id),
        _ => None,
    }
}

/// `PATCH /api/v1/plans/{project}/{plan}/decisions/{id}`: supersedes a decision with an
/// edited copy (owner).
pub async fn supersede<S: Store>(
    State(app): State<Shared<S>>,
    Path((project, slug, id)): Path<(String, String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Result<Query<Vec<(String, String)>>, QueryRejection>,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    let run = async {
        let caller = writer(&app, &headers).await?;
        query(params, &[])?;
        let raw = body(raw)?;
        let route = plan_route(project, slug);
        let request = write_request(&caller, route, &method, &uri, &headers, &raw)?;
        Ok::<_, ApiError>(written(
            decision::supersede(&app, &request, id_of(&id)).await,
        ))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}
