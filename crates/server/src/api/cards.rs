//! `/api/v1/plans/{project}/{plan}/cards` and `/api/v1/cards/{project}/{code}`.

use super::{ApiError, Shared, Store, caller, json_response, query};
use crate::app::card::{self, Filters};
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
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
        let caller = caller(app.store(), &headers).await?;
        let filters = filters(raw)?;
        let listed = card::plan_cards(app.store(), &caller, &project, &plan, &filters)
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
        let caller = caller(app.store(), &headers).await?;
        query(raw, &[])?;
        let card = card::card(app.store(), &caller, &project, &code)
            .await?
            .map_err(ApiError::from)?;
        Ok::<_, ApiError>(json_response(200, &card))
    };
    run.await.unwrap_or_else(IntoResponse::into_response)
}
