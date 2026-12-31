//! A path segment that does not decode to UTF-8 names nothing: every route answers it in
//! the API's error shape, as a read answers a target that does not exist.

mod common;

use axum::http::StatusCode;
use common::{SESSION, WHOLE, server};
use serde_json::{Value, json};

/// Every route with a segment in its path, each time with one segment that is not text.
const PATHS: &[(&str, &str)] = &[
    ("GET", "/api/v1/plans/%FF/p1"),
    ("GET", "/api/v1/plans/demo/%FF"),
    ("PATCH", "/api/v1/plans/%FF/p1"),
    ("PATCH", "/api/v1/plans/demo/%FF"),
    ("GET", "/api/v1/plans/%FF/p1/export"),
    ("GET", "/api/v1/plans/demo/%FF/export"),
    ("POST", "/api/v1/plans/%FF/p1/apply"),
    ("POST", "/api/v1/plans/demo/%FF/apply"),
    ("POST", "/api/v1/plans/demo/%FF/apply?check=1"),
    ("GET", "/api/v1/plans/demo/%FF/decisions"),
    ("POST", "/api/v1/plans/demo/%FF/decisions"),
    ("PATCH", "/api/v1/plans/demo/%FF/decisions/1"),
    ("PATCH", "/api/v1/plans/demo/p1/decisions/%FF"),
    ("GET", "/api/v1/plans/demo/%FF/milestones"),
    ("POST", "/api/v1/plans/demo/%FF/milestones"),
    ("PATCH", "/api/v1/plans/demo/p1/milestones/%FF"),
    ("GET", "/api/v1/plans/demo/%FF/findings"),
    ("POST", "/api/v1/plans/demo/%FF/findings"),
    ("PATCH", "/api/v1/plans/demo/p1/findings/%FF"),
    ("GET", "/api/v1/plans/demo/%FF/cards"),
    ("POST", "/api/v1/plans/demo/%FF/cards"),
    ("GET", "/api/v1/cards/%FF/A1"),
    ("GET", "/api/v1/cards/demo/%FF"),
    ("PATCH", "/api/v1/cards/demo/%FF"),
    ("POST", "/api/v1/cards/demo/%FF/archive"),
    ("POST", "/api/v1/cards/demo/%FF/unarchive"),
    ("POST", "/api/v1/cards/demo/%FF/status"),
    ("GET", "/api/v1/cards/demo/%FF/prime"),
    ("GET", "/api/v1/cards/demo/%FF/prompt"),
    ("POST", "/api/v1/cards/demo/%FF/links"),
    ("DELETE", "/api/v1/cards/demo/%FF/links"),
    ("PATCH", "/api/v1/groups/%FF"),
    ("GET", "/api/v1/workflows/%FF"),
    ("POST", "/api/v1/workflows/%FF"),
    ("PATCH", "/api/v1/workflows/demo/%FF"),
    ("GET", "/api/v1/schemas/%FF"),
    ("PUT", "/api/v1/schemas/demo/%FF"),
    ("GET", "/api/v1/schemas/demo/plans/%FF"),
    ("PUT", "/api/v1/schemas/demo/plans/%FF/extra"),
    ("PUT", "/api/v1/schemas/demo/plans/p1/%FF"),
    ("POST", "/api/v1/reservations/%FF/7/release"),
    ("POST", "/api/v1/reservations/test/%FF/release"),
    ("POST", "/api/v1/inbox/%FF/done"),
    ("POST", "/api/v1/import/artifact/%FF"),
];

async fn answer(s: &common::Server, method: &str, uri: &str, token: &str) -> (u16, Value) {
    let (key, body) = match method {
        "GET" => (None, None),
        _ => (Some("p1"), Some(json!({}))),
    };
    let (status, answer) = s.send(method, uri, Some(token), key, body).await;
    (status.as_u16(), answer["code"].clone())
}

#[tokio::test]
async fn a_path_that_does_not_decode_names_nothing() {
    let s = server().await;
    s.whole_project_session().await;
    for &(method, uri) in PATHS {
        assert_eq!(
            answer(&s, method, uri, &s.owner).await,
            (404, json!("not_found")),
            "{method} {uri}"
        );
        for token in [SESSION, WHOLE] {
            assert_eq!(
                answer(&s, method, uri, token).await,
                (403, json!("out_of_scope")),
                "{method} {uri}"
            );
        }
        let (status, refused) = s.send(method, uri, Some("wrong"), None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri}");
        assert_eq!(refused["code"], "token_invalid", "{method} {uri}");
    }
    assert!(s.events().await.is_empty());
}

#[tokio::test]
async fn a_read_answers_it_like_a_target_that_does_not_exist() {
    let s = server().await;
    s.whole_project_session().await;
    for (bad, missing) in [
        ("/api/v1/plans/demo/%FF", "/api/v1/plans/demo/none"),
        ("/api/v1/cards/demo/%FF", "/api/v1/cards/demo/NO1"),
        ("/api/v1/cards/%FF/A1", "/api/v1/cards/none/A1"),
        ("/api/v1/workflows/%FF", "/api/v1/workflows/none"),
        ("/api/v1/schemas/%FF", "/api/v1/schemas/none"),
    ] {
        for token in [s.owner.as_str(), SESSION, WHOLE] {
            assert_eq!(
                s.get(bad, token).await,
                s.get(missing, token).await,
                "{bad}"
            );
        }
    }
}

#[tokio::test]
async fn the_query_is_still_checked_before_the_path() {
    let s = server().await;
    for (method, uri) in [
        ("GET", "/api/v1/cards/demo/%FF?x=1"),
        ("PATCH", "/api/v1/cards/demo/%FF?x=1"),
    ] {
        assert_eq!(
            answer(&s, method, uri, &s.owner).await,
            (422, json!("field_invalid")),
            "{method} {uri}"
        );
    }
}
