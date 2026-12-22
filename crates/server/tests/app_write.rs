use cardplan_server::app::secret::{Secret, claim_hash};
use cardplan_server::app::write::{
    App, Committed, Incoming, WriteIdMissing, prepare, request_hash,
};
use cardplan_server::store::{
    AdminStore, Base, Change, Decision, EventRow, Identity, Outcome, ReadPlan, ReadStore, Reads,
    Reject, Rejection, Route, Snapshot, SqliteStore, StoreError, WriteLogic, WriteRequest,
};
use serde_json::{Value, json};
use sqlx::Row;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::broadcast::error::TryRecvError;

fn temp_db() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "cardplan-app-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("db.sqlite")
}

async fn open(path: &Path) -> SqliteStore {
    SqliteStore::open(path, Duration::from_secs(5))
        .await
        .unwrap()
}

/// Project `demo` with plan 1, owner token 1, session token 2 bound to plan 1, and card A1.
async fn seeded() -> (SqliteStore, PathBuf) {
    let path = temp_db();
    let store = open(&path).await;
    store.migrate().await.unwrap();
    for sql in [
        "INSERT INTO project (id, slug, name, created_at) VALUES (1, 'demo', 'Demo', 't')",
        "INSERT INTO plan (id, project_id, slug, title, workflow_id, created_at, updated_at)
           VALUES (1, 1, 'p1', 'P1', 2, 't', 't')",
        "INSERT INTO token (id, actor, hash, scope, created_at) VALUES
           (1, 'owner', x'01', 'owner', 't'), (2, 'sess', x'02', 'session', 't')",
        "INSERT INTO token_scope (token_id, project_id, plan_id) VALUES (2, 1, 1)",
        r#"INSERT INTO card (id, title, fields) VALUES (1, 'Card A1', '{
             "code": {"_v": 1, "value": "A1"}, "plan": {"_v": 1, "project_id": 1, "plan_id": 1, "lane": "1", "phase": null},
             "type": {"_v": 1, "name": "code"},
             "workflow": {"_v": 1, "state": "todo"},
             "lifecycle": {"_v": 1, "archived_at": null, "merged_into": null},
             "links": {"_v": 1, "items": []},
             "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}')"#,
    ] {
        sqlx::query(sql).execute(store.pool()).await.unwrap();
    }
    (store, path)
}

fn secret(value: &str) -> Secret {
    Secret::new(value.repeat(16)).unwrap()
}

/// A status-like write to card A1 by token `token`, body `{"to": state}`.
fn write(write_id: &str, token: i64, state: &str) -> WriteRequest {
    let body = json!({ "to": state }).to_string().into_bytes();
    prepare(Incoming {
        write_id: Some(write_id),
        identity: Identity {
            token_id: Some(token),
            via: "cli".into(),
            actor: "someone".into(),
        },
        route: Route {
            project: Some("demo".into()),
            card: Some("A1".into()),
            plan: None,
            inbox: None,
            reservation: None,
        },
        method: "POST",
        path_and_query: "/api/v1/cards/demo/A1/status",
        body,
    })
    .unwrap()
}

/// Moves card A1 to the requested state. It issues a claim when the state is `doing`,
/// with the hash `claim` gives for the write id.
type ClaimFn = dyn Fn(&str) -> Vec<u8> + Send + Sync;

struct Move {
    claim: Box<ClaimFn>,
    calls: AtomicUsize,
}

impl Move {
    fn new(secret: &Secret) -> Self {
        let secret = secret.clone();
        Self::with(move |write_id| claim_hash(&secret.claim_id(write_id)))
    }

    fn with(claim: impl Fn(&str) -> Vec<u8> + Send + Sync + 'static) -> Self {
        Self {
            claim: Box::new(claim),
            calls: AtomicUsize::new(0),
        }
    }
}

impl WriteLogic for Move {
    fn plan_reads(&self, _: &Base, _: &WriteRequest) -> ReadPlan {
        ReadPlan::default()
    }

    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let card = snapshot.base.card.as_ref().unwrap();
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        let to = body["to"].as_str().unwrap();
        if card.state == to {
            return Ok(Decision {
                changes: vec![],
                status: 200,
                response: json!({ "versions": {} }),
                claim_hash: None,
            });
        }
        let mut fields = card.fields.clone();
        let version = fields["workflow"]["_v"].as_i64().unwrap() + 1;
        fields["workflow"] = json!({ "_v": version, "state": to });
        Ok(Decision {
            changes: vec![
                Change::UpdateCard {
                    id: card.id,
                    title: None,
                    fields,
                    indexed: vec![],
                },
                Change::Event(EventRow {
                    kind: "status".into(),
                    project_id: Some(1),
                    plan_id: Some(1),
                    from_state: Some(card.state.clone()),
                    to_state: Some(to.into()),
                    ..EventRow::default()
                }),
            ],
            status: 200,
            response: json!({ "versions": { "workflow": version } }),
            claim_hash: (to == "doing").then(|| (self.claim)(&request.write_id)),
        })
    }
}

