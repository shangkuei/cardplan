//! Imports: `POST /api/v1/import/artifact/{project}`.

use super::{ApiError, Shared, Store, body, query, write_request, writer, written};
use crate::app::import;
use crate::store::Route;
use axum::body::Bytes;
use axum::extract::Request;
use axum::extract::rejection::{BytesRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

/// The largest snapshot body: whole plans with their opening texts and every card.
pub const MAX_BODY: usize = 32 * 1024 * 1024;

/// The channel recorded on an import's writes.
pub const VIA: &str = "import";

/// `POST /api/v1/import/artifact/{project}`: imports an artifact plan snapshot into the
/// project (owner), which holds nothing yet. Events and audit name the source, not the
/// caller.
pub async fn artifact<S: Store>(
    State(app): State<Shared<S>>,
    Path(project): Path<String>,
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
        let route = Route {
            project: Some(project),
            card: None,
            plan: None,
            inbox: None,
            reservation: None,
        };
        let mut request = write_request(&caller, route, &method, &uri, &headers, &raw)?;
        request.identity.via = VIA.into();
        request.identity.actor = import::ACTOR.into();
        let registry = app.registry();
        Ok::<_, ApiError>(written(import::artifact(&app, registry, &request).await))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// Refuses a request without a valid token before its body is read: the import route
/// takes bodies far larger than the others.
pub async fn authenticated<S: Store>(
    State(app): State<Shared<S>>,
    request: Request,
    next: Next,
) -> Response {
    match writer(&app, request.headers()).await {
        Ok(_) => next.run(request).await,
        Err(e) => e.into_response(),
    }
}
