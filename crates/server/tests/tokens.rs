use cardplan_server::app::secret::Secret;
use cardplan_server::app::token::{self, Caller, ReadScope};
use cardplan_server::app::write::App;
use cardplan_server::store::{
    AdminStore, Change, Constraint, Decision, Outcome, ReadPlan, Reads, Rejection, Route, Scope,
    Snapshot, SqliteStore, Target, WriteLogic, WriteRequest, WriteStore,
};
use serde_json::{Value, json};
use sqlx::Row;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// The write path over `store`.
fn app(store: &SqliteStore) -> App<SqliteStore> {
    App::new(store.clone(), Secret::new("test".repeat(8)).unwrap())
}

fn temp_db() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "cardplan-tokens-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("db.sqlite")
}

/// Projects `demo` (plans p1, p2) and `other` (plan p3), and a bootstrapped owner.
async fn seeded() -> (SqliteStore, Caller, String) {
    let store = SqliteStore::open(&temp_db(), Duration::from_secs(5))
        .await
        .unwrap();
    store.migrate().await.unwrap();
    for sql in [
        "INSERT INTO project (id, slug, name, created_at) VALUES (1, 'demo', 'Demo', 't'),
           (2, 'other', 'Other', 't')",
        "INSERT INTO plan (id, project_id, slug, title, workflow_id, created_at, updated_at)
           VALUES (1, 1, 'p1', 'P1', 2, 't', 't'), (2, 1, 'p2', 'P2', 2, 't', 't'),
                  (3, 2, 'p3', 'P3', 2, 't', 't')",
    ] {
        sqlx::query(sql).execute(store.pool()).await.unwrap();
    }
    let issued = token::bootstrap(&store, "owner").await.unwrap();
    let owner = token::authenticate(&store.read().await.unwrap(), &issued.token)
        .await
        .unwrap()
        .unwrap();
    (store, owner, issued.token)
}

fn req(caller: &Caller, write_id: &str, body: Value) -> WriteRequest {
    WriteRequest {
        write_id: write_id.into(),
        identity: caller.identity("cli"),
        route: Route::default(),
        request_hash: write_id.as_bytes().to_vec(),
        body: body.to_string().into_bytes(),
    }
}

fn session_body(plans: &[&str]) -> Value {
    json!({"actor": "env-demo", "scope": "session", "plans": plans})
}

async fn issue_session(store: &SqliteStore, owner: &Caller, id: &str, plans: &[&str]) -> Value {
    match token::issue(&app(store), &req(owner, id, session_body(plans)))
        .await
        .unwrap()
    {
        Outcome::Applied { response, .. } => response,
        other => panic!("{other:?}"),
    }
}

async fn session(store: &SqliteStore, response: &Value) -> Caller {
    let secret = response["token"].as_str().unwrap();
    token::authenticate(&store.read().await.unwrap(), secret)
        .await
        .unwrap()
        .unwrap()
}

fn rejected_with(out: Outcome, status: u16, code: &str) -> Value {
    match out {
        Outcome::Rejected(Rejection::Logic(r)) if r.status == status && r.code == code => r.detail,
        other => panic!("want {status} {code}, got {other:?}"),
    }
}

fn target(project: &str, plan: Option<&str>) -> Target {
    Target {
        project: project.into(),
        plan: plan.map(Into::into),
    }
}

