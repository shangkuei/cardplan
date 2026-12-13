//! cardplan-server library.

pub mod api;
pub mod app;
pub mod import;
pub mod store;
pub mod web;

use std::sync::Arc;

/// Every route the server serves: the API, and the web pages that `access` opens (none
/// without it).
pub fn router<S: api::Store>(
    app: api::Shared<S>,
    access: Option<Arc<web::Access>>,
) -> axum::Router {
    api::router(app.clone()).merge(web::router(app, access))
}
