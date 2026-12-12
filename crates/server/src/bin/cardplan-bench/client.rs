//! Requests to the server's router in process: the time measured is the server's own,
//! with no network in between.

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use serde_json::Value;
use std::time::{Duration, Instant};
use tower::ServiceExt;

/// The router and the bearer token every request carries.
#[derive(Clone)]
pub struct Client {
    pub router: Router,
    pub token: String,
}

/// A response and how long the server took to give it, body included.
pub struct Answer {
    pub status: u16,
    pub body: Value,
    pub took: Duration,
}

impl Client {
    pub async fn send(
        &self,
        method: &str,
        uri: &str,
        key: Option<&str>,
        body: Option<Value>,
    ) -> Answer {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {}", self.token))
            .header("content-type", "application/json");
        if let Some(key) = key {
            request = request.header("idempotency-key", key);
        }
        let body = body.map_or_else(Body::empty, |v| Body::from(v.to_string()));
        let request = request.body(body).expect("a valid request");
        let started = Instant::now();
        let response = self
            .router
            .clone()
            .oneshot(request)
            .await
            .expect("the router never fails");
        let status = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("the body is read in full");
        let took = started.elapsed();
        Answer {
            status,
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            took,
        }
    }

    pub async fn get(&self, uri: &str) -> Answer {
        self.send("GET", uri, None, None).await
    }
}
