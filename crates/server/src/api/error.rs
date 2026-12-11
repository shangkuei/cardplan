//! The error shape every endpoint answers with: `{code, message, detail?, current?}`.

use crate::store::{Rejection, StoreError};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value};

/// An error answer.
#[derive(Clone, Debug, PartialEq)]
pub struct ApiError {
    /// HTTP status.
    pub status: u16,
    /// Stable error code.
    pub code: String,
    /// Machine-readable detail; left out when null.
    pub detail: Value,
    /// The card's current summary, for card writes; left out when null.
    pub current: Value,
}

impl ApiError {
    /// An error without detail.
    pub fn new(status: u16, code: &str) -> Self {
        Self {
            status,
            code: code.to_owned(),
            detail: Value::Null,
            current: Value::Null,
        }
    }

    /// The error with `detail`.
    pub fn with_detail(mut self, detail: Value) -> Self {
        self.detail = detail;
        self
    }

    /// The body sent to clients.
    pub fn body(&self) -> Value {
        let mut body = Map::new();
        body.insert("code".into(), Value::from(self.code.as_str()));
        body.insert("message".into(), Value::from(message(&self.code)));
        for (key, value) in [("detail", &self.detail), ("current", &self.current)] {
            if !value.is_null() {
                body.insert(key.into(), value.clone());
            }
        }
        Value::Object(body)
    }
}

impl From<Rejection> for ApiError {
    fn from(rejection: Rejection) -> Self {
        let mut detail = rejection.detail();
        // An empty detail object says nothing.
        if detail.as_object().is_some_and(Map::is_empty) {
            detail = Value::Null;
        }
        Self {
            status: rejection.status(),
            code: rejection.code().to_owned(),
            detail,
            current: Value::Null,
        }
    }
}

impl From<StoreError> for ApiError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::Busy => Self::new(503, "busy"),
            StoreError::Internal(m) => {
                // The cause stays in the server log; clients learn only that it failed.
                eprintln!("cardplan-server: internal error: {m}");
                Self::new(500, "internal")
            }
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (status, axum::Json(self.body())).into_response()
    }
}

/// A short English description of an error code, for people reading the answer.
pub fn message(code: &str) -> &'static str {
    match code {
        "token_invalid" => "the token is missing, unknown, revoked or expired",
        "out_of_scope" => "the token does not reach this target",
        "not_found" => "no such resource",
        "method_not_allowed" => "this path does not take this method",
        "body_too_large" => "the request body is too large",
        "body_invalid" => "the request body could not be read",
        "write_id_missing" => "the Idempotency-Key header is missing or malformed",
        "write_id_reused" => "this write id was used for another request",
        "claim_lost" => "the write was committed but its claim id cannot be rebuilt",
        "conflict" => "a unique key is already taken",
        "field_invalid" => "a field value is not valid",
        "schema_incompatible" => "the schema change is not compatible",
        "if_version_missing" => "ifVersion lacks a key this write changes",
        "if_version_unknown" => "ifVersion names an unknown key",
        "version_conflict" => "the target changed since the given version",
        "busy" => "the server is busy; send the same write again",
        "internal" => "internal server error",
        _ => "the request was refused",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Constraint;
    use serde_json::json;

    #[test]
    fn the_body_leaves_out_empty_detail_and_current() {
        let body = ApiError::new(401, "token_invalid").body();
        assert_eq!(
            body,
            json!({"code": "token_invalid", "message": message("token_invalid")})
        );
    }

    #[test]
    fn a_conflict_names_its_constraint() {
        let e = ApiError::from(Rejection::Conflict(Constraint::ProjectSlugTaken));
        assert_eq!(e.status, 409);
        assert_eq!(
            e.body()["detail"],
            json!({"constraint": "project_slug_taken"})
        );
    }

    #[test]
    fn store_errors_hide_their_cause() {
        let e = ApiError::from(StoreError::Internal("secret path".into()));
        assert_eq!((e.status, e.code.as_str()), (500, "internal"));
        assert!(!e.body().to_string().contains("secret path"));
        assert_eq!(ApiError::from(StoreError::Busy).status, 503);
    }
}
