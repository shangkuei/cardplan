//! Cloudflare Access tokens: who may open the web pages. Every web route asks for a
//! token that Access signed for this application, carrying the owner's email.

use axum::http::{HeaderMap, header};
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde_json::Value;
use std::collections::HashMap;

/// The header Access adds to every request it lets through.
pub const ASSERTION_HEADER: &str = "cf-access-jwt-assertion";

/// The cookie Access sets in the browser.
pub const COOKIE: &str = "CF_Authorization";

/// How far a token's times may be off the server's clock, in seconds.
pub const LEEWAY_SECONDS: u64 = 30;

/// Why a request is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// 401: no token, more than one, or one that does not verify (signature, key,
    /// issuer, audience or time).
    Unauthenticated,
    /// 403: a valid token for someone other than the owner, such as a service token,
    /// which carries no email.
    Forbidden,
}

/// What a token must hold to open the web pages.
pub struct Access {
    issuer: String,
    audience: String,
    owner_email: String,
    keys: HashMap<String, DecodingKey>,
}

impl std::fmt::Debug for Access {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Access")
            .field("issuer", &self.issuer)
            .field("audience", &self.audience)
            .field("keys", &self.keys.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl Access {
    /// Tokens of Access team `team` (the `<team>` of `<team>.cloudflareaccess.com`) for
    /// the application with audience tag `audience`, held by `owner_email` and signed
    /// with one of `keys` (key id, RSA public key).
    pub fn new(
        team: &str,
        audience: &str,
        owner_email: &str,
        keys: Vec<(String, DecodingKey)>,
    ) -> Self {
        Self {
            issuer: format!("https://{team}.cloudflareaccess.com"),
            audience: audience.to_owned(),
            owner_email: owner_email.to_owned(),
            keys: keys.into_iter().collect(),
        }
    }

    /// Whether the request's token lets the owner in: the Access header when the request
    /// carries it, else the Access cookie.
    pub fn check(&self, headers: &HeaderMap) -> Result<(), Refusal> {
        self.verify(token(headers)?)
    }

    /// Whether `token` lets the owner in.
    pub fn verify(&self, token: &str) -> Result<(), Refusal> {
        let header = jsonwebtoken::decode_header(token).map_err(|_| Refusal::Unauthenticated)?;
        let key = header
            .kid
            .as_deref()
            .and_then(|kid| self.keys.get(kid))
            .ok_or(Refusal::Unauthenticated)?;
        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_issuer(&[&self.issuer]);
        validation.set_audience(&[&self.audience]);
        validation.set_required_spec_claims(&["exp", "iss", "aud"]);
        validation.validate_nbf = true;
        validation.leeway = LEEWAY_SECONDS;
        let claims = jsonwebtoken::decode::<Value>(token, key, &validation)
            .map_err(|_| Refusal::Unauthenticated)?
            .claims;
        let email = claims.get("email").and_then(Value::as_str).unwrap_or("");
        if !email.is_empty() && email.eq_ignore_ascii_case(&self.owner_email) {
            Ok(())
        } else {
            Err(Refusal::Forbidden)
        }
    }
}

/// The one token the request carries: the Access header's when there is one, else the
/// Access cookie's. Two of either is no token.
fn token(headers: &HeaderMap) -> Result<&str, Refusal> {
    let mut sent = headers.get_all(ASSERTION_HEADER).iter();
    if let Some(first) = sent.next() {
        if sent.next().is_some() {
            return Err(Refusal::Unauthenticated);
        }
        return first
            .to_str()
            .ok()
            .filter(|t| !t.is_empty())
            .ok_or(Refusal::Unauthenticated);
    }
    let mut found = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .filter(|(name, _)| *name == COOKIE)
        .map(|(_, value)| value);
    match (found.next(), found.next()) {
        (Some(value), None) if !value.is_empty() => Ok(value),
        _ => Err(Refusal::Unauthenticated),
    }
}
