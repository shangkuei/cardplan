//! The server secret and the values derived from it.

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;

/// The environment variable that holds the secret.
pub const SECRET_ENV: &str = "CARDPLAN_SECRET";

/// The shortest secret accepted, in bytes.
pub const MIN_SECRET_BYTES: usize = 32;

/// The server secret. Claim ids are derived from it, so a replay can recompute the claim
/// id a write issued.
#[derive(Clone)]
pub struct Secret(Vec<u8>);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// Why no secret could be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecretError {
    /// The variable is not set.
    Missing,
    /// The variable is shorter than [`MIN_SECRET_BYTES`].
    TooShort,
    /// The variable is not valid Unicode.
    NotUnicode,
}

impl std::fmt::Display for SecretError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => write!(f, "{SECRET_ENV} is not set"),
            Self::TooShort => write!(f, "{SECRET_ENV} must be at least {MIN_SECRET_BYTES} bytes"),
            Self::NotUnicode => write!(f, "{SECRET_ENV} is not valid Unicode"),
        }
    }
}

impl std::error::Error for SecretError {}

/// Lowercase hex of `bytes`.
pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// The SHA-256 of a claim id, as the receipt stores it.
pub fn claim_hash(claim_id: &str) -> Vec<u8> {
    Sha256::digest(claim_id.as_bytes()).to_vec()
}

impl Secret {
    /// A secret from its value; `None` when it is shorter than [`MIN_SECRET_BYTES`].
    pub fn new(value: impl Into<Vec<u8>>) -> Option<Self> {
        let value = value.into();
        (value.len() >= MIN_SECRET_BYTES).then_some(Self(value))
    }

    /// The secret in [`SECRET_ENV`].
    pub fn from_env() -> Result<Self, SecretError> {
        match std::env::var(SECRET_ENV) {
            Ok(value) => Self::new(value).ok_or(SecretError::TooShort),
            Err(std::env::VarError::NotPresent) => Err(SecretError::Missing),
            Err(std::env::VarError::NotUnicode(_)) => Err(SecretError::NotUnicode),
        }
    }

    fn mac(&self, label: &str, value: &str) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.0).expect("HMAC takes any key length");
        mac.update(label.as_bytes());
        mac.update(value.as_bytes());
        hex(&mac.finalize().into_bytes())
    }

    /// The claim id a write with `write_id` issues: HMAC-SHA256 over `claim:` and the
    /// write id, in lowercase hex.
    pub fn claim_id(&self, write_id: &str) -> String {
        self.mac("claim:", write_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_matches_the_published_test_vector() {
        // RFC 4231, test case 2.
        let secret = Secret(b"Jefe".to_vec());
        assert_eq!(
            secret.mac("what do ya want ", "for nothing?"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn claim_ids_depend_on_the_secret_and_the_write_id() {
        let a = Secret::new("one".repeat(11)).unwrap();
        let b = Secret::new("two".repeat(11)).unwrap();
        assert_eq!(a.claim_id("w1"), a.claim_id("w1"));
        assert_eq!(a.claim_id("w1"), a.mac("claim:", "w1"));
        assert_ne!(a.claim_id("w1"), a.claim_id("w2"));
        assert_ne!(a.claim_id("w1"), b.claim_id("w1"));
        assert_eq!(a.claim_id("w1").len(), 64);
    }

    #[test]
    fn the_claim_hash_is_the_sha256_of_the_claim_id() {
        assert_eq!(
            hex(&claim_hash("abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn a_short_secret_is_refused_and_debug_hides_the_value() {
        assert!(Secret::new("").is_none());
        assert!(Secret::new("x".repeat(MIN_SECRET_BYTES - 1)).is_none());
        let value = "hunter2".repeat(5);
        let shown = format!("{:?}", Secret::new(value.as_str()).unwrap());
        assert!(!shown.contains("hunter2"), "{shown}");
    }
}
