//! cardplan-server library.

pub mod api;
pub mod app;
pub mod import;
pub mod store;
pub mod web;

use axum::http::{HeaderMap, Uri};
use std::sync::Arc;

/// Every route the server serves: the API, and the web pages that `access` opens (none
/// without it). A path no route serves answers the API's 404 under `/api/`, and a web
/// page's 404 behind Access elsewhere.
pub fn router<S: api::Store>(
    app: api::Shared<S>,
    access: Option<Arc<web::Access>>,
) -> axum::Router {
    api::routes(app.clone())
        .merge(web::router(app, access.clone()))
        .fallback(move |uri: Uri, headers: HeaderMap| {
            let access = access.clone();
            async move {
                if uri.path() == "/api" || uri.path().starts_with("/api/") {
                    axum::response::IntoResponse::into_response(api::not_found().await)
                } else {
                    web::not_found(access.as_deref(), &headers)
                }
            }
        })
}
