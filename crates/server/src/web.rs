//! The web pages: server-rendered HTML from askama templates, with the stylesheet
//! embedded in the binary. Every route asks for the owner's Cloudflare Access token
//! ([`access`]); a server without Access settings refuses them all.

pub mod access;
mod board;
mod card;
mod inbox;
mod live;
mod overview;

pub use access::{Access, Refusal};

use crate::api::{Shared, Store};
use crate::store::StoreError;
use askama::Template;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Router};
use board::Filters;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The stylesheet every page links.
const STYLESHEET: &str = include_str!("../static/app.css");

/// The plan board's script.
const BOARD_SCRIPT: &str = include_str!("../static/board.js");

/// The card page's script.
const CARD_SCRIPT: &str = include_str!("../static/card.js");

/// The script that keeps every page up to date.
const LIVE_SCRIPT: &str = include_str!("../static/live.js");

/// The header live.js sends when it fetches a page again.
const REFRESH_HEADER: &str = "x-refresh";

/// Shared state of the web handlers.
struct WebState<S> {
    app: Shared<S>,
}

impl<S> Clone for WebState<S> {
    fn clone(&self) -> Self {
        Self {
            app: self.app.clone(),
        }
    }
}

/// The web routes over `app`, open to the owner's Access token as `access` checks it;
/// with `None` (Access not set up) every route answers 403.
pub fn router<S: Store>(app: Shared<S>, access: Option<Arc<Access>>) -> Router {
    Router::new()
        .route("/", get(overview_page::<S>))
        .route("/plans/{project}/{plan}", get(board_page::<S>))
        .route("/cards/{project}/{code}", get(card_page::<S>))
        .route("/inbox", get(inbox_page::<S>))
        .route("/web/events", get(live_events::<S>))
        .route("/static/app.css", get(stylesheet))
        .route("/static/board.js", get(board_script))
        .route("/static/card.js", get(card_script))
        .route("/static/live.js", get(live_script))
        // Pages the overview links to that later work adds; until then they say so.
        .route("/plans/{project}/{plan}/flow", get(not_yet))
        .route("/events", get(not_yet))
        .method_not_allowed_fallback(|| async { Refused::Method.into_response() })
        .layer(middleware::from_fn_with_state(access, guard))
        .with_state(WebState { app })
}

/// When the token that let a request in expires, in seconds from 1970.
#[derive(Clone, Copy)]
struct Expiry(u64);

/// Lets a request through only with the owner's Access token.
async fn guard(
    State(access): State<Option<Arc<Access>>>,
    mut request: Request,
    next: Next,
) -> Response {
    match admit(access.as_deref(), request.headers()) {
        Ok(expiry) => {
            request.extensions_mut().insert(expiry);
            next.run(request).await
        }
        Err(why) => why.into_response(),
    }
}

/// Whether `access` lets a request with `headers` in.
fn admit(access: Option<&Access>, headers: &HeaderMap) -> Result<Expiry, Refused> {
    let access = access.ok_or(Refused::NotSetUp)?;
    access.check(headers).map(Expiry).map_err(|r| match r {
        Refusal::Unauthenticated => Refused::SignIn,
        Refusal::Forbidden => Refused::NotOwner,
    })
}

/// The answer to a path outside the API that no route serves: a 404 page, behind Access
/// like every web page.
pub fn not_found(access: Option<&Access>, headers: &HeaderMap) -> Response {
    admit(access, headers)
        .err()
        .unwrap_or(Refused::NotFound)
        .into_response()
}

/// Why a page is not shown, as the refusal page says it.
#[derive(Clone, Copy)]
enum Refused {
    NotSetUp,
    SignIn,
    NotOwner,
    NotYet,
    NotFound,
    Method,
    Busy,
    Failed,
}

#[derive(Template)]
#[template(path = "refused.html")]
struct RefusedPage {
    heading: &'static str,
    text: &'static str,
    /// Whether the page links the stylesheet: not on refusals by Access, whose browser
    /// could not load it.
    styled: bool,
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        let (status, heading, text) = match self {
            Self::NotSetUp => (
                StatusCode::FORBIDDEN,
                "網頁尚未開放",
                "這台伺服器還沒有設定 Cloudflare Access，所以不提供網頁。",
            ),
            Self::SignIn => (
                StatusCode::UNAUTHORIZED,
                "需要登入",
                "請經由 Cloudflare Access 開啟這個網頁。",
            ),
            Self::NotOwner => (
                StatusCode::FORBIDDEN,
                "沒有權限",
                "只有計畫的擁有者可以開啟這個網頁。",
            ),
            Self::NotYet => (
                StatusCode::NOT_FOUND,
                "這一頁還沒做好",
                "這個畫面會在之後的版本加入。",
            ),
            Self::NotFound => (StatusCode::NOT_FOUND, "找不到這一頁", "請從總覽重新進入。"),
            Self::Method => (
                StatusCode::METHOD_NOT_ALLOWED,
                "不能這樣操作",
                "這個網頁不接受這種請求。",
            ),
            Self::Busy => (
                StatusCode::SERVICE_UNAVAILABLE,
                "伺服器忙碌中",
                "請稍後重新整理。",
            ),
            Self::Failed => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "無法顯示這一頁",
                "伺服器發生錯誤，原因已記在伺服器的紀錄。",
            ),
        };
        let styled = !matches!(self, Self::NotSetUp | Self::SignIn | Self::NotOwner);
        let mut response = page(
            status,
            &RefusedPage {
                heading,
                text,
                styled,
            },
        );
        if status == StatusCode::UNAUTHORIZED {
            // A 401 names how to authenticate: through Cloudflare Access.
            response.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static(r#"CloudflareAccess realm="cardplan""#),
            );
        }
        response
    }
}

