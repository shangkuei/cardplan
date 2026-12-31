//! The REST API: routes, bearer token authentication, write ids and the error shape.

mod board;
mod cards;
mod error;
mod groups;
mod imports;
mod inbox;
mod plan_rows;
mod projects;
mod reservations;
mod schemas;
mod workflows;

pub use error::{ApiError, message};

use crate::app::token::{self, Caller};
use crate::app::write::{App, Incoming, prepare};
use crate::store::{Outcome, ReadStore, Reads, Route, Scope, StoreError, WriteRequest, WriteStore};
use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path, Query};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post, put};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;

/// The channel recorded on writes sent with a bearer token.
pub const VIA: &str = "api";

/// The header that carries a write's id.
pub const IDEMPOTENCY_KEY: &str = "idempotency-key";

/// A store the API can serve from.
pub trait Store: Reads + WriteStore + 'static {}

impl<S: Reads + WriteStore + 'static> Store for S {}

/// Shared state of the handlers.
pub type Shared<S> = Arc<App<S>>;

/// The API routes over `app`, answering unknown paths and methods with the API's error
/// shape.
pub fn router<S: Store>(app: Shared<S>) -> Router {
    routes(app).fallback(not_found)
}

/// The answer to a path no route serves.
pub async fn not_found() -> ApiError {
    ApiError::new(404, "not_found")
}

/// The API routes over `app`, answering a method a route does not serve with the API's
/// 405, and without a fallback for unknown paths: the server's router adds its own.
pub fn routes<S: Store>(app: Shared<S>) -> Router {
    Router::new()
        .route(
            "/api/v1/projects",
            get(projects::list::<S>).post(projects::add::<S>),
        )
        .route(
            "/api/v1/plans",
            get(projects::plans::<S>).post(projects::add_plan::<S>),
        )
        .route(
            "/api/v1/import/artifact/{project}",
            post(imports::artifact::<S>)
                .layer(DefaultBodyLimit::max(imports::MAX_BODY))
                .route_layer(axum::middleware::from_fn_with_state(
                    app.clone(),
                    imports::authenticated::<S>,
                )),
        )
        .route("/api/v1/next", get(board::next::<S>))
        .route("/api/v1/blocked", get(board::blocked::<S>))
        .route("/api/v1/inbox", get(inbox::list::<S>))
        .route("/api/v1/inbox/{id}/done", post(inbox::done::<S>))
        .route(
            "/api/v1/reservations",
            get(reservations::list::<S>).post(reservations::reserve::<S>),
        )
        .route(
            "/api/v1/reservations/{namespace}/{value}/release",
            post(reservations::release::<S>),
        )
        .route(
            "/api/v1/groups",
            get(groups::list::<S>).post(groups::add::<S>),
        )
        .route("/api/v1/groups/{id}", patch(groups::edit::<S>))
        .route(
            "/api/v1/workflows/{project}",
            get(workflows::list::<S>).post(workflows::add::<S>),
        )
        .route(
            "/api/v1/workflows/{project}/{name}",
            patch(workflows::edit::<S>),
        )
        .route("/api/v1/schemas/{project}", get(schemas::of_project::<S>))
        // The static `plans` segment wins over `{name}` only when more segments follow,
        // so a project schema may still be named `plans`; a `/{project}/plans` route of
        // its own would take that name away.
        .route(
            "/api/v1/schemas/{project}/{name}",
            put(schemas::put_project::<S>),
        )
        .route(
            "/api/v1/schemas/{project}/plans/{plan}",
            get(schemas::of_plan::<S>),
        )
        .route(
            "/api/v1/schemas/{project}/plans/{plan}/{name}",
            put(schemas::put_plan::<S>),
        )
        .route(
            "/api/v1/plans/{project}/{plan}",
            get(projects::one::<S>).patch(projects::edit::<S>),
        )
        .route(
            "/api/v1/plans/{project}/{plan}/export",
            get(projects::export::<S>),
        )
        .route(
            "/api/v1/plans/{project}/{plan}/apply",
            post(projects::apply::<S>),
        )
        .route(
            "/api/v1/plans/{project}/{plan}/decisions",
            get(plan_rows::list::<S, { plan_rows::DECISIONS }>)
                .post(plan_rows::add::<S, { plan_rows::DECISIONS }>),
        )
        .route(
            "/api/v1/plans/{project}/{plan}/decisions/{id}",
            patch(plan_rows::edit::<S, { plan_rows::DECISIONS }>),
        )
        .route(
            "/api/v1/plans/{project}/{plan}/milestones",
            get(plan_rows::list::<S, { plan_rows::MILESTONES }>)
                .post(plan_rows::add::<S, { plan_rows::MILESTONES }>),
        )
        .route(
            "/api/v1/plans/{project}/{plan}/milestones/{id}",
            patch(plan_rows::edit::<S, { plan_rows::MILESTONES }>),
        )
        .route(
            "/api/v1/plans/{project}/{plan}/findings",
            get(plan_rows::list::<S, { plan_rows::FINDINGS }>)
                .post(plan_rows::add::<S, { plan_rows::FINDINGS }>),
        )
        .route(
            "/api/v1/plans/{project}/{plan}/findings/{id}",
            patch(plan_rows::edit::<S, { plan_rows::FINDINGS }>),
        )
        .route(
            "/api/v1/plans/{project}/{plan}/cards",
            get(cards::list::<S>).post(cards::add::<S>),
        )
        .route(
            "/api/v1/cards/{project}/{code}",
            get(cards::one::<S>).patch(cards::edit::<S>),
        )
        .route(
            "/api/v1/cards/{project}/{code}/archive",
            post(cards::archive::<S>),
        )
        .route(
            "/api/v1/cards/{project}/{code}/unarchive",
            post(cards::unarchive::<S>),
        )
        .route(
            "/api/v1/cards/{project}/{code}/status",
            post(cards::status::<S>),
        )
        .route(
            "/api/v1/cards/{project}/{code}/prime",
            get(cards::prime::<S>),
        )
        .route(
            "/api/v1/cards/{project}/{code}/prompt",
            get(cards::prompt::<S>),
        )
        .route(
            "/api/v1/cards/{project}/{code}/links",
            post(cards::add_link::<S>).delete(cards::remove_link::<S>),
        )
        .method_not_allowed_fallback(|| async { ApiError::new(405, "method_not_allowed") })
        .with_state(app)
}

