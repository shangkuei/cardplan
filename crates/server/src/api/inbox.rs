//! `GET /api/v1/inbox` and `POST /api/v1/inbox/{id}/done`.

use super::{
    ApiError, Shared, Store, body, json_response, query, reader, write_request, writer, written,
};
use crate::app::inbox;
use crate::store::{Route, Scope};
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};

/// `GET /api/v1/inbox`: the items not handled yet, newest first.
pub async fn list<S: Store>(
    State(app): State<Shared<S>>,
    raw: Result<Query<Vec<(String, String)>>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let run = async {
        let (read, caller) = reader(&app, &headers).await?;
        query(raw, &[])?;
        let items = inbox::list(&read, &caller).await?;
        Ok::<_, ApiError>(json_response(200, &items))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `POST /api/v1/inbox/{id}/done`: settles the item (owner).
pub async fn done<S: Store>(
    State(app): State<Shared<S>>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Result<Query<Vec<(String, String)>>, QueryRejection>,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    let run = async {
        let caller = writer(&app, &headers).await?;
        // Only owners settle: a session is refused whatever the item, before the query,
        // the body or the id is read (a path that does not decode is refused before this
        // runs).
        if caller.scope == Scope::Session {
            return Err(ApiError::new(403, "out_of_scope"));
        }
        query(params, &[])?;
        let raw = body(raw)?;
        // Only the canonical decimal form, written as is (not percent-encoded), names an
        // item, so one item has one path and one request hash.
        let canonical = !id.starts_with('0')
            && id.bytes().all(|b| b.is_ascii_digit())
            && uri.path() == format!("/api/v1/inbox/{id}/done");
        let Some(id) = id.parse::<i64>().ok().filter(|_| canonical) else {
            return Err(ApiError::new(404, "not_found"));
        };
        let route = Route {
            inbox: Some(id),
            ..Route::default()
        };
        let request = write_request(&caller, route, &method, &uri, &headers, &raw)?;
        Ok::<_, ApiError>(written(inbox::done(&app, &request).await))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}
