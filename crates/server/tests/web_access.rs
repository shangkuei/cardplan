//! Every web route asks for the owner's Cloudflare Access token: a valid signature from
//! a trusted key, the team's issuer, the application's audience, a time inside its
//! validity and the owner's email.

mod common;

use axum::http::StatusCode;
use common::web::{
    AUD, KID, OWNER_EMAIL, TEAM, access, claims, fetch, jwt, now, other_key, owner_get, sign,
    test_key, web_server,
};
use serde_json::{Value, json};

/// The web routes this module serves.
const ROUTES: [&str; 8] = [
    "/",
    "/static/app.css",
    "/static/board.js",
    "/plans/demo/p1",
    "/plans/demo/p1/flow",
    "/cards/demo/A1",
    "/inbox",
    "/events",
];

async fn status_with(token: &str) -> StatusCode {
    let s = web_server(Some(access())).await;
    fetch(&s.router, "/", &[("cf-access-jwt-assertion", token)])
        .await
        .status
}

fn with(changes: Value) -> Value {
    let mut c = claims();
    for (k, v) in changes.as_object().unwrap() {
        if v.is_null() {
            c.as_object_mut().unwrap().remove(k);
        } else {
            c[k] = v.clone();
        }
    }
    c
}

#[tokio::test]
async fn the_owner_s_token_opens_every_route() {
    let s = web_server(Some(access())).await;
    for route in ROUTES {
        let page = owner_get(&s.router, route).await;
        // The pages later work adds say so for now.
        let expected = if route.ends_with("/flow")
            || route.starts_with("/cards")
            || route == "/inbox"
            || route == "/events"
        {
            StatusCode::NOT_FOUND
        } else {
            StatusCode::OK
        };
        assert_eq!(page.status, expected, "{route}: {}", page.body);
        assert!(page.content_type.starts_with("text/"), "{route}");
    }
}

