//! `/web/events`: every write reaches the open pages within a second, and only the owner
//! listens, while their token lasts.

mod common;

use axum::body::Body;
use axum::http::{Request, Response, StatusCode};
use common::web::{access, claims, fetch, jwt, now, owner_get, web_server};
use common::{SESSION, Server};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tokio::time::timeout;
use tower::ServiceExt;

const SECOND: Duration = Duration::from_secs(1);

async fn listen(s: &Server, claims: &Value) -> Response<Body> {
    let request = Request::builder()
        .uri("/web/events")
        .header("cf-access-jwt-assertion", jwt(claims))
        .body(Body::empty())
        .unwrap();
    s.router.clone().oneshot(request).await.unwrap()
}

/// The next message; `None` when the stream ended.
async fn message(body: &mut Body) -> Option<String> {
    let frame = body.frame().await?.unwrap();
    Some(String::from_utf8(frame.into_data().unwrap().to_vec()).unwrap())
}

#[tokio::test]
async fn a_write_shows_on_the_open_pages_within_a_second() {
    let s = web_server(Some(access())).await;
    let stream = listen(&s, &claims()).await;
    assert_eq!(stream.status(), StatusCode::OK);
    assert_eq!(stream.headers()["content-type"], "text/event-stream");
    assert_eq!(stream.headers()["cache-control"], "no-store");
    assert_eq!(stream.headers()["x-content-type-options"], "nosniff");
    let mut body = stream.into_body();
    // A session's status write, and the owner's edit of only the plan's settings.
    let status = json!({"to": "doing", "note": "just now", "ifVersion": {"workflow": 1},
                        "ask": ["which one?"]});
    let plan = json!({"title": "Renamed", "ifVersion": {"plan": 1}});
    let writes = [
        ("POST", "/api/v1/cards/demo/A1/status", SESSION, status),
        ("PATCH", "/api/v1/plans/demo/p1", s.owner.as_str(), plan),
    ];
    let pages = [
        [("/cards/demo/A1", "just now"), ("/inbox", "which one?")],
        [("/", "Renamed"), ("/plans/demo/p1", "Renamed")],
    ];
    for ((method, uri, token, write), pages) in writes.into_iter().zip(pages) {
        let start = Instant::now();
        let (code, out) = s
            .send(method, uri, Some(token), Some(method), Some(write))
            .await;
        assert!(code.is_success(), "{out}");
        let told = timeout(SECOND, message(&mut body)).await.expect("in time");
        assert_eq!(told.unwrap(), "data: change\n\n");
        for (page, shown) in pages {
            let html = owner_get(&s.router, page).await.body;
            assert!(html.contains(shown), "{page}: {html}");
        }
        assert!(start.elapsed() < SECOND, "{:?}", start.elapsed());
    }
}

#[tokio::test]
async fn a_refused_write_says_nothing() {
    let s = web_server(Some(access())).await;
    let mut body = listen(&s, &claims()).await.into_body();
    let bad = json!({"to": "nowhere", "ifVersion": {"workflow": 1}});
    let uri = "/api/v1/cards/demo/A1/status";
    let (code, _) = s
        .send("POST", uri, Some(&s.owner), Some("bad"), Some(bad))
        .await;
    assert!(code.is_client_error());
    let told = timeout(Duration::from_millis(200), message(&mut body)).await;
    assert!(told.is_err(), "{told:?}");
}

#[tokio::test]
async fn only_the_owner_listens_and_only_while_the_token_lasts() {
    let s = web_server(Some(access())).await;
    let page = fetch(&s.router, "/web/events", &[]).await;
    assert_eq!(page.status, StatusCode::UNAUTHORIZED);
    let mut other = claims();
    other["email"] = json!("else@example.com");
    assert_eq!(listen(&s, &other).await.status(), StatusCode::FORBIDDEN);
    let closed = web_server(None).await;
    let page = fetch(&closed.router, "/web/events", &[]).await;
    assert_eq!(page.status, StatusCode::FORBIDDEN);
    // Expired, but still let in for its last second or two: the clocks may differ by 30 s.
    let mut last = claims();
    last["exp"] = json!(now() - 28);
    let stream = listen(&s, &last).await;
    assert_eq!(stream.status(), StatusCode::OK);
    let ended = timeout(4 * SECOND, message(&mut stream.into_body())).await;
    assert_eq!(ended.expect("it closes"), None);
}

#[tokio::test]
async fn every_page_keeps_itself_up_to_date() {
    let s = web_server(Some(access())).await;
    for uri in ["/", "/plans/demo/p1", "/cards/demo/A1", "/inbox"] {
        let page = owner_get(&s.router, uri).await;
        assert!(
            page.body.contains("data-live") && page.body.contains("/static/live.js"),
            "{uri}"
        );
        let policy = page.headers["content-security-policy"].to_str().unwrap();
        assert!(policy.contains("connect-src 'self'"), "{policy}");
    }
    // A page not shown does not listen.
    assert!(
        !owner_get(&s.router, "/cards/demo/NO1")
            .await
            .body
            .contains("live.js")
    );
}

#[tokio::test]
async fn a_page_that_fetches_itself_again_keeps_no_filters() {
    let s = web_server(Some(access())).await;
    let token = jwt(&claims());
    let uri = "/plans/demo/p1?who=you";
    let access = ("cf-access-jwt-assertion", token.as_str());
    let opened = fetch(&s.router, uri, &[access]).await;
    assert!(opened.headers.contains_key("set-cookie"));
    let again = fetch(&s.router, uri, &[access, ("x-refresh", "1")]).await;
    assert_eq!(again.body, opened.body);
    assert!(!again.headers.contains_key("set-cookie"));
}
