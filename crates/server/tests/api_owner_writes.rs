//! Owner-only writes refuse a session token before they read anything else of the
//! request: the query string, the body or the write id.

mod common;

use axum::http::StatusCode;
use common::{SESSION, WHOLE, server};
use serde_json::{Value, json};

/// Every owner-only write whose body is held to the default limit.
const WRITES: &[(&str, &str)] = &[
    ("POST", "/api/v1/projects"),
    ("POST", "/api/v1/plans"),
    ("PATCH", "/api/v1/plans/demo/p1"),
    ("POST", "/api/v1/plans/demo/p1/apply"),
    ("POST", "/api/v1/plans/demo/p1/decisions"),
    ("PATCH", "/api/v1/plans/demo/p1/decisions/1"),
    ("POST", "/api/v1/plans/demo/p1/milestones"),
    ("PATCH", "/api/v1/plans/demo/p1/milestones/1"),
    ("POST", "/api/v1/plans/demo/p1/findings"),
    ("PATCH", "/api/v1/plans/demo/p1/findings/1"),
    ("POST", "/api/v1/plans/demo/p1/cards"),
    ("PATCH", "/api/v1/cards/demo/A1"),
    ("POST", "/api/v1/cards/demo/A1/archive"),
    ("POST", "/api/v1/cards/demo/A1/unarchive"),
    ("POST", "/api/v1/cards/demo/A1/links"),
    ("DELETE", "/api/v1/cards/demo/A1/links"),
    ("POST", "/api/v1/groups"),
    ("PATCH", "/api/v1/groups/1"),
    ("POST", "/api/v1/workflows/demo"),
    ("PATCH", "/api/v1/workflows/demo/own"),
    ("PUT", "/api/v1/schemas/demo/extra"),
    ("PUT", "/api/v1/schemas/demo/plans/p1/extra"),
    ("POST", "/api/v1/reservations"),
    ("POST", "/api/v1/reservations/pr/7/release"),
    ("POST", "/api/v1/inbox/1/done"),
];

/// The import, whose body limit is far larger.
const IMPORT: (&str, &str) = ("POST", "/api/v1/import/artifact/demo");

/// Sends the request with both session tokens, which are refused on scope, then with the
/// owner's, which learns what is wrong with it.
async fn refuses(
    s: &common::Server,
    (method, uri): (&str, &str),
    key: Option<&str>,
    body: Option<Value>,
    (status, code): (u16, &str),
) {
    for token in [SESSION, WHOLE] {
        let (got, answer) = s.send(method, uri, Some(token), key, body.clone()).await;
        assert_eq!(got, StatusCode::FORBIDDEN, "{method} {uri}: {answer}");
        assert_eq!(answer["code"], "out_of_scope", "{method} {uri}");
    }
    let (got, answer) = s.send(method, uri, Some(&s.owner), key, body).await;
    assert_eq!(
        (got.as_u16(), answer["code"].as_str()),
        (status, Some(code)),
        "{method} {uri}: {answer}"
    );
}

#[tokio::test]
async fn a_session_is_refused_before_the_query_is_read() {
    let s = server().await;
    s.whole_project_session().await;
    for &(method, path) in WRITES.iter().chain([&IMPORT]) {
        for query in ["x=1", "%FF"] {
            let uri = format!("{path}?{query}");
            let wrong = (422, "field_invalid");
            refuses(&s, (method, &uri), Some("q1"), Some(json!({})), wrong).await;
        }
    }
    assert!(s.events().await.is_empty());
}

#[tokio::test]
async fn a_session_is_refused_before_the_body_is_checked() {
    let s = server().await;
    s.whole_project_session().await;
    let large = json!({ "note": "x".repeat(3 << 20) });
    for &write in WRITES {
        let wrong = (413, "body_too_large");
        refuses(&s, write, Some("b1"), Some(large.clone()), wrong).await;
    }
    assert!(s.events().await.is_empty());
}

#[tokio::test]
async fn a_session_is_refused_before_the_write_id_is_checked() {
    let s = server().await;
    s.whole_project_session().await;
    for &write in WRITES.iter().chain([&IMPORT]) {
        let wrong = (400, "write_id_missing");
        refuses(&s, write, None, Some(json!({})), wrong).await;
    }
    assert!(s.events().await.is_empty());
}

#[tokio::test]
async fn a_session_still_learns_what_is_wrong_with_a_status_write() {
    let s = server().await;
    let uri = "/api/v1/cards/demo/A1/status?x=1";
    let (status, answer) = s
        .send("POST", uri, Some(SESSION), Some("s1"), Some(json!({})))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["code"], "field_invalid");
}