#[tokio::test]
async fn unknown_web_paths_and_methods_answer_pages_behind_access() {
    let s = web_server(Some(access())).await;
    for path in ["/plans/demo", "/inbox/", "/nothing"] {
        assert_eq!(
            fetch(&s.router, path, &[]).await.status,
            StatusCode::UNAUTHORIZED,
            "{path}"
        );
        let page = owner_get(&s.router, path).await;
        assert_eq!(page.status, StatusCode::NOT_FOUND, "{path}");
        assert!(page.content_type.starts_with("text/html"), "{path}");
    }
    // The API keeps its own error shape, without Access.
    let (code, body) = s.get("/api/v1/nothing", &s.owner.clone()).await;
    assert_eq!(
        (code, body["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("not_found"))
    );
    let (code, body) = s
        .send(
            "DELETE",
            "/api/v1/projects",
            Some(&s.owner.clone()),
            None,
            None,
        )
        .await;
    assert_eq!(
        (code, body["code"].as_str()),
        (StatusCode::METHOD_NOT_ALLOWED, Some("method_not_allowed"))
    );
    // A web route asked with another method.
    let token = jwt(&claims());
    let response = tower::ServiceExt::oneshot(
        s.router.clone(),
        axum::http::Request::builder()
            .method("POST")
            .uri("/")
            .header("cf-access-jwt-assertion", &token)
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert!(
        response.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
}

#[tokio::test]
async fn a_quoted_access_cookie_is_read() {
    let s = web_server(Some(access())).await;
    let cookie = format!("CF_Authorization=\"{}\"", jwt(&claims()));
    assert_eq!(
        fetch(&s.router, "/", &[("cookie", &cookie)]).await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn refusal_pages_link_no_stylesheet_they_could_not_load() {
    let s = web_server(Some(access())).await;
    let page = fetch(&s.router, "/", &[]).await;
    assert!(!page.body.contains("/static/app.css"), "{}", page.body);
    // Pages the owner reaches through Access keep it.
    let page = owner_get(&s.router, "/inbox").await;
    assert!(page.body.contains("/static/app.css"), "{}", page.body);
}

#[tokio::test]
async fn the_token_may_come_in_the_access_cookie() {
    let s = web_server(Some(access())).await;
    let cookie = format!("theme=dark; CF_Authorization={}", jwt(&claims()));
    let page = fetch(&s.router, "/", &[("cookie", &cookie)]).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
}

#[tokio::test]
async fn one_good_access_cookie_among_others_lets_the_owner_in() {
    let s = web_server(Some(access())).await;
    let good = jwt(&claims());
    let other = sign(other_key(), Some(KID), &claims());
    let cookie = format!("CF_Authorization={other}; CF_Authorization={good}");
    let page = fetch(&s.router, "/", &[("cookie", &cookie)]).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    // Another cookie's bytes that are not text do not hide it.
    let mut request = axum::http::Request::builder().uri("/");
    request = request.header(
        "cookie",
        axum::http::HeaderValue::from_bytes(
            format!("pref=\u{e9}; CF_Authorization={good}").as_bytes(),
        )
        .unwrap(),
    );
    let response = tower::ServiceExt::oneshot(
        s.router.clone(),
        request.body(axum::body::Body::empty()).unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    // Only the first few cookies are tried.
    let many = format!(
        "{}CF_Authorization={good}",
        "CF_Authorization=x; ".repeat(4)
    );
    let page = fetch(&s.router, "/", &[("cookie", &many)]).await;
    assert_eq!(page.status, StatusCode::UNAUTHORIZED);
    // A valid token for someone else is forbidden; only bad ones is unauthenticated.
    let stranger = jwt(&with(json!({"email": "someone@example.com"})));
    let cookie = format!("CF_Authorization={other}; CF_Authorization={stranger}");
    let page = fetch(&s.router, "/", &[("cookie", &cookie)]).await;
    assert_eq!(page.status, StatusCode::FORBIDDEN);
    let cookie = format!("CF_Authorization={other}; CF_Authorization=");
    let page = fetch(&s.router, "/", &[("cookie", &cookie)]).await;
    assert_eq!(page.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn no_token_is_refused_on_every_route() {
    let s = web_server(Some(access())).await;
    for route in ROUTES {
        let page = fetch(&s.router, route, &[]).await;
        assert_eq!(page.status, StatusCode::UNAUTHORIZED, "{route}");
        assert!(page.content_type.starts_with("text/html"), "{route}");
        assert!(!page.body.contains("demo"), "{route}: {}", page.body);
        assert!(page.headers.contains_key("www-authenticate"), "{route}");
    }
}

#[tokio::test]
async fn pages_are_not_cached_framed_or_sniffed() {
    let s = web_server(Some(access())).await;
    for page in [
        owner_get(&s.router, "/").await,
        fetch(&s.router, "/", &[]).await,
    ] {
        let header = |name: &str| page.headers[name].to_str().unwrap().to_owned();
        assert_eq!(header("cache-control"), "no-store");
        assert_eq!(header("x-content-type-options"), "nosniff");
        assert!(header("content-security-policy").contains("frame-ancestors 'none'"));
    }
}

#[tokio::test]
async fn an_unconfigured_web_refuses_every_route() {
    let s = web_server(None).await;
    for route in ROUTES {
        let page = owner_get(&s.router, route).await;
        assert_eq!(page.status, StatusCode::FORBIDDEN, "{route}");
    }
    // The API is not behind Access.
    let (code, _) = s.get("/api/v1/projects", &s.owner.clone()).await;
    assert_eq!(code, StatusCode::OK);
}

#[tokio::test]
async fn a_token_from_another_key_or_kid_is_refused() {
    assert_eq!(
        status_with(&sign(other_key(), Some(KID), &claims())).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status_with(&sign(test_key(), Some("other"), &claims())).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status_with(&sign(test_key(), None, &claims())).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn a_token_signed_with_a_shared_secret_is_refused() {
    let header = jsonwebtoken::Header {
        kid: Some(KID.to_owned()),
        ..jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256)
    };
    let token = jsonwebtoken::encode(
        &header,
        &claims(),
        &jsonwebtoken::EncodingKey::from_secret(b"guess").unwrap(),
    )
    .unwrap();
    assert_eq!(status_with(&token).await, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_token_for_another_team_or_application_is_refused() {
    for changes in [
        json!({"iss": "https://other.cloudflareaccess.com"}),
        json!({"iss": null}),
        json!({"aud": ["other"]}),
        json!({"aud": null}),
    ] {
        assert_eq!(
            status_with(&jwt(&with(changes.clone()))).await,
            StatusCode::UNAUTHORIZED,
            "{changes}"
        );
    }
    // Access may send the audience as one string.
    assert_eq!(
        status_with(&jwt(&with(json!({"aud": AUD})))).await,
        StatusCode::OK
    );
    assert_eq!(
        status_with(&jwt(&with(
            json!({"iss": format!("https://{TEAM}.cloudflareaccess.com")})
        )))
        .await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_token_outside_its_validity_is_refused() {
    let now = now();
    for changes in [
        json!({"exp": now - 120}),
        json!({"exp": null}),
        json!({"nbf": now + 120}),
    ] {
        assert_eq!(
            status_with(&jwt(&with(changes.clone()))).await,
            StatusCode::UNAUTHORIZED,
            "{changes}"
        );
    }
}

#[tokio::test]
async fn a_token_without_the_owner_s_email_is_forbidden() {
    // A service token's JWT carries no email.
    for changes in [
        json!({"email": null, "common_name": "client-id.access"}),
        json!({"email": "someone@example.com"}),
        json!({"email": ""}),
        json!({"email": 7}),
    ] {
        assert_eq!(
            status_with(&jwt(&with(changes.clone()))).await,
            StatusCode::FORBIDDEN,
            "{changes}"
        );
    }
    // Email addresses compare without regard to ASCII case.
    let upper = OWNER_EMAIL.to_ascii_uppercase();
    assert_eq!(
        status_with(&jwt(&with(json!({"email": upper})))).await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn malformed_or_doubled_tokens_are_refused() {
    let s = web_server(Some(access())).await;
    let good = jwt(&claims());
    for headers in [
        vec![("cf-access-jwt-assertion", "not-a-jwt")],
        vec![("cf-access-jwt-assertion", "")],
        vec![
            ("cf-access-jwt-assertion", good.as_str()),
            ("cf-access-jwt-assertion", good.as_str()),
        ],
    ] {
        let page = fetch(&s.router, "/", &headers).await;
        assert_eq!(page.status, StatusCode::UNAUTHORIZED, "{headers:?}");
    }
    // A bad header does not hide a good cookie.
    let cookie = format!("CF_Authorization={good}");
    let page = fetch(
        &s.router,
        "/",
        &[("cf-access-jwt-assertion", "bad"), ("cookie", &cookie)],
    )
    .await;
    assert_eq!(page.status, StatusCode::OK);
}

#[tokio::test]
async fn the_stylesheet_is_embedded() {
    let s = web_server(Some(access())).await;
    let page = owner_get(&s.router, "/static/app.css").await;
    assert!(
        page.content_type.starts_with("text/css"),
        "{}",
        page.content_type
    );
    for token in [
        "--paper",
        "--panel",
        "Noto Sans TC",
        "prefers-color-scheme: dark",
        "44px",
    ] {
        assert!(page.body.contains(token), "{token}");
    }
}
