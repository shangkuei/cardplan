//! `/api/v1/workflows/{project}` and the workflows under it.

use super::{
    ApiError, Segments, Shared, Store, body, json_response, owner_writer, query, reader, segments,
    write_request, written,
};
use crate::app::workflow;
use crate::store::Route;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, QueryRejection};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};

type Params = Result<Query<Vec<(String, String)>>, QueryRejection>;

/// `GET /api/v1/workflows/{project}`: the built-in workflows and the project's own.
pub async fn list<S: Store>(
    State(app): State<Shared<S>>,
    path: Segments<String>,
    params: Params,
    headers: HeaderMap,
) -> Response {
    let run = async {
        let (read, caller) = reader(&app, &headers).await?;
        query(params, &[])?;
        let project = segments(path, &caller)?;
        let listed = workflow::list(&read, &caller, &project)
            .await?
            .map_err(ApiError::from)?;
        Ok::<_, ApiError>(json_response(200, &listed))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `POST /api/v1/workflows/{project}`: adds a workflow to the project (owner).
pub async fn add<S: Store>(
    State(app): State<Shared<S>>,
    path: Segments<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Params,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    let run = async {
        let caller = owner_writer(&app, &headers).await?;
        query(params, &[])?;
        let raw = body(raw)?;
        let project = segments(path, &caller)?;
        let route = Route {
            project: Some(project),
            ..Route::default()
        };
        let request = write_request(&caller, route, &method, &uri, &headers, &raw)?;
        let registry = app.registry();
        Ok::<_, ApiError>(written(workflow::add(&app, registry, &request).await))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `PATCH /api/v1/workflows/{project}/{name}`: changes a workflow of the project (owner).
pub async fn edit<S: Store>(
    State(app): State<Shared<S>>,
    path: Segments<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Params,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    let run = async {
        let caller = owner_writer(&app, &headers).await?;
        query(params, &[])?;
        let raw = body(raw)?;
        let (project, name) = segments(path, &caller)?;
        let route = Route {
            project: Some(project),
            ..Route::default()
        };
        let request = write_request(&caller, route, &method, &uri, &headers, &raw)?;
        let registry = app.registry();
        Ok::<_, ApiError>(written(
            workflow::edit(&app, registry, &request, &name).await,
        ))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}
