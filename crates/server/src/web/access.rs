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

/// How many Access cookies of one request are tried, so that a request cannot make the
/// server check signatures without bound.
pub const MAX_COOKIES: usize = 4;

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

    /// Whether the request's tokens let the owner in: the Access header's, then each
    /// Access cookie's (a browser may send another app's cookie of the same name); one
    /// that verifies is enough, and its expiry is answered, in seconds from 1970. Two Access headers, or an empty one, count as a token that
    /// does not verify.
    pub fn check(&self, headers: &HeaderMap) -> Result<u64, Refusal> {
        let header = assertion(headers).into_iter();
        let mut refusal = Refusal::Unauthenticated;
        for token in header.chain(cookies(headers, COOKIE).take(MAX_COOKIES).map(Some)) {
            let outcome = token.map_or(Err(Refusal::Unauthenticated), |t| self.verify(t));
            match outcome {
                Ok(expiry) => return Ok(expiry),
                Err(Refusal::Forbidden) => refusal = Refusal::Forbidden,
                Err(Refusal::Unauthenticated) => {}
            }
        }
        Err(refusal)
    }

    /// Whether `token` lets the owner in, and when it expires.
    pub fn verify(&self, token: &str) -> Result<u64, Refusal> {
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
            // A number, since it verified; `as` cuts a fraction off.
            Ok(claims["exp"].as_f64().unwrap_or(0.0) as u64)
        } else {
            Err(Refusal::Forbidden)
        }
    }
}

/// The Access header's token: `None` without the header, `Some(None)` when it is sent
/// twice, empty or not text.
fn assertion(headers: &HeaderMap) -> Option<Option<&str>> {
    let mut sent = headers.get_all(ASSERTION_HEADER).iter();
    let first = sent.next()?;
    if sent.next().is_some() {
        return Some(None);
    }
    Some(first.to_str().ok().filter(|t| !t.is_empty()))
}

/// The values of the cookies called `name`, read as bytes so that another cookie's bytes
/// that are not text do not hide them.
pub fn cookies<'a>(headers: &'a HeaderMap, name: &'a str) -> impl Iterator<Item = &'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .flat_map(|v| v.as_bytes().split(|b| *b == b';'))
        .filter_map(|pair| {
            let at = pair.iter().position(|b| *b == b'=')?;
            let (key, value) = (pair[..at].trim_ascii(), &pair[at + 1..]);
            let value = value.trim_ascii();
            // A cookie value may come in double quotes.
            let value = value
                .strip_prefix(b"\"")
                .and_then(|v| v.strip_suffix(b"\""))
                .unwrap_or(value);
            (key == name.as_bytes()).then_some(value)
        })
        .filter_map(|value| std::str::from_utf8(value).ok())
        .filter(|value| !value.is_empty())
}
