//! Imports: `POST /api/v1/import/artifact/{project}`.

use super::{ApiError, Shared, Store, body, query, write_request, writer, written};
use crate::app::import;
use crate::app::token::Caller;
use crate::store::{IMPORT_VIA, Route, Scope};
use axum::body::Bytes;
use axum::extract::Request;
use axum::extract::rejection::{BytesRejection, QueryRejection};
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;
use std::collections::BTreeMap;

/// The largest snapshot body: whole plans with their opening texts and every card.
pub const MAX_BODY: usize = 32 * 1024 * 1024;

/// `POST /api/v1/import/artifact/{project}`: imports an artifact plan snapshot into the
/// project (owner), which holds nothing yet. With `?statusOnly=1&plan=PLAN` it writes
/// only the states and notes of that plan's cards, which must all be untouched. Events
/// and audit name the source, not the caller.
pub async fn artifact<S: Store>(
    State(app): State<Shared<S>>,
    Extension(caller): Extension<Caller>,
    Path(project): Path<String>,
    (method, uri): (Method, Uri),
    headers: HeaderMap,
    params: Result<Query<Vec<(String, String)>>, QueryRejection>,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    let run = async {
        let params = query(params, &["statusOnly", "plan"])?;
        let plan = status_only(&params)?;
        let raw = body(raw)?;
        let route = Route {
            project: Some(project),
            card: None,
            plan: plan.clone(),
            inbox: None,
            reservation: None,
        };
        let mut request = write_request(&caller, route, &method, &uri, &headers, &raw)?;
        request.identity.via = IMPORT_VIA.into();
        request.identity.actor = import::ACTOR.into();
        let registry = app.registry();
        let outcome = match plan {
            None => import::artifact(&app, registry, &request).await,
            Some(_) => import::status_only(&app, registry, &request).await,
        };
        Ok::<_, ApiError>(written(outcome))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// The plan of a status-only import: `?statusOnly=1` needs `?plan`, and `?plan` goes
/// only with it.
fn status_only(params: &BTreeMap<String, String>) -> Result<Option<String>, ApiError> {
    let refused = |path: &str, reason: &str| {
        ApiError::new(422, "field_invalid").with_detail(json!({"path": path, "reason": reason}))
    };
    let on = match params.get("statusOnly").map(String::as_str) {
        None | Some("0") => false,
        Some("1") => true,
        Some(_) => return Err(refused("?statusOnly", "expected 0 or 1")),
    };
    match (on, params.get("plan")) {
        (true, Some(plan)) if !plan.is_empty() => Ok(Some(plan.clone())),
        (true, _) => Err(refused("?plan", "required with statusOnly")),
        (false, Some(_)) => Err(refused("?plan", "only with statusOnly=1")),
        (false, None) => Ok(None),
    }
}

/// Refuses a request without a valid owner token before its body is read, since the
/// import route takes bodies far larger than the others, and hands the caller on.
pub async fn authenticated<S: Store>(
    State(app): State<Shared<S>>,
    mut request: Request,
    next: Next,
) -> Response {
    match writer(&app, request.headers()).await {
        Ok(caller) if caller.scope == Scope::Owner => {
            request.extensions_mut().insert(caller);
            next.run(request).await
        }
        Ok(_) => ApiError::new(403, "out_of_scope").into_response(),
        Err(e) => e.into_response(),
    }
}
