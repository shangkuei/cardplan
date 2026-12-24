//! The single write path: every business write goes through [`App::write`].

pub use crate::store::CLAIM_KEY;

use super::secret::{Secret, claim_hash};
use crate::store::{
    Base, Decision, Identity, Outcome, ReadPlan, Reject, Rejection, Route, Snapshot, StoreError,
    WriteLogic, WriteRequest, WriteStore, check_with_retry, execute_with_retry,
};
use cardplan_core::module::Registry;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{broadcast, watch};

/// Committed writes kept for slow subscribers before they miss some.
const PUBLISH_CAPACITY: usize = 1024;

/// SHA-256 of the method, the path with its query, and the raw body, joined by newlines.
pub fn request_hash(method: &str, path_and_query: &str, body: &[u8]) -> Vec<u8> {
    let mut hash = Sha256::new();
    hash.update(method.as_bytes());
    hash.update(b"\n");
    hash.update(path_and_query.as_bytes());
    hash.update(b"\n");
    hash.update(body);
    hash.finalize().to_vec()
}

/// A write as it arrives, before its write id is checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Incoming<'a> {
    /// The Idempotency-Key header, when sent.
    pub write_id: Option<&'a str>,
    /// The authenticated caller.
    pub identity: Identity,
    /// The route target.
    pub route: Route,
    /// HTTP method.
    pub method: &'a str,
    /// Path with the query string, as sent.
    pub path_and_query: &'a str,
    /// The raw body.
    pub body: Vec<u8>,
}

/// 400: the write carries no write id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WriteIdMissing;

impl WriteIdMissing {
    /// The error code sent to clients.
    pub const CODE: &str = "write_id_missing";
}

/// The store request for a write; a missing or blank write id is refused.
pub fn prepare(incoming: Incoming<'_>) -> Result<WriteRequest, WriteIdMissing> {
    let write_id = incoming
        .write_id
        .filter(|id| !id.trim().is_empty())
        .ok_or(WriteIdMissing)?;
    Ok(WriteRequest {
        write_id: write_id.to_owned(),
        request_hash: request_hash(incoming.method, incoming.path_and_query, &incoming.body),
        identity: incoming.identity,
        route: incoming.route,
        body: incoming.body,
    })
}

/// A committed write that appended events, published after the commit. It is a wake-up,
/// not the feed: writes may be published out of commit order, and a write whose caller
/// is cancelled while it commits is not published. Subscribers read the events after the
/// last id they have seen, and catch up the same way on a missed or lagged message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Committed {
    /// The write's id.
    pub write_id: String,
    /// Ids of the events it appended, in order.
    pub events: Vec<i64>,
}

/// The write path: the store, the secret claims derive from, and the publisher of
/// committed writes.
pub struct App<S> {
    store: S,
    secret: Secret,
    registry: Registry,
    committed: broadcast::Sender<Committed>,
    closing: watch::Sender<bool>,
    public_url: Option<super::prime::PublicUrl>,
}

impl<S: std::fmt::Debug> std::fmt::Debug for App<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let modules: Vec<&str> = self.registry.modules().map(|m| m.name()).collect();
        f.debug_struct("App")
            .field("store", &self.store)
            .field("secret", &self.secret)
            .field("modules", &modules)
            .field("committed", &self.committed)
            .finish()
    }
}

impl<S: WriteStore> App<S> {
    /// An app over `store` with the built-in modules only, for tests and tools. A server
    /// builds its registry with [`plugins::registry`](super::plugins::registry) and uses
    /// [`App::with_registry`], so plugin names are checked against stored schemas.
    pub fn new(store: S, secret: Secret) -> Self {
        let registry = Registry::new(vec![], &[]).expect("the built-in modules register");
        Self::with_registry(store, secret, registry)
    }

    /// An app over `store` with the modules of `registry` (see
    /// [`plugins::registry`](super::plugins::registry)).
    pub fn with_registry(store: S, secret: Secret, registry: Registry) -> Self {
        Self {
            store,
            secret,
            registry,
            committed: broadcast::channel(PUBLISH_CAPACITY).0,
            closing: watch::channel(false).0,
            public_url: None,
        }
    }

    /// The registered modules.
    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// This app with the server's public base URL, which page links start with.
    pub fn with_public_url(mut self, url: Option<super::prime::PublicUrl>) -> Self {
        self.public_url = url;
        self
    }