impl From<StoreError> for Refused {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::Busy => Self::Busy,
            StoreError::Internal(m) => {
                eprintln!("cardplan-server: internal error: {m}");
                Self::Failed
            }
        }
    }
}

/// What every page allows the browser: its own stylesheet and inline styles (the
/// widths of progress bars; `style-src-attr` alone is unknown to Safari before 15.4),
/// its own script files and requests by them, and no framing by other sites.
const CONTENT_SECURITY_POLICY: &str = "default-src 'none'; style-src 'self' 'unsafe-inline'; \
    script-src 'self'; connect-src 'self'; img-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'";

/// `template` rendered as an HTML response with `status`; never cached, since every
/// page shows the store as it is now.
fn page(status: StatusCode, template: &impl Template) -> Response {
    let mut response = match template.render() {
        Ok(html) => (status, Html(html)).into_response(),
        Err(e) => {
            eprintln!("cardplan-server: template failed: {e}");
            let html = "<!DOCTYPE html><html lang=\"zh-Hant\"><meta charset=\"utf-8\">\
                        <title>無法顯示這一頁</title><p>無法顯示這一頁。</p></html>";
            (StatusCode::INTERNAL_SERVER_ERROR, Html(html)).into_response()
        }
    };
    let headers = response.headers_mut();
    for (name, value) in [
        (header::CACHE_CONTROL, "no-store"),
        (header::CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "same-origin"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

/// `GET /`: the overview.
async fn overview_page<S: Store>(State(state): State<WebState<S>>) -> Response {
    match overview::overview(&state.app).await {
        Ok(view) => page(StatusCode::OK, &view),
        Err(e) => Refused::from(e).into_response(),
    }
}

/// `GET /plans/{project}/{plan}`: the plan's board, with the filters of the address, else
/// those the browser kept. An address that chooses filters makes the browser keep them,
/// except when an open page only fetches itself again.
async fn board_page<S: Store>(
    State(state): State<WebState<S>>,
    path: Result<Path<(String, String)>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    // A path that is not text names no plan.
    let Ok(Path((project, plan))) = path else {
        return Refused::NotFound.into_response();
    };
    let chosen = Filters::chosen(&uri);
    let kept = || Filters::remembered(&headers).unwrap_or_default();
    let filters = chosen.clone().unwrap_or_else(kept);
    let view = match board::board(&state.app, &project, &plan, &filters).await {
        Ok(Some(view)) => view,
        Ok(None) => return Refused::NotFound.into_response(),
        Err(e) => return Refused::from(e).into_response(),
    };
    let mut response = page(StatusCode::OK, &view);
    // The plan exists, so its slugs are safe in the cookie's path.
    let chosen = chosen.filter(|_| !headers.contains_key(REFRESH_HEADER));
    let cookie = chosen.map(|f| f.cookie(&project, &plan));
    if let Some(cookie) = cookie.and_then(|c| HeaderValue::from_str(&c).ok()) {
        response.headers_mut().insert(header::SET_COOKIE, cookie);
    }
    response
}

/// `GET /cards/{project}/{code}`: one card.
async fn card_page<S: Store>(
    State(state): State<WebState<S>>,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Response {
    // A path that is not text names no card.
    let Ok(Path((project, code))) = path else {
        return Refused::NotFound.into_response();
    };
    match card::card(&state.app, &project, &code).await {
        Ok(Some(view)) => page(StatusCode::OK, &view),
        Ok(None) => Refused::NotFound.into_response(),
        Err(e) => Refused::from(e).into_response(),
    }
}

/// `GET /inbox`: what waits on the owner.
async fn inbox_page<S: Store>(State(state): State<WebState<S>>) -> Response {
    match inbox::inbox(&state.app).await {
        Ok(view) => page(StatusCode::OK, &view),
        Err(e) => Refused::from(e).into_response(),
    }
}

/// `GET /web/events`: a message for each write, until the caller's token would be
/// refused.
async fn live_events<S: Store>(
    State(state): State<WebState<S>>,
    Extension(Expiry(expiry)): Extension<Expiry>,
) -> Response {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = now.unwrap_or_default();
    let refused = Duration::from_secs(expiry.saturating_add(access::LEEWAY_SECONDS));
    let mut response = live::stream(
        state.app.subscribe(),
        state.app.closing(),
        refused.saturating_sub(now),
    );
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

/// A page that later work adds.
async fn not_yet() -> Response {
    Refused::NotYet.into_response()
}

/// `GET /static/app.css`: the embedded stylesheet.
async fn stylesheet() -> Response {
    embedded("text/css; charset=utf-8", STYLESHEET)
}

/// `GET /static/board.js`: the plan board's script.
async fn board_script() -> Response {
    embedded("text/javascript; charset=utf-8", BOARD_SCRIPT)
}

/// `GET /static/card.js`: the card page's script.
async fn card_script() -> Response {
    embedded("text/javascript; charset=utf-8", CARD_SCRIPT)
}

/// `GET /static/live.js`: the script that keeps every page up to date.
async fn live_script() -> Response {
    embedded("text/javascript; charset=utf-8", LIVE_SCRIPT)
}

/// A file built into the server.
fn embedded(content_type: &'static str, body: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "no-cache"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        body,
    )
        .into_response()
}