/// The read transaction of a read request and its caller. The bearer token is checked
/// first: a request without a bearer header is refused before it takes a connection. The
/// token lookup and every later query of the request run on the returned read, so its
/// answer is one state of the store.
pub async fn reader<S: Store>(
    app: &Shared<S>,
    headers: &HeaderMap,
) -> Result<(S::Read, Caller), ApiError> {
    let secret = bearer(headers)?;
    let read = app.store().read().await?;
    let caller = authenticate(&read, secret).await?;
    Ok((read, caller))
}

/// The caller of a write, from a read of its own that ends before the write starts.
pub async fn writer<S: Store>(app: &Shared<S>, headers: &HeaderMap) -> Result<Caller, ApiError> {
    let secret = bearer(headers)?;
    authenticate(&app.store().read().await?, secret).await
}

/// The caller of a write only the owner makes. A session is refused right after its token
/// is checked, whatever the target, so a handler that calls this first tells it nothing
/// about the path, the query, the body or the write id.
pub async fn owner_writer<S: Store>(
    app: &Shared<S>,
    headers: &HeaderMap,
) -> Result<Caller, ApiError> {
    let caller = writer(app, headers).await?;
    match caller.scope {
        Scope::Owner => Ok(caller),
        _ => Err(ApiError::new(403, "out_of_scope")),
    }
}

/// The secret of the one bearer token the request carries.
fn bearer(headers: &HeaderMap) -> Result<&str, ApiError> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    values
        .next()
        .filter(|_| values.next().is_none())
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, secret)| secret.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::new(401, "token_invalid"))
}

/// The holder of the token whose secret is `secret`.
async fn authenticate<R: ReadStore>(read: &R, secret: &str) -> Result<Caller, ApiError> {
    token::authenticate(read, secret)
        .await?
        .ok_or_else(|| ApiError::new(401, "token_invalid"))
}

/// The request body, or the error shape when it could not be read (too large, or cut
/// off).
pub fn body(body: Result<Bytes, BytesRejection>) -> Result<Bytes, ApiError> {
    body.map_err(|rejection| match rejection.status().as_u16() {
        413 => ApiError::new(413, "body_too_large"),
        status => ApiError::new(status, "body_invalid"),
    })
}

/// The segments of a request's path, or why they could not be read.
pub type Segments<T> = Result<Path<T>, PathRejection>;

/// The path's segments. One that does not decode to UTF-8 names nothing: the owner gets
/// `not_found`, and a session, whatever its scope, `out_of_scope`, as reads answer a
/// target that does not exist.
pub fn segments<T>(path: Segments<T>, caller: &Caller) -> Result<T, ApiError> {
    match path {
        Ok(Path(segments)) => Ok(segments),
        // The route and its handler disagree about the segments: not the client's fault.
        Err(e) if e.status().is_server_error() => Err(StoreError::Internal(e.body_text()).into()),
        Err(_) => Err(match caller.scope {
            Scope::Owner => ApiError::new(404, "not_found"),
            _ => ApiError::new(403, "out_of_scope"),
        }),
    }
}