    /// The server's public base URL, without a trailing slash; `None` when not set.
    pub fn public_url(&self) -> Option<&str> {
        self.public_url
            .as_ref()
            .map(super::prime::PublicUrl::as_str)
    }

    /// The store.
    pub fn store(&self) -> &S {
        &self.store
    }

    /// The secret claim ids derive from.
    pub fn secret(&self) -> &Secret {
        &self.secret
    }

    /// Committed writes that appended events, from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<Committed> {
        self.committed.subscribe()
    }

    /// Whether the server is stopping, for answers that would otherwise stay open.
    pub fn closing(&self) -> watch::Receiver<bool> {
        self.closing.subscribe()
    }

    /// Tells the answers that stay open that the server is stopping.
    pub fn close(&self) {
        self.closing.send_replace(true);
    }

    /// Runs one write: authorize, look up the receipt, read, decide, write, store the
    /// receipt, commit, retrying while the store asks to. A claim the write issued is
    /// returned under [`CLAIM_KEY`], on replays too, recomputed from the secret; a replay
    /// whose claim the secret no longer derives is [`Rejection::ClaimLost`]. Writes that
    /// appended events are published to subscribers.
    pub async fn write(
        &self,
        request: &WriteRequest,
        logic: &dyn WriteLogic,
    ) -> Result<Outcome, StoreError> {
        let claim_id = self.secret.claim_id(&request.write_id);
        let guard = Guard {
            inner: logic,
            claim_hash: claim_hash(&claim_id),
        };
        Ok(
            match execute_with_retry(&self.store, request, &guard).await? {
                Outcome::Applied {
                    status,
                    mut response,
                    claim_hash,
                    events,
                } => {
                    // Published first: the write is committed whatever follows.
                    if !events.is_empty() {
                        // No subscriber is not an error.
                        let _ = self.committed.send(Committed {
                            write_id: request.write_id.clone(),
                            events: events.clone(),
                        });
                    }
                    // The guard refused claims on non-object responses before the
                    // commit, so this cannot fail here.
                    if claim_hash.is_some() {
                        insert_claim(&mut response, &claim_id)?;
                    }
                    Outcome::Applied {
                        status,
                        response,
                        claim_hash,
                        events,
                    }
                }
                Outcome::Replayed(mut receipt) => match &receipt.claim_hash {
                    None => Outcome::Replayed(receipt),
                    Some(stored) if *stored == guard.claim_hash => {
                        insert_claim(&mut receipt.response, &claim_id)?;
                        Outcome::Replayed(receipt)
                    }
                    Some(_) => Outcome::Rejected(Rejection::ClaimLost),
                },
                other => other,
            },
        )
    }

    /// What `logic` would answer `request` now, written and rolled back in one
    /// transaction, retrying while the store asks to. No receipt is read or kept, and
    /// nothing is published. The logic must not issue a claim.
    pub async fn check(
        &self,
        request: &WriteRequest,
        logic: &dyn WriteLogic,
    ) -> Result<Outcome, StoreError> {
        check_with_retry(&self.store, request, logic).await
    }
}

fn insert_claim(response: &mut Value, claim_id: &str) -> Result<(), StoreError> {
    response
        .as_object_mut()
        .ok_or_else(|| StoreError::Internal("a claim needs an object response".into()))?
        .insert(CLAIM_KEY.to_owned(), Value::from(claim_id));
    Ok(())
}

/// Refuses, as an internal error that rolls the write back, a decision whose claim the
/// secret did not derive for this write, or that stores a claim id or cannot carry one.
struct Guard<'a> {
    inner: &'a dyn WriteLogic,
    claim_hash: Vec<u8>,
}

impl WriteLogic for Guard<'_> {
    fn plan_reads(&self, base: &Base, request: &WriteRequest) -> ReadPlan {
        self.inner.plan_reads(base, request)
    }

    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        let decision = self.inner.decide(snapshot, request)?;
        let bug = match &decision.claim_hash {
            _ if decision.response.get(CLAIM_KEY).is_some() => "the response holds a claim id",
            Some(hash) if *hash != self.claim_hash => "the claim was not derived for this write",
            Some(_) if !decision.response.is_object() => "a claim needs an object response",
            Some(_) if decision.changes.is_empty() => "a claim needs a change",
            _ => return Ok(decision),
        };
        // The store turns a non-error status into an internal error and rolls back.
        Err(Reject {
            status: 500,
            code: "internal".into(),
            detail: json!({ "message": bug }),
        })
    }
}