async fn receipt_claim(store: &SqliteStore, write_id: &str) -> Option<Vec<u8>> {
    sqlx::query("SELECT claim_hash FROM write_receipt WHERE write_id = ?1")
        .bind(write_id)
        .fetch_one(store.pool())
        .await
        .unwrap()
        .get(0)
}

async fn count(store: &SqliteStore, table: &str) -> i64 {
    sqlx::query(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(store.pool())
        .await
        .unwrap()
        .get(0)
}

fn response(out: Outcome) -> Value {
    match out {
        Outcome::Applied { response, .. } => response,
        Outcome::Replayed(r) => r.response,
        other => panic!("not a success: {other:?}"),
    }
}

async fn state(store: &SqliteStore) -> String {
    store
        .read()
        .await
        .unwrap()
        .card("demo", "A1")
        .await
        .unwrap()
        .unwrap()
        .state
}

#[test]
fn the_request_hash_joins_method_path_and_body_with_newlines() {
    use sha2::{Digest, Sha256};
    let hash = request_hash("POST", "/api/v1/x?check=1", b"{}");
    assert_eq!(
        hash,
        Sha256::digest(b"POST\n/api/v1/x?check=1\n{}").to_vec()
    );
    for other in [
        request_hash("PATCH", "/api/v1/x?check=1", b"{}"),
        request_hash("POST", "/api/v1/x", b"{}"),
        request_hash("POST", "/api/v1/x?check=1", b"{ }"),
    ] {
        assert_ne!(hash, other);
    }
}

#[test]
fn a_write_needs_a_write_id() {
    let incoming = |write_id| Incoming {
        write_id,
        identity: Identity {
            token_id: Some(1),
            via: "cli".into(),
            actor: "me".into(),
        },
        route: Route::default(),
        method: "POST",
        path_and_query: "/api/v1/tokens",
        body: b"{}".to_vec(),
    };
    for missing in [None, Some(""), Some("  ")] {
        assert_eq!(prepare(incoming(missing)), Err(WriteIdMissing));
    }
    let request = prepare(incoming(Some("w1"))).unwrap();
    assert_eq!(request.write_id, "w1");
    assert_eq!(request.body, b"{}");
    assert_eq!(
        request.request_hash,
        request_hash("POST", "/api/v1/tokens", b"{}")
    );
}

#[tokio::test]
async fn a_replay_returns_the_stored_response_after_later_writes() {
    let (store, _) = seeded().await;
    let app = App::new(store.clone(), secret("s1"));
    let logic = Move::new(app.secret());
    let first = response(app.write(&write("w1", 1, "doing"), &logic).await.unwrap());
    response(app.write(&write("w2", 1, "review"), &logic).await.unwrap());
    assert_eq!(state(&store).await, "review");

    let again = app.write(&write("w1", 1, "doing"), &logic).await.unwrap();
    assert!(matches!(again, Outcome::Replayed(_)), "{again:?}");
    assert_eq!(response(again), first);
    assert_eq!(state(&store).await, "review");
    assert_eq!(logic.calls.load(Ordering::SeqCst), 2);
    assert_eq!(count(&store, "event").await, 2);
}

#[tokio::test]
async fn a_replay_without_later_writes_returns_the_same_response() {
    let (store, _) = seeded().await;
    let app = App::new(store.clone(), secret("s1"));
    let logic = Move::new(app.secret());
    let first = app.write(&write("w1", 1, "review"), &logic).await.unwrap();
    let again = app.write(&write("w1", 1, "review"), &logic).await.unwrap();
    assert!(matches!(again, Outcome::Replayed(_)), "{again:?}");
    assert_eq!(response(again), response(first));
    assert_eq!(count(&store, "event").await, 1);
}

#[tokio::test]
async fn a_write_id_sent_with_another_request_is_reused() {
    let (store, _) = seeded().await;
    let app = App::new(store.clone(), secret("s1"));
    let logic = Move::new(app.secret());
    app.write(&write("w1", 1, "doing"), &logic).await.unwrap();
    for other in [write("w1", 1, "review"), write("w1", 2, "doing")] {
        let out = app.write(&other, &logic).await.unwrap();
        assert_eq!(out, Outcome::Rejected(Rejection::WriteIdReused));
    }
    assert_eq!(state(&store).await, "doing");
}

#[tokio::test]
async fn a_new_claim_is_returned_and_replayed_from_the_secret() {
    let (store, _) = seeded().await;
    let app = App::new(store.clone(), secret("s1"));
    let logic = Move::new(app.secret());
    let claim = app.secret().claim_id("w1");

    let out = app.write(&write("w1", 1, "doing"), &logic).await.unwrap();
    let applied = response(out);
    assert_eq!(applied["claimId"], claim.as_str());
    assert_eq!(receipt_claim(&store, "w1").await, Some(claim_hash(&claim)));
    let stored: String = sqlx::query("SELECT response FROM write_receipt WHERE write_id = 'w1'")
        .fetch_one(store.pool())
        .await
        .unwrap()
        .get(0);
    assert!(!stored.contains(&claim), "the receipt holds the claim id");

    let replayed = response(app.write(&write("w1", 1, "doing"), &logic).await.unwrap());
    assert_eq!(replayed, applied);

    // A write that issues no claim keeps the receipt's claim hash empty.
    let out = response(app.write(&write("w2", 1, "review"), &logic).await.unwrap());
    assert_eq!(out.get("claimId"), None);
    assert_eq!(receipt_claim(&store, "w2").await, None);
    let out = response(app.write(&write("w2", 1, "review"), &logic).await.unwrap());
    assert_eq!(out.get("claimId"), None);
}

#[tokio::test]
async fn debug_output_of_an_outcome_never_holds_the_claim() {
    let (store, _) = seeded().await;
    let app = App::new(store.clone(), secret("s1"));
    let logic = Move::new(app.secret());
    let claim = app.secret().claim_id("w1");
    let applied = app.write(&write("w1", 1, "doing"), &logic).await.unwrap();
    let replayed = app.write(&write("w1", 1, "doing"), &logic).await.unwrap();
    assert!(matches!(applied, Outcome::Applied { .. }));
    assert!(matches!(replayed, Outcome::Replayed(_)));
    for out in [applied, replayed] {
        for shown in [format!("{out:?}"), format!("{out:#?}")] {
            assert!(!shown.contains(&claim), "{shown}");
            assert!(shown.contains("<redacted>"), "{shown}");
            assert!(shown.contains("workflow"), "the rest still shows: {shown}");
        }
        assert_eq!(response(out)["claimId"], claim.as_str());
    }
}

#[tokio::test]
async fn a_replay_after_a_restart_returns_the_claim() {
    let (store, path) = seeded().await;
    let app = App::new(store.clone(), secret("s1"));
    let logic = Move::new(app.secret());
    let first = response(app.write(&write("w1", 1, "doing"), &logic).await.unwrap());
    drop(app);
    store.pool().close().await;

    let store = open(&path).await;
    let app = App::new(store.clone(), secret("s1"));
    let again = app.write(&write("w1", 1, "doing"), &logic).await.unwrap();
    assert!(matches!(again, Outcome::Replayed(_)), "{again:?}");
    assert_eq!(response(again), first);
    assert_eq!(logic.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_replay_after_the_secret_changed_loses_only_the_claim() {
    let (store, _) = seeded().await;
    let app = App::new(store.clone(), secret("s1"));
    let logic = Move::new(app.secret());
    app.write(&write("w1", 1, "doing"), &logic).await.unwrap();
    let plain = response(app.write(&write("w2", 1, "review"), &logic).await.unwrap());

    let app = App::new(store.clone(), secret("s2"));
    let out = app.write(&write("w1", 1, "doing"), &logic).await.unwrap();
    assert_eq!(out, Outcome::Rejected(Rejection::ClaimLost));
    let out = app.write(&write("w2", 1, "review"), &logic).await.unwrap();
    assert_eq!(response(out), plain);
}

#[tokio::test]
async fn a_revoked_token_cannot_replay() {
    let (store, _) = seeded().await;
    let app = App::new(store.clone(), secret("s1"));
    let logic = Move::new(app.secret());
    app.write(&write("w1", 2, "doing"), &logic).await.unwrap();
    sqlx::query("UPDATE token SET revoked_at = '2000-01-01T00:00:00.000Z' WHERE id = 2")
        .execute(store.pool())
        .await
        .unwrap();
    let out = app.write(&write("w1", 2, "doing"), &logic).await.unwrap();
    assert_eq!(out, Outcome::Rejected(Rejection::TokenInvalid));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_sends_of_one_write_id_apply_once() {
    let (store, _) = seeded().await;
    let app = Arc::new(App::new(store.clone(), secret("s1")));
    let logic = Arc::new(Move::new(app.secret()));
    let tasks: Vec<_> = (0..4)
        .map(|_| {
            let (app, logic) = (app.clone(), logic.clone());
            tokio::spawn(async move { app.write(&write("w1", 2, "doing"), &*logic).await })
        })
        .collect();
    let mut applied = 0;
    let mut responses = Vec::new();
    for task in tasks {
        let out = task.await.unwrap().unwrap();
        if matches!(out, Outcome::Applied { .. }) {
            applied += 1;
        }
        responses.push(response(out));
    }
    assert_eq!(applied, 1);
    assert!(responses.windows(2).all(|w| w[0] == w[1]), "{responses:?}");
    assert_eq!(
        responses[0]["claimId"],
        app.secret().claim_id("w1").as_str()
    );
    assert_eq!(logic.calls.load(Ordering::SeqCst), 1);
    assert_eq!(count(&store, "event").await, 1);
}

#[tokio::test]
async fn only_writes_that_append_events_are_published() {
    let (store, _) = seeded().await;
    let app = App::new(store.clone(), secret("s1"));
    let logic = Move::new(app.secret());
    let mut rx = app.subscribe();

    app.write(&write("w1", 1, "doing"), &logic).await.unwrap();
    assert_eq!(
        rx.try_recv().unwrap(),
        Committed {
            write_id: "w1".into(),
            events: vec![1],
        }
    );
    // A replay, a write without changes and a refusal publish nothing.
    app.write(&write("w1", 1, "doing"), &logic).await.unwrap();
    app.write(&write("w2", 1, "doing"), &logic).await.unwrap();
    app.write(&write("w1", 1, "review"), &logic).await.unwrap();
    assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
}

#[tokio::test]
async fn a_claim_the_secret_did_not_derive_is_internal_and_rolled_back() {
    let (store, _) = seeded().await;
    let app = App::new(store.clone(), secret("s1"));
    let logic = Move::with(|_| vec![0; 32]);
    let out = app.write(&write("w1", 1, "doing"), &logic).await;
    assert!(matches!(out, Err(StoreError::Internal(_))), "{out:?}");
    assert_eq!(state(&store).await, "todo");
    assert_eq!(count(&store, "write_receipt").await, 0);
}

#[tokio::test]
async fn a_misplaced_claim_is_internal_and_rolled_back() {
    let (store, _) = seeded().await;
    let app = App::new(store.clone(), secret("s1"));
    let derived = {
        let secret = app.secret().clone();
        move |write_id: &str| claim_hash(&secret.claim_id(write_id))
    };
    type Case = dyn Fn(&Snapshot, &WriteRequest) -> Decision + Send + Sync;
    let cases: Vec<Box<Case>> = vec![
        Box::new(|s, r| {
            let mut d = Move::with(|_| vec![]).decide(s, r).unwrap();
            d.claim_hash = None;
            d.response["claimId"] = json!("leak");
            d
        }),
        Box::new({
            let derived = derived.clone();
            move |s, r| {
                let mut d = Move::with(derived.clone()).decide(s, r).unwrap();
                d.response = json!([]);
                d
            }
        }),
        Box::new(move |_, r| Decision {
            changes: vec![],
            status: 200,
            response: json!({}),
            claim_hash: Some(derived(&r.write_id)),
        }),
    ];
    for (n, case) in cases.into_iter().enumerate() {
        struct Wrap<F>(F);
        impl<F: Fn(&Snapshot, &WriteRequest) -> Decision + Send + Sync> WriteLogic for Wrap<F> {
            fn plan_reads(&self, _: &Base, _: &WriteRequest) -> ReadPlan {
                ReadPlan::default()
            }
            fn decide(&self, s: &Snapshot, r: &WriteRequest) -> Result<Decision, Reject> {
                Ok((self.0)(s, r))
            }
        }
        let out = app
            .write(&write(&format!("w{n}"), 1, "doing"), &Wrap(case))
            .await;
        assert!(
            matches!(out, Err(StoreError::Internal(_))),
            "case {n}: {out:?}"
        );
        assert_eq!(state(&store).await, "todo");
        assert_eq!(count(&store, "write_receipt").await, 0);
    }
}

#[test]
fn rejections_map_to_their_status_and_code() {
    use cardplan_server::store::Constraint;
    for (rejection, status, code) in [
        (Rejection::TokenInvalid, 401, "token_invalid"),
        (Rejection::OutOfScope, 403, "out_of_scope"),
        (Rejection::NotFound, 404, "not_found"),
        (Rejection::WriteIdReused, 422, "write_id_reused"),
        (Rejection::ClaimLost, 409, "claim_lost"),
        (
            Rejection::Conflict(Constraint::CardCodeTaken),
            409,
            "conflict",
        ),
    ] {
        assert_eq!((rejection.status(), rejection.code()), (status, code));
    }
    assert_eq!(WriteIdMissing::CODE, "write_id_missing");
    assert_eq!(
        Rejection::Conflict(Constraint::CardCodeTaken).detail(),
        json!({"constraint": "card_code_taken"})
    );
    assert_eq!(Rejection::ClaimLost.detail(), Value::Null);
}
