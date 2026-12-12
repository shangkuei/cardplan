//! `GET /api/v1/next` and `GET /api/v1/blocked`.

use super::{ApiError, Shared, Store, json_response, query, reader};
use crate::app::board::{self, Who};
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use serde_json::json;

/// `GET /api/v1/next[?who=you|agent][&phase=KEY]`: the cards that can start.
pub async fn next<S: Store>(
    State(app): State<Shared<S>>,
    raw: Result<Query<Vec<(String, String)>>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let run = async {
        let (read, caller) = reader(&app, &headers).await?;
        let query = query(raw, &["who", "phase"])?;
        let who = query
            .get("who")
            .map(|w| {
                Who::parse(w).ok_or_else(|| {
                    ApiError::new(422, "field_invalid")
                        .with_detail(json!({"path": "?who", "reason": "expected you or agent"}))
                })
            })
            .transpose()?;
        let phase = query.get("phase").map(String::as_str);
        let next = board::next(&read, &caller, who, phase).await?;
        Ok::<_, ApiError>(json_response(200, &next))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}

/// `GET /api/v1/blocked`: the cards that wait and the cards in progress.
pub async fn blocked<S: Store>(
    State(app): State<Shared<S>>,
    raw: Result<Query<Vec<(String, String)>>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let run = async {
        let (read, caller) = reader(&app, &headers).await?;
        query(raw, &[])?;
        let blocked = board::blocked(&read, &caller).await?;
        Ok::<_, ApiError>(json_response(200, &blocked))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}