async fn count(store: &SqliteStore, table: &str) -> i64 {
    sqlx::query(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(store.pool())
        .await
        .unwrap()
        .get(0)
}

#[tokio::test]
async fn bootstrap_gives_an_owner_token_shown_once() {
    let (store, owner, secret) = seeded().await;
    assert_eq!(owner.scope, Scope::Owner);
    assert_eq!(owner.actor, "owner");
    assert!(owner.targets.is_empty());
    let stored: Vec<u8> = sqlx::query("SELECT hash FROM token WHERE id = ?1")
        .bind(owner.token_id)
        .fetch_one(store.pool())
        .await
        .unwrap()
        .get(0);
    assert_eq!(stored, token::hash(&secret));
    assert_eq!(stored.len(), 32);
    // A second bootstrap gives another, different owner token.
    let again = token::bootstrap(&store, " owner ").await.unwrap();
    assert_ne!(again.token, secret);
    assert_ne!(again.id, owner.token_id);
    assert!(!format!("{again:?}").contains(&again.token));
    for bad in [
        "",
        "  ",
        "a\nb",
        "a\u{1b}[0m",
        "ci\u{202e}x",
        "a\u{200b}b",
        "a\u{2028}b",
        "a\u{e0041}b",
        "own\u{fe0f}er",
        "\u{3164}",
        "a\u{3000}b",
        "\u{a0}bob",
        "a\u{301}",
        "\u{200d}",
        &"x".repeat(token::MAX_ACTOR_CHARS + 1),
    ] {
        assert!(token::bootstrap(&store, bad).await.is_err());
    }
    let actors: Vec<String> = sqlx::query("SELECT actor FROM token ORDER BY id")
        .fetch_all(store.pool())
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(actors, ["owner", "owner"]);
    for good in ["筆電", "env-demo", "雲端 session 1", "Ünïcode_ok", "देव"] {
        let issued = token::bootstrap(&store, good).await.unwrap();
        let caller = token::authenticate(&store.read().await.unwrap(), &issued.token)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(caller.actor, good);
    }
}

#[tokio::test]
async fn unknown_or_malformed_secrets_do_not_authenticate() {
    let (store, _, secret) = seeded().await;
    for bad in ["", "nope", &format!("{secret}x"), &secret[1..]] {
        assert_eq!(
            token::authenticate(&store.read().await.unwrap(), bad)
                .await
                .unwrap(),
            None
        );
    }
}

#[tokio::test]
async fn owner_issues_a_session_token_and_replay_hides_the_secret() {
    let (store, owner, _) = seeded().await;
    let body = json!({
        "actor": "env-demo", "scope": "session", "plans": ["demo/p1", "other/*"],
        "ttl_seconds": 3600
    });
    let first = token::issue(&app(&store), &req(&owner, "w1", body.clone()))
        .await
        .unwrap();
    let Outcome::Applied {
        status, response, ..
    } = first
    else {
        panic!("{first:?}")
    };
    assert_eq!(status, 201);
    let secret = response["token"].as_str().unwrap().to_owned();
    assert!(secret.starts_with(token::PREFIX), "{secret}");
    assert_eq!(response["scope"], "session");
    assert_eq!(response["actor"], "env-demo");
    assert_eq!(response["plans"], json!(["demo/p1", "other/*"]));
    let id = response["id"].as_i64().unwrap();

    let caller = token::authenticate(&store.read().await.unwrap(), &secret)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(caller.token_id, id);
    assert_eq!(caller.scope, Scope::Session);
    assert_eq!(
        caller.targets,
        [target("demo", Some("p1")), target("other", None)]
    );
    assert_eq!(
        caller.read_scope("demo"),
        Some(ReadScope::Plans(vec!["p1".into()]))
    );
    assert_eq!(caller.read_scope("other"), Some(ReadScope::All));
    assert_eq!(caller.read_scope("third"), None);

    let rows = token::list(&store.read().await.unwrap(), &owner)
        .await
        .unwrap()
        .unwrap();
    let row = rows.iter().find(|r| r.id == id).unwrap();
    let created = &row.created_at;
    assert_eq!(
        row.expires_at.as_deref(),
        token::add_seconds(created, 3600).as_deref()
    );
    assert_eq!(response["expires_at"], json!(row.expires_at));

    // The same write again returns the stored response, which never held the secret.
    let replay = token::issue(&app(&store), &req(&owner, "w1", body))
        .await
        .unwrap();
    let Outcome::Replayed(receipt) = replay else {
        panic!("{replay:?}")
    };
    assert_eq!(receipt.response["id"], id);
    assert_eq!(receipt.response.get("token"), None);
    assert_eq!(count(&store, "token").await, 2);
}

#[tokio::test]
async fn secrets_and_hashes_are_never_recorded() {
    let (store, owner, owner_secret) = seeded().await;
    let issued = issue_session(&store, &owner, "w1", &["demo/p1"]).await;
    let id = issued["id"].as_i64().unwrap();
    let secret = issued["token"].as_str().unwrap();
    token::bind(
        &app(&store),
        &req(&owner, "w2", json!({"plans": ["demo/p2"]})),
        id,
    )
    .await
    .unwrap();
    token::revoke(&app(&store), &req(&owner, "w3", json!({})), id)
        .await
        .unwrap();
    let dump: Vec<String> = sqlx::query(
        "SELECT coalesce(payload, '') || coalesce(note, '') || write_id FROM event
         UNION ALL SELECT response || write_id FROM write_receipt",
    )
    .fetch_all(store.pool())
    .await
    .unwrap()
    .iter()
    .map(|r| r.get(0))
    .collect();
    assert_eq!(dump.len(), 6, "three events and three receipts");
    let hex = |b: Vec<u8>| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    for needle in [
        secret.to_owned(),
        owner_secret.clone(),
        hex(token::hash(secret)),
        hex(token::hash(&owner_secret)),
    ] {
        assert!(dump.iter().all(|d| !d.contains(&needle)), "{needle}");
    }
    let stored: Vec<u8> = sqlx::query("SELECT hash FROM token WHERE id = ?1")
        .bind(id)
        .fetch_one(store.pool())
        .await
        .unwrap()
        .get(0);
    assert_eq!(stored, token::hash(secret));
}

#[tokio::test]
async fn token_writes_record_token_events() {
    let (store, owner, _) = seeded().await;
    let issued = issue_session(&store, &owner, "w1", &["demo/p1"]).await;
    let id = issued["id"].as_i64().unwrap();
    token::bind(
        &app(&store),
        &req(&owner, "w2", json!({"plans": ["demo/p2"]})),
        id,
    )
    .await
    .unwrap();
    token::revoke(&app(&store), &req(&owner, "w3", json!({})), id)
        .await
        .unwrap();
    let events: Vec<(String, String, String, Option<i64>)> =
        sqlx::query("SELECT kind, payload, actor, token_id FROM event ORDER BY id")
            .fetch_all(store.pool())
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
            .collect();
    let payloads: Vec<Value> = events
        .iter()
        .map(|e| serde_json::from_str(&e.1).unwrap())
        .collect();
    assert!(
        events
            .iter()
            .all(|e| e.0 == "token" && e.2 == "owner" && e.3 == Some(owner.token_id))
    );
    assert_eq!(
        payloads,
        [
            json!({"op": "issue", "token_id": id, "actor": "env-demo", "scope": "session",
                   "plans": ["demo/p1"], "expires_at": null}),
            json!({"op": "bind", "token_id": id, "plans": ["demo/p2"]}),
            json!({"op": "revoke", "token_id": id}),
        ]
    );
}

#[tokio::test]
async fn only_owners_manage_tokens() {
    let (store, owner, _) = seeded().await;
    let issued = issue_session(&store, &owner, "w1", &["demo/*"]).await;
    let sess = session(&store, &issued).await;
    let id = sess.token_id;
    for out in [
        token::issue(&app(&store), &req(&sess, "s1", session_body(&["demo/p1"]))).await,
        token::bind(
            &app(&store),
            &req(&sess, "s2", json!({"plans": ["demo/p2"]})),
            id,
        )
        .await,
        token::revoke(&app(&store), &req(&sess, "s3", json!({})), owner.token_id).await,
    ] {
        rejected_with(out.unwrap(), 403, "out_of_scope");
    }
    assert_eq!(
        token::list(&store.read().await.unwrap(), &sess)
            .await
            .unwrap(),
        Err(Rejection::OutOfScope)
    );
    assert_eq!(count(&store, "token").await, 2);
    assert_eq!(count(&store, "token_scope").await, 1);
    assert!(
        token::authenticate(
            &store.read().await.unwrap(),
            issued["token"].as_str().unwrap()
        )
        .await
        .unwrap()
        .is_some()
    );
}

#[tokio::test]
async fn issue_validates_its_body() {
    let (store, owner, _) = seeded().await;
    let cases = [
        (json!([]), ""),
        (json!({"scope": "session", "plans": ["demo/*"]}), "/actor"),
        (
            json!({"actor": "a", "scope": "session", "plans": ["demo/*"], "ttl": 60}),
            "/ttl",
        ),
        (
            json!({"actor": "a", "scope": "session", "plans": ["demo/*"], "a/b": 1}),
            "/a~1b",
        ),
        (
            json!({"actor": " ", "scope": "session", "plans": ["demo/*"]}),
            "/actor",
        ),
        (
            json!({"actor": "a", "scope": "admin", "plans": ["demo/*"]}),
            "/scope",
        ),
        (json!({"actor": "a", "scope": "session"}), "/plans"),
        (
            json!({"actor": "a", "scope": "session", "plans": []}),
            "/plans",
        ),
        (
            json!({"actor": "a", "scope": "owner", "plans": ["demo/*"]}),
            "/plans",
        ),
        (
            json!({"actor": "a", "scope": "session", "plans": ["demo"]}),
            "/plans/0",
        ),
        (
            json!({"actor": "a", "scope": "session", "plans": ["demo/*", "/p1"]}),
            "/plans/1",
        ),
        (
            json!({"actor": "a", "scope": "session", "plans": ["demo/a/b"]}),
            "/plans/0",
        ),
        (
            json!({"actor": "a", "scope": "session", "plans": [3]}),
            "/plans/0",
        ),
        (
            json!({"actor": "a", "scope": "session", "plans": ["nope/*"]}),
            "/plans/0",
        ),
        (
            json!({"actor": "a", "scope": "session", "plans": ["demo/p3"]}),
            "/plans/0",
        ),
        (
            json!({"actor": "a", "scope": "session", "plans": ["demo/*"], "ttl_seconds": 0}),
            "/ttl_seconds",
        ),
        (
            json!({"actor": "a", "scope": "session", "plans": ["demo/*"], "ttl_seconds": -5}),
            "/ttl_seconds",
        ),
        (
            json!({"actor": "a", "scope": "session", "plans": ["demo/*"], "ttl_seconds": 1.5}),
            "/ttl_seconds",
        ),
        (
            json!({"actor": "a", "scope": "session", "plans": ["demo/*"], "ttl_seconds": 1_000_000_000_000_i64}),
            "/ttl_seconds",
        ),
    ];
    for (n, (body, path)) in cases.into_iter().enumerate() {
        let out = token::issue(&app(&store), &req(&owner, &format!("w{n}"), body.clone()))
            .await
            .unwrap();
        let detail = rejected_with(out, 422, "field_invalid");
        assert_eq!(detail["path"], path, "{body}");
    }
    let mut raw = req(&owner, "raw", json!({}));
    raw.body = b"not json".to_vec();
    rejected_with(
        token::issue(&app(&store), &raw).await.unwrap(),
        422,
        "field_invalid",
    );
    assert_eq!(count(&store, "token").await, 1);
    assert_eq!(count(&store, "write_receipt").await, 0);
}

#[tokio::test]
async fn the_longest_lifetime_is_accepted() {
    let (store, owner, _) = seeded().await;
    let body = json!({"actor": "a", "scope": "session", "plans": ["demo/*"],
                      "ttl_seconds": token::MAX_TTL_SECONDS});
    let out = token::issue(&app(&store), &req(&owner, "w1", body))
        .await
        .unwrap();
    assert!(
        matches!(out, Outcome::Applied { status: 201, .. }),
        "{out:?}"
    );
}

#[tokio::test]
async fn owner_tokens_can_be_issued_without_bindings() {
    let (store, owner, _) = seeded().await;
    let out = token::issue(
        &app(&store),
        &req(&owner, "w1", json!({"actor": "laptop", "scope": "owner"})),
    )
    .await
    .unwrap();
    let Outcome::Applied { response, .. } = out else {
        panic!("{out:?}")
    };
    let caller = session(&store, &response).await;
    assert_eq!(
        (caller.scope, caller.actor.as_str()),
        (Scope::Owner, "laptop")
    );
    assert_eq!(caller.read_scope("demo"), Some(ReadScope::All));
}

#[tokio::test]
async fn duplicate_bindings_are_refused() {
    let (store, owner, _) = seeded().await;
    let out = token::issue(
        &app(&store),
        &req(&owner, "w1", session_body(&["demo/p1", "demo/p1"])),
    )
    .await
    .unwrap();
    assert_eq!(
        out,
        Outcome::Rejected(Rejection::Conflict(Constraint::TokenScopeTaken))
    );
    assert_eq!(count(&store, "token").await, 1, "nothing was written");

    let issued = issue_session(&store, &owner, "w2", &["demo/p1", "demo/*"]).await;
    let id = issued["id"].as_i64().unwrap();
    for (n, plans) in [["demo/p1"], ["demo/*"]].iter().enumerate() {
        let out = token::bind(
            &app(&store),
            &req(&owner, &format!("b{n}"), json!({"plans": plans})),
            id,
        )
        .await
        .unwrap();
        assert_eq!(
            out,
            Outcome::Rejected(Rejection::Conflict(Constraint::TokenScopeTaken))
        );
    }
    assert_eq!(count(&store, "token_scope").await, 2);
}

#[tokio::test]
async fn bind_adds_scopes_to_a_live_session_token() {
    let (store, owner, _) = seeded().await;
    let issued = issue_session(&store, &owner, "w1", &["demo/p1"]).await;
    let id = issued["id"].as_i64().unwrap();
    let out = token::bind(
        &app(&store),
        &req(&owner, "w2", json!({"plans": ["demo/p2", "other/*"]})),
        id,
    )
    .await
    .unwrap();
    let Outcome::Applied {
        status, response, ..
    } = out
    else {
        panic!("{out:?}")
    };
    assert_eq!(status, 200);
    assert_eq!(response, json!({"id": id, "plans": ["demo/p2", "other/*"]}));
    let caller = session(&store, &issued).await;
    assert_eq!(
        caller.targets,
        [
            target("demo", Some("p1")),
            target("demo", Some("p2")),
            target("other", None)
        ]
    );
    assert_eq!(
        caller.read_scope("demo"),
        Some(ReadScope::Plans(vec!["p1".into(), "p2".into()]))
    );

    let revoked = issue_session(&store, &owner, "w3", &["demo/p1"]).await;
    let gone = revoked["id"].as_i64().unwrap();
    token::revoke(&app(&store), &req(&owner, "w4", json!({})), gone)
        .await
        .unwrap();
    let old = issue_session(&store, &owner, "w5", &["demo/p1"]).await;
    let expired = old["id"].as_i64().unwrap();
    sqlx::query("UPDATE token SET expires_at = '2000-01-01T00:00:00.000Z' WHERE id = ?1")
        .bind(expired)
        .execute(store.pool())
        .await
        .unwrap();
    let cases = [
        (999, json!({"plans": ["demo/p2"]}), 404, "not_found", None),
        (gone, json!({"plans": ["demo/p2"]}), 404, "not_found", None),
        (
            expired,
            json!({"plans": ["demo/p2"]}),
            404,
            "not_found",
            None,
        ),
        (
            owner.token_id,
            json!({"plans": ["demo/p2"]}),
            422,
            "field_invalid",
            Some("/plans"),
        ),
        (
            id,
            json!({"plans": []}),
            422,
            "field_invalid",
            Some("/plans"),
        ),
        (
            id,
            json!({"plans": ["demo/p2"], "x": 1}),
            422,
            "field_invalid",
            Some("/x"),
        ),
        (
            id,
            json!({"plans": ["demo/zz"]}),
            422,
            "field_invalid",
            Some("/plans/0"),
        ),
    ];
    // The body is checked before the token, so a bad body is 422 even for an unknown id.
    let out = token::bind(&app(&store), &req(&owner, "y", json!({"plans": "x"})), 999)
        .await
        .unwrap();
    rejected_with(out, 422, "field_invalid");
    for (n, (token_id, body, status, code, path)) in cases.into_iter().enumerate() {
        let out = token::bind(&app(&store), &req(&owner, &format!("x{n}"), body), token_id)
            .await
            .unwrap();
        let detail = rejected_with(out, status, code);
        if let Some(path) = path {
            assert_eq!(detail["path"], path);
        }
    }
}

#[tokio::test]
async fn revoke_is_immediate_and_idempotent() {
    let (store, owner, _) = seeded().await;
    let issued = issue_session(&store, &owner, "w1", &["demo/p1"]).await;
    let sess = session(&store, &issued).await;
    let id = sess.token_id;
    let out = token::revoke(&app(&store), &req(&owner, "w2", json!({})), id)
        .await
        .unwrap();
    let Outcome::Applied { response, .. } = out else {
        panic!("{out:?}")
    };
    let at = response["revoked_at"].as_str().unwrap().to_owned();
    assert_eq!(response["id"], id);
    assert_eq!(
        token::authenticate(
            &store.read().await.unwrap(),
            issued["token"].as_str().unwrap()
        )
        .await
        .unwrap(),
        None
    );

    // A revoked token is refused before anything else, even for a card that does not exist.
    struct Never;
    impl WriteLogic for Never {
        fn plan_reads(&self, _: &cardplan_server::store::Base, _: &WriteRequest) -> ReadPlan {
            unreachable!()
        }
        fn decide(
            &self,
            _: &Snapshot,
            _: &WriteRequest,
        ) -> Result<Decision, cardplan_server::store::Reject> {
            unreachable!()
        }
    }
    for card in ["NOPE", "A1"] {
        let mut write = req(&sess, &format!("s-{card}"), json!({}));
        write.route = Route {
            project: Some("demo".into()),
            card: Some(card.into()),
            plan: None,
            inbox: None,
            reservation: None,
        };
        assert_eq!(
            store.execute(&write, &Never).await.unwrap(),
            Outcome::Rejected(Rejection::TokenInvalid)
        );
    }

    // Revoking again changes nothing: no event, the first time is kept.
    let events = count(&store, "event").await;
    let out = token::revoke(&app(&store), &req(&owner, "w3", json!({})), id)
        .await
        .unwrap();
    let Outcome::Applied {
        status, response, ..
    } = out
    else {
        panic!("{out:?}")
    };
    assert_eq!((status, response["revoked_at"].as_str()), (200, Some(&*at)));
    assert_eq!(count(&store, "event").await, events);
    let out = token::revoke(&app(&store), &req(&owner, "w4", json!({})), 999)
        .await
        .unwrap();
    rejected_with(out, 404, "not_found");
    let out = token::revoke(
        &app(&store),
        &req(&owner, "w5", json!({"plans": ["demo/*"]})),
        id,
    )
    .await
    .unwrap();
    assert_eq!(rejected_with(out, 422, "field_invalid")["path"], "/plans");
    let mut empty = req(&owner, "w6", json!({}));
    empty.body.clear();
    assert!(matches!(
        token::revoke(&app(&store), &empty, id).await.unwrap(),
        Outcome::Applied { status: 200, .. }
    ));
}

#[tokio::test]
async fn a_session_token_without_bindings_is_refused() {
    let (store, _, _) = seeded().await;
    let secret = "cpt_unbound";
    sqlx::query(
        "INSERT INTO token (id, actor, hash, scope, created_at) VALUES (50, 'bare', ?1, 'session', 't')",
    )
    .bind(token::hash(secret))
    .execute(store.pool())
    .await
    .unwrap();
    assert_eq!(
        token::authenticate(&store.read().await.unwrap(), secret)
            .await
            .unwrap(),
        None
    );
    let caller = Caller {
        token_id: 50,
        actor: "bare".into(),
        scope: Scope::Session,
        targets: vec![],
    };
    let out = token::issue(&app(&store), &req(&caller, "w1", session_body(&["demo/*"])))
        .await
        .unwrap();
    assert_eq!(out, Outcome::Rejected(Rejection::TokenInvalid));
}

/// A write by a token and its revocation race; whichever commits first decides.
#[tokio::test]
async fn revocation_races_are_decided_in_the_transaction() {
    struct Note;
    impl WriteLogic for Note {
        fn plan_reads(&self, _: &cardplan_server::store::Base, _: &WriteRequest) -> ReadPlan {
            ReadPlan::default()
        }
        fn decide(
            &self,
            snapshot: &Snapshot,
            _: &WriteRequest,
        ) -> Result<Decision, cardplan_server::store::Reject> {
            Ok(Decision {
                changes: vec![Change::Event(cardplan_server::store::EventRow {
                    kind: "note".into(),
                    project_id: snapshot.base.auth.project_id,
                    ..Default::default()
                })],
                status: 200,
                response: json!({}),
                claim_hash: None,
            })
        }
    }
    let (store, owner, _) = seeded().await;
    for round in 0..8 {
        let issued = issue_session(&store, &owner, &format!("i{round}"), &["demo/*"]).await;
        let sess = session(&store, &issued).await;
        let mut write = req(&sess, &format!("n{round}"), json!({}));
        write.route.project = Some("demo".into());
        let revoke = req(&owner, &format!("r{round}"), json!({}));
        let (a, b) = tokio::join!(store.execute(&write, &Note), async {
            token::revoke(&app(&store), &revoke, sess.token_id).await
        });
        assert!(matches!(b.unwrap(), Outcome::Applied { .. }));
        let order: Vec<String> =
            sqlx::query("SELECT write_id FROM event WHERE write_id IN (?1, ?2) ORDER BY id")
                .bind(&write.write_id)
                .bind(&revoke.write_id)
                .fetch_all(store.pool())
                .await
                .unwrap()
                .iter()
                .map(|r| r.get(0))
                .collect();
        match a.unwrap() {
            Outcome::Applied { .. } => assert_eq!(order, [write.write_id, revoke.write_id]),
            Outcome::Rejected(Rejection::TokenInvalid) => {
                assert_eq!(order, [revoke.write_id])
            }
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn add_seconds_walks_the_calendar() {
    let cases = [
        ("2026-12-31T23:30:00.000Z", 3600, "2027-01-01T00:30:00.000Z"),
        (
            "2028-02-28T12:00:00.123Z",
            86_400,
            "2028-02-29T12:00:00.123Z",
        ),
        (
            "2027-02-28T12:00:00.123Z",
            86_400,
            "2027-03-01T12:00:00.123Z",
        ),
        (
            "2026-12-11T00:00:00.000Z",
            720 * 3600,
            "2027-01-10T00:00:00.000Z",
        ),
        ("2000-02-29T23:59:59.999Z", 1, "2000-03-01T00:00:00.999Z"),
    ];
    for (from, secs, want) in cases {
        assert_eq!(
            token::add_seconds(from, secs).as_deref(),
            Some(want),
            "{from}"
        );
    }
    assert_eq!(
        token::add_seconds("2026-01-01T00:00:00.000Z", i64::MAX),
        None
    );
    for bad in [
        "",
        "2026-12-11",
        "2026-13-01T00:00:00.000Z",
        "2026-12-11T00:00:00Z",
    ] {
        assert_eq!(token::add_seconds(bad, 1), None, "{bad}");
    }
}

#[tokio::test]
async fn web_writes_manage_tokens_and_dead_owner_tokens_cannot() {
    let (store, owner, _) = seeded().await;
    let mut web = req(&owner, "w1", session_body(&["demo/p1"]));
    web.identity = cardplan_server::store::Identity {
        token_id: None,
        via: "web".into(),
        actor: "owner".into(),
    };
    let out = token::issue(&app(&store), &web).await.unwrap();
    assert!(
        matches!(out, Outcome::Applied { status: 201, .. }),
        "{out:?}"
    );

    // The owner revokes its own token; it is refused from then on, bootstrap recovers.
    token::revoke(&app(&store), &req(&owner, "w2", json!({})), owner.token_id)
        .await
        .unwrap();
    let out = token::issue(&app(&store), &req(&owner, "w3", session_body(&["demo/p1"])))
        .await
        .unwrap();
    assert_eq!(out, Outcome::Rejected(Rejection::TokenInvalid));
    let again = token::bootstrap(&store, "owner").await.unwrap();
    let fresh = token::authenticate(&store.read().await.unwrap(), &again.token)
        .await
        .unwrap()
        .unwrap();
    let out = token::issue(&app(&store), &req(&fresh, "w4", session_body(&["demo/p1"])))
        .await
        .unwrap();
    assert!(matches!(out, Outcome::Applied { .. }), "{out:?}");
}

#[tokio::test]
async fn debug_output_of_an_issue_never_holds_the_secret() {
    let (store, owner, _) = seeded().await;
    let request = req(&owner, "w1", session_body(&["demo/p1"]));
    let out = token::issue(&app(&store), &request).await.unwrap();
    let (compact, pretty) = (format!("{out:?}"), format!("{out:#?}"));
    let Outcome::Applied { response, .. } = out else {
        panic!("{compact}");
    };
    let secret = response["token"].as_str().unwrap();
    for shown in [compact, pretty] {
        assert!(!shown.contains(secret), "{shown}");
        assert!(shown.contains("<redacted>"), "{shown}");
        assert!(shown.contains("env-demo"), "the rest still shows: {shown}");
    }
}

#[test]
fn debug_output_of_a_token_insert_never_holds_the_hash() {
    let hash = token::hash("cpt_demo");
    let change = Change::InsertToken {
        id: 7,
        actor: "env-demo".into(),
        hash: hash.clone().into(),
        scope: "session".into(),
        expires_at: None,
    };
    let shown = format!("{change:?}");
    assert!(!shown.contains(&format!("{hash:?}")), "{shown}");
    assert!(shown.contains("<redacted>"), "{shown}");
    assert!(shown.contains("env-demo"), "{shown}");
}
