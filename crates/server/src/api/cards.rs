//! `/api/v1/plans/{project}/{plan}/cards` and `/api/v1/cards/{project}/{code}`.

use super::schemas::REGISTRY;
use super::{
    ApiError, Shared, Store, body, caller, json_response, query, read, write_request, writer,
    written,
};
use crate::app::card::{self, Filters};
use crate::app::{archive as archive_card, create, edit as edit_card};
use crate::store::{Route, StoreError};
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::json;
use std::collections::BTreeSet;

/// The filters of a card listing: `state`, `type`, `readiness` and `f.<path>`, each at
/// most once.
fn filters(raw: Result<Query<Vec<(String, String)>>, QueryRejection>) -> Result<Filters, ApiError> {
    let refused = |path: &str, reason: &str| {
        ApiError::new(422, "field_invalid").with_detail(json!({"path": path, "reason": reason}))
    };
    let Query(pairs) = raw.map_err(|_| refused("?", "the query string does not decode"))?;
    let mut seen = BTreeSet::new();
    let mut out = Filters::default();
    for (key, value) in pairs {
        let path = format!("?{key}");
        let known = matches!(key.as_str(), "state" | "type" | "readiness") || key.starts_with("f.");
        if !known {
            return Err(refused(&path, "unknown parameter"));
        }
        if !seen.insert(key.clone()) {
            return Err(refused(&path, "repeated parameter"));
        }
        match key.as_str() {
            "state" => out.state = Some(value),
            "type" => out.type_name = Some(value),
            "readiness" => out.readiness = Some(value),
            k => {
                let index = k.strip_prefix("f.").unwrap_or(k);
                out.index.push((index.to_owned(), value));
            }
        }
    }
    Ok(out)
}

/// `GET /api/v1/plans/{project}/{plan}/cards`: the plan's cards that pass the filters.
pub async fn list<S: Store>(
    State(app): State<Shared<S>>,
    Path((project, plan)): Path<(String, String)>,
    raw: Result<Query<Vec<(String, String)>>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let run = async {
        let read = read(&app).await?;
        let caller = caller(&read, &headers).await?;
        let filters = filters(raw)?;
        let listed = card::plan_cards(&read, &caller, &project, &plan, &filters)
            .await?
            .map_err(ApiError::from)?;
        Ok::<_, ApiError>(json_response(200, &listed))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `GET /api/v1/cards/{project}/{code}`: one card.
pub async fn one<S: Store>(
    State(app): State<Shared<S>>,
    Path((project, code)): Path<(String, String)>,
    raw: Result<Query<Vec<(String, String)>>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let run = async {
        let read = read(&app).await?;
        let caller = caller(&read, &headers).await?;
        query(raw, &[])?;
        let card = card::card(&read, &caller, &project, &code)
            .await?
            .map_err(ApiError::from)?;
        Ok::<_, ApiError>(json_response(200, &card))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `POST /api/v1/plans/{project}/{plan}/cards`: adds a card to the plan (owner).
pub async fn add<S: Store>(
    State(app): State<Shared<S>>,
    Path((project, plan)): Path<(String, String)>,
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
            plan: Some(plan),
        };
        let request = write_request(&caller, route, &method, &uri, &headers, &raw)?;
        let registry = REGISTRY
            .as_ref()
            .map_err(|e| ApiError::from(StoreError::Internal(e.clone())))?;
        Ok::<_, ApiError>(written(create::create(&app, registry, &request).await))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `PATCH /api/v1/cards/{project}/{code}`: edits the card's content (owner).
pub async fn edit<S: Store>(
    State(app): State<Shared<S>>,
    Path((project, code)): Path<(String, String)>,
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
            card: Some(code),
            plan: None,
        };
        let request = write_request(&caller, route, &method, &uri, &headers, &raw)?;
        let registry = REGISTRY
            .as_ref()
            .map_err(|e| ApiError::from(StoreError::Internal(e.clone())))?;
        Ok::<_, ApiError>(written(edit_card::edit(&app, registry, &request).await))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `POST /api/v1/cards/{project}/{code}/archive`: archives the card (owner).
pub async fn archive<S: Store>(
    State(app): State<Shared<S>>,
    Path((project, code)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Result<Query<Vec<(String, String)>>, QueryRejection>,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    card_op(
        app,
        project,
        code,
        method,
        uri,
        headers,
        params,
        raw,
        CardOp::Archive(true),
    )
    .await
}

/// `POST /api/v1/cards/{project}/{code}/unarchive`: unarchives the card (owner).
pub async fn unarchive<S: Store>(
    State(app): State<Shared<S>>,
    Path((project, code)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Result<Query<Vec<(String, String)>>, QueryRejection>,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    card_op(
        app,
        project,
        code,
        method,
        uri,
        headers,
        params,
        raw,
        CardOp::Archive(false),
    )
    .await
}

/// `POST /api/v1/cards/{project}/{code}/links`: adds a link from the card (owner).
pub async fn add_link<S: Store>(
    State(app): State<Shared<S>>,
    Path((project, code)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Result<Query<Vec<(String, String)>>, QueryRejection>,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    card_op(
        app,
        project,
        code,
        method,
        uri,
        headers,
        params,
        raw,
        CardOp::Link(true),
    )
    .await
}

/// `DELETE /api/v1/cards/{project}/{code}/links`: removes a link from the card (owner).
pub async fn remove_link<S: Store>(
    State(app): State<Shared<S>>,
    Path((project, code)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Result<Query<Vec<(String, String)>>, QueryRejection>,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    card_op(
        app,
        project,
        code,
        method,
        uri,
        headers,
        params,
        raw,
        CardOp::Link(false),
    )
    .await
}

/// A write on one card behind its own route.
#[derive(Debug, Clone, Copy)]
enum CardOp {
    /// Archive (`true`) or unarchive.
    Archive(bool),
    /// Add (`true`) or remove a link.
    Link(bool),
}

#[allow(clippy::too_many_arguments)]
async fn card_op<S: Store>(
    app: Shared<S>,
    project: String,
    code: String,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Result<Query<Vec<(String, String)>>, QueryRejection>,
    raw: Result<Bytes, BytesRejection>,
    op: CardOp,
) -> Response {
    let run = async {
        let caller = writer(&app, &headers).await?;
        query(params, &[])?;
        let raw = body(raw)?;
        let route = Route {
            project: Some(project),
            card: Some(code),
            plan: None,
        };
        let request = write_request(&caller, route, &method, &uri, &headers, &raw)?;
        let registry = REGISTRY
            .as_ref()
            .map_err(|e| ApiError::from(StoreError::Internal(e.clone())))?;
        let outcome = match op {
            CardOp::Archive(archived) => {
                archive_card::archive(&app, registry, &request, archived).await
            }
            CardOp::Link(add) => edit_card::link(&app, registry, &request, add).await,
        };
        Ok::<_, ApiError>(written(outcome))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}
