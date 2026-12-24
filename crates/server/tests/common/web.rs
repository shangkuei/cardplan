//! The web harness: an Access verifier that trusts one test signing key, tokens signed
//! with it (or with another key), and the API and web routes served together.
#![allow(dead_code)]

use super::{Server, seeded};
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use cardplan_core::module::CardModule;
use cardplan_server::app::plugins;
use cardplan_server::app::secret::Secret;
use cardplan_server::app::write::App;
use cardplan_server::store::Reads;
use cardplan_server::web::Access;
use http_body_util::BodyExt;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header};
use serde_json::{Value, json};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use tower::ServiceExt;

pub const TEAM: &str = "demo-team";
pub const AUD: &str = "0123456789abcdef";
pub const OWNER_EMAIL: &str = "owner@example.com";
pub const KID: &str = "test-key";

/// A key pair made for this test run: the private key and the public key, as PEM.
struct Pair {
    private: String,
    public: String,
}

fn pair() -> Pair {
    use rsa::pkcs8::{EncodePrivateKey, EncodePublicKey, LineEnding};
    let key = rsa::PrivateKey::new(&mut getrandom::SysRng, 2048).unwrap();
    Pair {
        private: key.to_pkcs8_pem(LineEnding::LF).unwrap().to_string(),
        public: key
            .to_public_key()
            .to_public_key_pem(LineEnding::LF)
            .unwrap(),
    }
}

/// The key the verifier trusts as [`KID`].
fn trusted() -> &'static Pair {
    static KEY: OnceLock<Pair> = OnceLock::new();
    KEY.get_or_init(pair)
}

/// The private half of the key the verifier trusts.
pub fn test_key() -> &'static str {
    &trusted().private
}

/// The private half of a key the verifier does not trust.
pub fn other_key() -> &'static str {
    static KEY: OnceLock<Pair> = OnceLock::new();
    &KEY.get_or_init(pair).private
}

/// A verifier for [`TEAM`], [`AUD`] and [`OWNER_EMAIL`] that trusts [`test_key`] as key
/// [`KID`].
pub fn access() -> Access {
    let key = DecodingKey::from_rsa_pem(trusted().public.as_bytes()).unwrap();
    Access::new(TEAM, AUD, OWNER_EMAIL, vec![(KID.to_owned(), key)])
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// The claims of a valid Access token for the owner.
pub fn claims() -> Value {
    let now = now();
    json!({
        "aud": [AUD],
        "email": OWNER_EMAIL,
        "exp": now + 300,
        "iat": now - 10,
        "nbf": now - 10,
        "iss": format!("https://{TEAM}.cloudflareaccess.com"),
        "type": "app",
        "identity_nonce": "n",
        "sub": "7335d417-61da-459d-899c-0a01c76a2f94",
        "country": "TW"
    })
}

/// `claims` signed with `key` (PEM) under RS256, with header `kid`.
pub fn sign(key: &str, kid: Option<&str>, claims: &Value) -> String {
    let mut header = Header::new(Algorithm::RS256);
    header.kid = kid.map(str::to_owned);
    jsonwebtoken::encode(
        &header,
        claims,
        &EncodingKey::from_rsa_pem(key.as_bytes()).unwrap(),
    )
    .unwrap()
}

/// `claims` signed with the trusted test key.
pub fn jwt(claims: &Value) -> String {
    sign(test_key(), Some(KID), claims)
}

/// The seeded store of [`super::server`], served with the API and the web routes; the
/// web trusts `access`.
pub async fn web_server(access: Option<Access>) -> Server {
    web_server_with(access, vec![]).await
}

/// [`web_server`], with these plugins.
pub async fn web_server_with(access: Option<Access>, plugins: Vec<Box<dyn CardModule>>) -> Server {
    let (store, owner) = seeded().await;
    let registry = plugins::registry(&store.read().await.unwrap(), plugins)
        .await
        .unwrap();
    let secret = Secret::new("s".repeat(32)).unwrap();
    let app = Arc::new(App::with_registry(store.clone(), secret, registry));
    let router = cardplan_server::router(app, access.map(Arc::new));
    Server {
        router,
        store,
        owner,
    }
}

/// A web response: its status, content type and body.
pub struct Page {
    pub status: StatusCode,
    pub headers: axum::http::HeaderMap,
    pub content_type: String,
    pub body: String,
}

/// `GET uri` with these extra headers.
pub async fn fetch(router: &Router, uri: &str, headers: &[(&str, &str)]) -> Page {
    let mut request = Request::builder().method("GET").uri(uri);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = router
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .map(|v| v.to_str().unwrap().to_owned())
        .unwrap_or_default();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    Page {
        status,
        headers,
        content_type,
        body: String::from_utf8(bytes.to_vec()).unwrap(),
    }
}

/// `GET uri` as the owner, with a valid token in the Access header.
pub async fn owner_get(router: &Router, uri: &str) -> Page {
    let token = jwt(&claims());
    fetch(router, uri, &[("cf-access-jwt-assertion", &token)]).await
}

/// The part of `html` from the element marked `attr="value"` to the next element marked
/// with the same attribute (or the end).
pub fn block<'a>(html: &'a str, attr: &str, value: &str) -> &'a str {
    let start = html
        .find(&format!(r#"{attr}="{value}""#))
        .unwrap_or_else(|| panic!("no {attr}={value} in {html}"));
    let rest = &html[start + 1..];
    let end = rest
        .find(&format!(r#"{attr}=""#))
        .map_or(html.len(), |e| start + 1 + e);
    &html[start..end]
}

/// The number shown for stat `key` in `html`: the digits after `data-stat="key"`.
pub fn stat(html: &str, key: &str) -> u64 {
    let at = html
        .find(&format!(r#"data-stat="{key}""#))
        .unwrap_or_else(|| panic!("no stat {key} in {html}"));
    let digits: String = html[at..]
        .split('>')
        .skip(1)
        .flat_map(|part| part.split('<').next())
        .find(|t| !t.trim().is_empty())
        .unwrap()
        .chars()
        .filter(char::is_ascii_digit)
        .collect();
    digits.parse().unwrap()
}

/// The values of attribute `attr` in `html`, in order.
pub fn all<'a>(html: &'a str, attr: &str) -> Vec<&'a str> {
    html.match_indices(&format!(r#"{attr}=""#))
        .map(|(at, m)| {
            let rest = &html[at + m.len()..];
            &rest[..rest.find('"').unwrap()]
        })
        .collect()
}
