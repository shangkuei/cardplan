//! `GET /api/v1/reservations`, `POST /api/v1/reservations` and
//! `POST /api/v1/reservations/{namespace}/{value}/release`.

use super::{
    ApiError, Shared, Store, body, json_response, query, reader, write_request, writer, written,
};
use crate::app::reservation;
use crate::store::{NumberKey, Rejection, Route, Scope};
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use cardplan_core::reservation::normalize_key;

/// `GET /api/v1/reservations`: the numbers on the cards of plans the caller reads;
/// `?namespace=` and `?card=PROJECT/CODE` narrow the list.
pub async fn list<S: Store>(
    State(app): State<Shared<S>>,
    raw: Result<Query<Vec<(String, String)>>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let run = async {
        let (read, caller) = reader(&app, &headers).await?;
        let params = query(raw, &["namespace", "card"])?;
        let items = reservation::list(
            &read,
            &caller,
            params.get("namespace").map(String::as_str),
            params.get("card").map(String::as_str),
        )
        .await?
        .map_err(|r| ApiError::from(Rejection::Logic(r)))?;
        Ok::<_, ApiError>(json_response(200, &items))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `POST /api/v1/reservations`: reserves a number for a card (owner).
pub async fn reserve<S: Store>(
    State(app): State<Shared<S>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Result<Query<Vec<(String, String)>>, QueryRejection>,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    let run = async {
        let caller = writer(&app, &headers).await?;
        // Only owners reserve: a session is refused whatever the card, before the card
        // is looked up, as for releases and inbox items.
        if caller.scope == Scope::Session {
            return Err(ApiError::new(403, "out_of_scope"));
        }
        query(params, &[])?;
        let raw = body(raw)?;
        // A body naming no card routes nowhere; the logic still answers in order (scope,
        // then body).
        let (project, card) = reservation::card_route(&raw).unzip();
        let route = Route {
            project,
            card,
            ..Route::default()
        };
        let request = write_request(&caller, route, &method, &uri, &headers, &raw)?;
        Ok::<_, ApiError>(written(reservation::reserve(&app, &request).await))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `POST /api/v1/reservations/{namespace}/{value}/release`: releases a number (owner).
/// Any spelling of the number with the same key names it.
pub async fn release<S: Store>(
    State(app): State<Shared<S>>,
    Path((namespace, value)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Result<Query<Vec<(String, String)>>, QueryRejection>,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    let run = async {
        let caller = writer(&app, &headers).await?;
        // Only owners release: a session is refused before the query, the body or the
        // number is read (a path that does not decode is refused before this runs).
        if caller.scope == Scope::Session {
            return Err(ApiError::new(403, "out_of_scope"));
        }
        query(params, &[])?;
        let raw = body(raw)?;
        // An empty key names no number.
        let Some(key) = normalize_key(&value) else {
            return Err(ApiError::new(404, "not_found"));
        };
        let route = Route {
            reservation: Some(NumberKey { namespace, key }),
            ..Route::default()
        };
        let request = write_request(&caller, route, &method, &uri, &headers, &raw)?;
        Ok::<_, ApiError>(written(reservation::release(&app, &request).await))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}
