//! `GET /api/v1/groups`, `POST /api/v1/groups` and `PATCH /api/v1/groups/{id}`.

use super::plan_rows::id_of;
use super::{
    ApiError, Segments, Shared, Store, body, json_response, owner_writer, query, reader, segments,
    write_request, written,
};
use crate::app::group;
use crate::store::Route;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, QueryRejection};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};

/// `GET /api/v1/groups`: the groups the caller may read; `?dimension=` and `?project=`
/// narrow the list.
pub async fn list<S: Store>(
    State(app): State<Shared<S>>,
    raw: Result<Query<Vec<(String, String)>>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let run = async {
        let (read, caller) = reader(&app, &headers).await?;
        let params = query(raw, &["dimension", "project"])?;
        let param = |name: &str| params.get(name).map(String::as_str);
        let found = group::list(&read, &caller, param("dimension"), param("project"))
            .await?
            .map_err(ApiError::from)?;
        Ok::<_, ApiError>(json_response(200, &found))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `POST /api/v1/groups`: adds a group (owner).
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
        Ok::<_, ApiError>(written(group::add(&app, &request).await))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `PATCH /api/v1/groups/{id}`: edits a group (owner).
pub async fn edit<S: Store>(
    State(app): State<Shared<S>>,
    path: Segments<String>,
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
        let id = segments(path, &caller)?;
        let request = write_request(&caller, Route::default(), &method, &uri, &headers, &raw)?;
        Ok::<_, ApiError>(written(group::edit(&app, &request, id_of(&id)).await))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}
