//! `/api/v1/plans/{project}/{plan}/cards` and `/api/v1/cards/{project}/{code}`.

use super::{
    ApiError, Segments, Shared, Store, body, json_response, owner_writer, query, reader, segments,
    write_request, writer, written,
};
use crate::app::card::{self, Filters};
use crate::app::{
    archive as archive_card, create, edit as edit_card, prime as session_read,
    status as status_write,
};
use crate::store::Route;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, QueryRejection};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, Method, Uri, header};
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
    path: Segments<(String, String)>,
    raw: Result<Query<Vec<(String, String)>>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let run = async {
        let (read, caller) = reader(&app, &headers).await?;
        let filters = filters(raw)?;
        let (project, plan) = segments(path, &caller)?;
        let listed = card::plan_cards(&read, app.registry(), &caller, &project, &plan, &filters)
            .await?
            .map_err(ApiError::from)?;
        Ok::<_, ApiError>(json_response(200, &listed))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `GET /api/v1/cards/{project}/{code}`: one card.
pub async fn one<S: Store>(
    State(app): State<Shared<S>>,
    path: Segments<(String, String)>,
    raw: Result<Query<Vec<(String, String)>>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let run = async {
        let (read, caller) = reader(&app, &headers).await?;
        query(raw, &[])?;
        let (project, code) = segments(path, &caller)?;
        let card = card::card(&read, app.registry(), &caller, &project, &code)
            .await?
            .map_err(ApiError::from)?;
        Ok::<_, ApiError>(json_response(200, &card))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `POST /api/v1/plans/{project}/{plan}/cards`: adds a card to the plan (owner).
pub async fn add<S: Store>(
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
        let (project, plan) = segments(path, &caller)?;
        let route = Route {
            project: Some(project),
            card: None,
            plan: Some(plan),
            inbox: None,
            reservation: None,
        };
        let request = write_request(&caller, route, &method, &uri, &headers, &raw)?;
        let registry = app.registry();
        Ok::<_, ApiError>(written(create::create(&app, registry, &request).await))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `PATCH /api/v1/cards/{project}/{code}`: edits the card's content (owner).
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
        let (project, code) = segments(path, &caller)?;
        let route = Route {
            project: Some(project),
            card: Some(code),
            plan: None,
            inbox: None,
            reservation: None,
        };
        let request = write_request(&caller, route, &method, &uri, &headers, &raw)?;
        let registry = app.registry();
        Ok::<_, ApiError>(written(edit_card::edit(&app, registry, &request).await))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `POST /api/v1/cards/{project}/{code}/archive`: archives the card (owner).
pub async fn archive<S: Store>(
    State(app): State<Shared<S>>,
    path: Segments<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Result<Query<Vec<(String, String)>>, QueryRejection>,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    card_op(
        app,
        path,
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
    path: Segments<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Result<Query<Vec<(String, String)>>, QueryRejection>,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    card_op(
        app,
        path,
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
    path: Segments<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Result<Query<Vec<(String, String)>>, QueryRejection>,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    card_op(
        app,
        path,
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
    path: Segments<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Result<Query<Vec<(String, String)>>, QueryRejection>,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    card_op(
        app,
        path,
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
    /// A status or note write.
    Status,
}

#[allow(clippy::too_many_arguments)]
async fn card_op<S: Store>(
    app: Shared<S>,
    path: Segments<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Result<Query<Vec<(String, String)>>, QueryRejection>,
    raw: Result<Bytes, BytesRejection>,
    op: CardOp,
) -> Response {
    let run = async {
        let caller = match op {
            CardOp::Archive(_) | CardOp::Link(_) => owner_writer(&app, &headers).await?,
            CardOp::Status => writer(&app, &headers).await?,
        };
        query(params, &[])?;
        let raw = body(raw)?;
        let (project, code) = segments(path, &caller)?;
        let route = Route {
            project: Some(project),
            card: Some(code),
            plan: None,
            inbox: None,
            reservation: None,
        };
        let request = write_request(&caller, route, &method, &uri, &headers, &raw)?;
        let registry = app.registry();
        let outcome = match op {
            CardOp::Archive(archived) => {
                archive_card::archive(&app, registry, &request, archived).await
            }
            CardOp::Link(add) => edit_card::link(&app, registry, &request, add).await,
            CardOp::Status => status_write::write(&app, registry, &request).await,
        };
        Ok::<_, ApiError>(written(outcome))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `POST /api/v1/cards/{project}/{code}/status`: moves the card or changes its note or
/// PR (`to` omitted), through the status write.
pub async fn status<S: Store>(
    State(app): State<Shared<S>>,
    path: Segments<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Result<Query<Vec<(String, String)>>, QueryRejection>,
    raw: Result<Bytes, BytesRejection>,
) -> Response {
    let op = CardOp::Status;
    card_op(app, path, method, uri, headers, params, raw, op).await
}

/// The header a session sends its claim id in, so that prime can tell whether it holds
/// an active card.
pub const CLAIM_ID: &str = "claim-id";

/// The `claim-id` header, if sent once as visible ASCII.
fn claim_id(headers: &HeaderMap) -> Result<Option<&str>, ApiError> {
    let mut values = headers.get_all(CLAIM_ID).iter();
    let refused = |reason: &str| {
        ApiError::new(422, "field_invalid")
            .with_detail(json!({"path": "header claim-id", "reason": reason}))
    };
    match (values.next(), values.next()) {
        (None, _) => Ok(None),
        (Some(_), Some(_)) => Err(refused("repeated header")),
        (Some(v), None) => v
            .to_str()
            .map(Some)
            .map_err(|_| refused("not visible ASCII")),
    }
}

/// `GET /api/v1/cards/{project}/{code}/prime`: what a session needs to start on the card;
/// a session that holds an active card sends its claim id in the `claim-id` header.
pub async fn prime<S: Store>(
    State(app): State<Shared<S>>,
    path: Segments<(String, String)>,
    raw: Result<Query<Vec<(String, String)>>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let run = async {
        let (read, caller) = reader(&app, &headers).await?;
        query(raw, &[])?;
        let claim = claim_id(&headers)?;
        let (project, code) = segments(path, &caller)?;
        let prime = session_read::prime(&read, app.registry(), &caller, &project, &code, claim)
            .await?
            .map_err(ApiError::from)?;
        Ok::<_, ApiError>(json_response(200, &prime))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `GET /api/v1/cards/{project}/{code}/prompt`: the card's opening prompt as plain text.
pub async fn prompt<S: Store>(
    State(app): State<Shared<S>>,
    path: Segments<(String, String)>,
    raw: Result<Query<Vec<(String, String)>>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let run = async {
        let (read, caller) = reader(&app, &headers).await?;
        query(raw, &[])?;
        let (project, code) = segments(path, &caller)?;
        let text = session_read::prompt(
            &read,
            app.registry(),
            &caller,
            &project,
            &code,
            app.public_url(),
        )
        .await?
        .map_err(ApiError::from)?;
        let kind = [(header::CONTENT_TYPE, "text/plain; charset=utf-8")];
        Ok::<_, ApiError>((kind, text).into_response())
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}