/// The query parameters, refusing any not in `allowed`, any given twice and any that do
/// not decode.
pub fn query(
    query: Result<Query<Vec<(String, String)>>, QueryRejection>,
    allowed: &[&str],
) -> Result<BTreeMap<String, String>, ApiError> {
    let refused = |path: &str, reason: &str| {
        ApiError::new(422, "field_invalid").with_detail(json!({"path": path, "reason": reason}))
    };
    let Query(pairs) = query.map_err(|_| refused("?", "the query string does not decode"))?;
    let mut out = BTreeMap::new();
    for (key, value) in pairs {
        let path = format!("?{key}");
        if !allowed.contains(&key.as_str()) {
            return Err(refused(&path, "unknown parameter"));
        }
        if out.insert(key, value).is_some() {
            return Err(refused(&path, "repeated parameter"));
        }
    }
    Ok(out)
}

/// A write as the store receives it, from the request parts. A missing or malformed
/// Idempotency-Key is `write_id_missing`.
pub fn write_request(
    caller: &Caller,
    route: Route,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<WriteRequest, ApiError> {
    let mut keys = headers.get_all(IDEMPOTENCY_KEY).iter();
    let write_id = match (keys.next(), keys.next()) {
        (None, _) => None,
        (Some(_), Some(_)) => return Err(ApiError::new(400, "write_id_missing")),
        (Some(v), None) => Some(
            v.to_str()
                .ok()
                .filter(|id| valid_write_id(id))
                .ok_or_else(|| ApiError::new(400, "write_id_missing"))?,
        ),
    };
    let path_and_query = uri.path_and_query().map_or(uri.path(), |p| p.as_str());
    prepare(Incoming {
        write_id,
        identity: caller.identity(VIA),
        route,
        method: method.as_str(),
        path_and_query,
        body: body.to_vec(),
    })
    .map_err(|_| ApiError::new(400, "write_id_missing"))
}

/// The most characters a write id may hold.
pub const MAX_WRITE_ID_CHARS: usize = 128;

/// 1 to [`MAX_WRITE_ID_CHARS`] ASCII letters, digits, `-`, `_`, `.` or `:`.
pub fn valid_write_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_WRITE_ID_CHARS
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

/// The HTTP answer to a write.
pub fn written(outcome: Result<Outcome, StoreError>) -> Response {
    match outcome {
        Ok(Outcome::Applied {
            status, response, ..
        }) => json_response(status, &response),
        Ok(Outcome::Replayed(receipt)) => json_response(receipt.status, &receipt.response),
        Ok(Outcome::Rejected(rejection)) => ApiError::from(rejection).into_response(),
        // The store retries; a write still asking to is busy.
        Ok(Outcome::Retry) => ApiError::from(StoreError::Busy).into_response(),
        Err(e) => ApiError::from(e).into_response(),
    }
}

/// The write id of a check, which neither reads nor keeps a receipt. No client write
/// carries it: [`write_request`] takes only ids without spaces.
const CHECK_ID: &str = "check only";

/// A write to run as a check (see `App::check`) from the request parts: it needs no
/// Idempotency-Key, and one that is sent is not used.
pub fn check_request(
    caller: &Caller,
    route: Route,
    method: &Method,
    uri: &Uri,
    body: &Bytes,
) -> Result<WriteRequest, ApiError> {
    let path_and_query = uri.path_and_query().map_or(uri.path(), |p| p.as_str());
    prepare(Incoming {
        write_id: Some(CHECK_ID),
        identity: caller.identity(VIA),
        route,
        method: method.as_str(),
        path_and_query,
        body: body.to_vec(),
    })
    .map_err(|_| ApiError::from(StoreError::Internal("a check without its write id".into())))
}

/// `value` as a JSON response with `status`.
pub fn json_response(status: u16, value: &serde_json::Value) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, axum::Json(value)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_ids_are_short_ascii_tokens() {
        for good in ["0190b6d8-8c3e-7cc2-9a3e-1b2c3d4e5f60", "a", "x_1.2:3"] {
            assert!(valid_write_id(good), "{good}");
        }
        let long = "a".repeat(MAX_WRITE_ID_CHARS + 1);
        for bad in ["", " ", "a b", "é", "a/b", long.as_str()] {
            assert!(!valid_write_id(bad), "{bad:?}");
        }
    }
}
