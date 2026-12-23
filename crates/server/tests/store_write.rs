use cardplan_server::store::constraint_of;
use cardplan_server::store::{
    AdminStore, Base, CardRef, Change, Constraint, Decision, Edge, EventRow, Outcome, ReadPlan,
    ReadStore, Reads, Receipt, Reject, Rejection, Scope, Snapshot, SqliteStore, StoreError,
    WriteLogic, WriteRequest, WriteStore, execute_with_retry, index_rows,
};
use cardplan_server::store::{Identity, Route};
use serde_json::{Value, json};
use sqlx::Row;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The lock wait for setup and ordinary tests: long enough for a dropped transaction's
/// rollback to land on a loaded runner.
const TIMEOUT: Duration = Duration::from_secs(1);

/// The lock wait the busy tests run out on purpose.
const LOCK_WAIT: Duration = Duration::from_millis(100);

fn temp_db() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "cardplan-store-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("db.sqlite")
}

async fn store_at(path: &Path) -> SqliteStore {
    let store = SqliteStore::open(path, TIMEOUT).await.unwrap();
    assert!(!store.migrate().await.unwrap());
    store
}

/// One project `demo` with plans 1 and 2, an owner token (1), a session token bound to
/// plan 1 (2) and a revoked owner token (3).
async fn seeded() -> SqliteStore {
    let store = store_at(&temp_db()).await;
    for sql in [
        "INSERT INTO project (id, slug, name, created_at) VALUES (1, 'demo', 'Demo', 't')",
        "INSERT INTO project (id, slug, name, created_at) VALUES (2, 'other', 'Other', 't')",
        "INSERT INTO plan (id, project_id, slug, title, workflow_id, created_at, updated_at)
           VALUES (1, 1, 'p1', 'P1', 2, 't', 't'), (2, 1, 'p2', 'P2', 2, 't', 't'),
                  (3, 2, 'p3', 'P3', 2, 't', 't')",
        "INSERT INTO token (id, actor, hash, scope, created_at) VALUES
           (1, 'owner', x'01', 'owner', 't'), (2, 'sess', x'02', 'session', 't')",
        "INSERT INTO token (id, actor, hash, scope, revoked_at, created_at)
           VALUES (3, 'gone', x'03', 'owner', 't', 't')",
        "INSERT INTO token_scope (token_id, project_id, plan_id) VALUES (2, 1, 1)",
        "INSERT INTO schema_def (project_id, plan_id, name, body, updated_at)
           VALUES (1, NULL, 'type', '{}', 't'), (1, 2, 'type', '{}', 't')",
    ] {
        sqlx::query(sql).execute(store.pool()).await.unwrap();
    }
    store
}

fn fields(plan: i64, state: &str, links: Value) -> Value {
    json!({
        "code": {"_v": 1, "value": "A1"},
        "plan": {"_v": 1, "project_id": 1, "plan_id": plan, "lane": "1", "phase": null},
        "type": {"_v": 1, "name": "code"},
        "workflow": {"_v": 1, "state": state},
        "lifecycle": {"_v": 1, "archived_at": null, "merged_into": null},
        "links": {"_v": 1, "items": links},
        "audit": {"updated_at": "2026-12-10T08:00:00.000Z"},
        "demo": {"_v": 1, "effort": 2, "tags": ["a", "b", "a"]}
    })
}

fn request(write_id: &str, token: Option<i64>, card: Option<&str>) -> WriteRequest {
    WriteRequest {
        write_id: write_id.into(),
        identity: Identity {
            token_id: token,
            via: if token.is_some() { "cli" } else { "web" }.into(),
            actor: "owner".into(),
        },
        route: Route {
            project: Some("demo".into()),
            card: card.map(Into::into),
            plan: None,
            inbox: None,
            reservation: None,
        },
        request_hash: vec![7; 32],
        body: b"{}".to_vec(),
    }
}

type DecideFn = dyn Fn(&Snapshot) -> Result<Decision, Reject> + Send + Sync;

struct Logic {
    reads: ReadPlan,
    decide: Box<DecideFn>,
    seen: Mutex<Vec<Snapshot>>,
    bases: Mutex<Vec<Base>>,
}

impl Logic {
    fn new(decide: impl Fn(&Snapshot) -> Result<Decision, Reject> + Send + Sync + 'static) -> Self {
        Self {
            reads: ReadPlan::default(),
            decide: Box::new(decide),
            seen: Mutex::new(Vec::new()),
            bases: Mutex::new(Vec::new()),
        }
    }
    fn calls(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

impl WriteLogic for Logic {
    fn plan_reads(&self, base: &Base, _: &WriteRequest) -> ReadPlan {
        self.bases.lock().unwrap().push(base.clone());
        self.reads.clone()
    }
    fn decide(&self, snapshot: &Snapshot, _: &WriteRequest) -> Result<Decision, Reject> {
        self.seen.lock().unwrap().push(snapshot.clone());
        (self.decide)(snapshot)
    }
}

/// An accepted decision; a project event is appended when the changes carry none.
fn ok(mut changes: Vec<Change>) -> Result<Decision, Reject> {
    if !changes.is_empty() && !changes.iter().any(|c| matches!(c, Change::Event(_))) {
        changes.push(Change::Event(EventRow {
            kind: "content".into(),
            project_id: Some(1),
            ..EventRow::default()
        }));
    }
    Ok(Decision {
        changes,
        status: 200,
        response: json!({"ok": true}),
        claim_hash: None,
    })
}

fn insert(code: &str, mut fields: Value) -> Change {
    fields["code"] = json!({"_v": 1, "value": code});
    Change::InsertCard {
        id: None,
        title: format!("Card {code}"),
        fields,
        indexed: vec!["demo.effort".into(), "demo.tags".into()],
    }
}

async fn create(store: &SqliteStore, write_id: &str, cards: Vec<(&str, Value)>) -> Outcome {
    let changes: Vec<Change> = cards.into_iter().map(|(c, f)| insert(c, f)).collect();
    let logic = Logic::new(move |_| ok(changes.clone()));
    store
        .execute(&request(write_id, Some(1), None), &logic)
        .await
        .unwrap()
}

async fn count(store: &SqliteStore, table: &str) -> i64 {
    sqlx::query(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(store.pool())
        .await
        .unwrap()
        .get(0)
}

#[tokio::test]
async fn generated_columns_follow_fields_and_index_is_written_with_the_card() {
    let store = seeded().await;
    let out = create(&store, "w1", vec![("A1", fields(1, "todo", json!([])))]).await;
    assert!(
        matches!(out, Outcome::Applied { status: 200, .. }),
        "{out:?}"
    );
    let a = store
        .read()
        .await
        .unwrap()
        .card("demo", "A1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            a.project_id,
            a.plan_id,
            a.type_name.as_str(),
            a.state.as_str()
        ),
        (1, 1, "code", "todo")
    );
    assert_eq!((a.class.as_deref(), a.archived), (Some("open"), false));
    let audit = &a.fields["audit"];
    assert_eq!(audit["created_by"], "owner");
    assert_eq!(audit["created_at"], audit["updated_at"]);
    assert_ne!(audit["updated_at"], "2026-12-10T08:00:00.000Z");
    let rows = store.read().await.unwrap().index_of(a.id).await.unwrap();
    assert_eq!(
        rows,
        index_rows(&a.fields, &["demo.effort".into(), "demo.tags".into()])
    );
    let paths: Vec<_> = rows
        .iter()
        .map(|r| (r.path.as_str(), r.value.as_str()))
        .collect();
    assert_eq!(
        paths,
        [
            ("demo.effort", "2"),
            ("demo.tags", "a"),
            ("demo.tags", "b"),
            ("plan.lane", "1")
        ]
    );

    // Archive through an update: derived columns and the index follow.
    let created = a.fields["audit"].clone();
    let mut f = fields(1, "doing", json!([{"to": a.id, "kind": "finish"}]));
    f["audit"] = json!({"created_by": "someone else", "updated_by": "x"});
    f["lifecycle"]["archived_at"] = json!("2026-12-11T00:00:00.000Z");
    let changes = vec![Change::UpdateCard {
        id: a.id,
        title: Some(("Renamed".into(), 2)),
        fields: f,
        indexed: vec![],
    }];
    let logic = Logic::new(move |_| ok(changes.clone()));
    store
        .execute(&request("w2", Some(1), Some("A1")), &logic)
        .await
        .unwrap();
    let a = store
        .read()
        .await
        .unwrap()
        .card("demo", "A1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (a.title.as_str(), a.title_v, a.archived),
        ("Renamed", 2, true)
    );
    assert_eq!(
        (a.state.as_str(), a.class.as_deref()),
        ("doing", Some("active"))
    );
    let audit = &a.fields["audit"];
    assert_eq!(
        (
            &audit["created_at"],
            &audit["created_by"],
            &audit["updated_by"]
        ),
        (
            &created["created_at"],
            &created["created_by"],
            &json!("owner")
        )
    );
    assert!(audit["updated_at"].as_str() >= created["updated_at"].as_str());
    let rows = store.read().await.unwrap().index_of(a.id).await.unwrap();
    assert_eq!(rows, index_rows(&a.fields, &[]));
    assert!(
        rows.iter()
            .any(|r| r.path == "links.finish" && r.value == a.id.to_string())
    );
}

/// A reindex of many cards rewrites every listed card's rows, however many there are,
/// and leaves the other cards alone.
#[tokio::test]
async fn a_reindex_rewrites_the_rows_of_every_listed_card() {
    let store = seeded().await;
    let codes: Vec<String> = (0..1_201).map(|n| format!("C{n}")).collect();
    let mut odd = fields(1, "todo", json!([]));
    odd["demo"]["effort"] = json!("007");
    let cards = codes
        .iter()
        .map(|c| {
            let f = if c == "C1200" {
                odd.clone()
            } else {
                fields(1, "todo", json!([]))
            };
            (c.as_str(), f)
        })
        .collect();
    create(&store, "w1", cards).await;
    let rows = async |path: &str| -> i64 {
        sqlx::query("SELECT count(*) FROM card_index WHERE path = ?1")
            .bind(path)
            .fetch_one(store.pool())
            .await
            .unwrap()
            .get(0)
    };
    assert_eq!(
        (rows("demo.effort").await, rows("demo.tags").await),
        (1_201, 2_402)
    );
    let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM card WHERE code != 'C0' ORDER BY id")
        .fetch_all(store.pool())
        .await
        .unwrap();
    let changes = vec![Change::Reindex {
        ids,
        indexed: vec!["demo.effort".into()],
    }];
    let logic = Logic::new(move |_| ok(changes.clone()));
    let out = store
        .execute(&request("w2", Some(1), None), &logic)
        .await
        .unwrap();
    assert!(
        matches!(out, Outcome::Applied { status: 200, .. }),
        "{out:?}"
    );
    // C0 was not listed and keeps its tag rows.
    assert_eq!(
        (rows("demo.effort").await, rows("demo.tags").await),
        (1_201, 2)
    );
    assert_eq!(rows("plan.lane").await, 1_201);
    // The last card's rows are exactly its computed rows, text kept as text.
    let last: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT i.path, i.value, typeof(i.value) FROM card_index i JOIN card c ON c.id = i.card_id
           WHERE c.code = 'C1200' ORDER BY i.path, i.value",
    )
    .fetch_all(store.pool())
    .await
    .unwrap();
    let stored: String = sqlx::query_scalar("SELECT fields FROM card WHERE code = 'C1200'")
        .fetch_one(store.pool())
        .await
        .unwrap();
    let stored: Value = serde_json::from_str(&stored).unwrap();
    let want: Vec<(String, String, String)> = index_rows(&stored, &["demo.effort".into()])
        .into_iter()
        .map(|r| (r.path, r.value, "text".to_owned()))
        .collect();
    assert_eq!(last, want);
    assert!(last.contains(&("demo.effort".into(), "007".into(), "text".into())));
}

/// A missing card in a later batch rolls back the batches already rewritten.
#[tokio::test]
async fn a_reindex_with_a_missing_card_rewrites_nothing() {
    let store = seeded().await;
    let codes: Vec<String> = (0..600).map(|n| format!("C{n}")).collect();
    let cards = codes
        .iter()
        .map(|c| (c.as_str(), fields(1, "todo", json!([]))))
        .collect();
    create(&store, "w1", cards).await;
    let before = count(&store, "card_index").await;
    let mut ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM card ORDER BY id")
        .fetch_all(store.pool())
        .await
        .unwrap();
    ids.push(999_999);
    let changes = vec![Change::Reindex {
        ids,
        indexed: vec![],
    }];
    let logic = Logic::new(move |_| ok(changes.clone()));
    let out = store.execute(&request("w2", Some(1), None), &logic).await;
    assert!(
        matches!(&out, Err(StoreError::Internal(m)) if m.contains("999999")),
        "{out:?}"
    );
    assert_eq!(count(&store, "card_index").await, before);
}

#[tokio::test]
async fn the_logic_sees_base_and_planned_reads() {
    let store = seeded().await;
    create(
        &store,
        "w1",
        vec![
            ("A1", fields(1, "todo", json!([]))),
            ("A2", fields(2, "todo", json!([]))),
        ],
    )
    .await;
    let a1 = store
        .read()
        .await
        .unwrap()
        .card("demo", "A1")
        .await
        .unwrap()
        .unwrap();
    let a2 = store
        .read()
        .await
        .unwrap()
        .card("demo", "A2")
        .await
        .unwrap()
        .unwrap();
    let mut logic = Logic::new(|_| ok(vec![]));
    logic.reads = ReadPlan {
        cards: vec![a2.id],
        reachable_from: vec![],
        plans: vec![],
        ..ReadPlan::default()
    };
    store
        .execute(&request("w2", Some(1), Some("A2")), &logic)
        .await
        .unwrap();
    let snap = logic.seen.lock().unwrap()[0].clone();
    assert_eq!(snap.base.auth.scope, Scope::Owner);
    assert_eq!(snap.base.auth.project_id, Some(1));
    assert!(snap.base.auth.now.ends_with('Z') && snap.base.auth.now.len() == 24);
    assert_eq!(snap.base.card.as_ref().unwrap().code, "A2");
    let scopes: Vec<_> = snap.base.schemas.iter().map(|s| s.plan_id).collect();
    assert_eq!(scopes, [None, Some(2)]);
    assert_eq!(snap.cards, vec![a2.clone()]);
    assert_ne!(a1.id, a2.id);
}

#[tokio::test]
async fn reachable_follows_links_within_the_project_and_stops_on_cycles() {
    let store = seeded().await;
    // ids are assigned in insertion order: A=1, B=2, C=3, D=4.
    create(
        &store,
        "w1",
        vec![
            ("A", fields(1, "todo", json!([{"to": 2, "kind": "start"}]))),
            ("B", fields(1, "todo", json!([{"to": 3, "kind": "finish"}]))),
            ("C", fields(1, "todo", json!([{"to": 1, "kind": "start"}]))),
            ("D", fields(1, "todo", json!([{"to": 1, "kind": "start"}]))),
        ],
    )
    .await;
    let edge = |from, to, kind: &str| Edge {
        from,
        to,
        kind: kind.into(),
    };
    let want = vec![
        edge(1, 2, "start"),
        edge(2, 3, "finish"),
        edge(3, 1, "start"),
    ];
    assert_eq!(
        store.read().await.unwrap().reachable(2).await.unwrap(),
        want
    );
    let mut logic = Logic::new(|_| ok(vec![]));
    logic.reads.reachable_from = vec![1, 3];
    store
        .execute(&request("w2", Some(1), None), &logic)
        .await
        .unwrap();
    assert_eq!(logic.seen.lock().unwrap()[0].edges, want);
}

#[tokio::test]
async fn events_inbox_and_receipt_commit_together_and_replay() {
    let store = seeded().await;
    let changes = vec![
        insert("A1", fields(1, "todo", json!([]))),
        Change::Event(EventRow {
            kind: "content".into(),
            project_id: Some(1),
            plan_id: Some(1),
            card: Some(CardRef::New(0)),
            versions: Some(json!({"workflow": 1})),
            ..EventRow::default()
        }),
        Change::Inbox {
            event: 0,
            card: CardRef::New(0),
            seq: 0,
            kind: "todo".into(),
            text: "check".into(),
        },
    ];
    let logic = Logic::new(move |_| {
        let mut d = ok(changes.clone())?;
        d.status = 201;
        d.claim_hash = Some(vec![9; 32]);
        Ok(d)
    });
    let req = request("w1", Some(1), None);
    let first = store.execute(&req, &logic).await.unwrap();
    assert_eq!(
        first,
        Outcome::Applied {
            status: 201,
            response: json!({"ok": true}),
            claim_hash: Some(vec![9; 32]),
            events: vec![1],
        }
    );
    assert_eq!(count(&store, "event").await, 1);
    assert_eq!(count(&store, "inbox_item").await, 1);
    let again = store.execute(&req, &logic).await.unwrap();
    assert_eq!(
        again,
        Outcome::Replayed(Receipt {
            status: 201,
            response: json!({"ok": true}),
            claim_hash: Some(vec![9; 32]),
        })
    );
    assert_eq!(logic.calls(), 1);
    assert_eq!(count(&store, "event").await, 1);

    let mut other_body = req.clone();
    other_body.request_hash = vec![8; 32];
    let mut other_caller = req.clone();
    other_caller.identity.token_id = None;
    other_caller.identity.via = "web".into();
    for r in [other_body, other_caller] {
        let out = store.execute(&r, &logic).await.unwrap();
        assert_eq!(out, Outcome::Rejected(Rejection::WriteIdReused));
    }
    assert_eq!(logic.calls(), 1);
}

#[tokio::test]
async fn web_writes_replay_only_for_web() {
    let store = seeded().await;
    let logic = Logic::new(|_| ok(vec![]));
    let web = request("w1", None, None);
    store.execute(&web, &logic).await.unwrap();
    assert!(matches!(
        store.execute(&web, &logic).await.unwrap(),
        Outcome::Replayed(_)
    ));
    // Without a token only the web channel is an identity.
    let mut api = web.clone();
    api.identity.via = "api".into();
    assert_eq!(
        store.execute(&api, &logic).await.unwrap(),
        Outcome::Rejected(Rejection::TokenInvalid)
    );
}

#[tokio::test]
async fn rejections_write_nothing() {
    let store = seeded().await;
    let logic = Logic::new(|_| {
        Err(Reject {
            status: 422,
            code: "bad_transition".into(),
            detail: json!({}),
        })
    });
    let out = store
        .execute(&request("w1", Some(1), None), &logic)
        .await
        .unwrap();
    assert!(matches!(out, Outcome::Rejected(Rejection::Logic(r)) if r.code == "bad_transition"));
    assert_eq!(count(&store, "write_receipt").await, 0);

    create(&store, "w2", vec![("A1", fields(1, "todo", json!([])))]).await;
    let out = create(
        &store,
        "w3",
        vec![
            ("B1", fields(1, "todo", json!([]))),
            ("A1", fields(1, "todo", json!([]))),
        ],
    )
    .await;
    assert_eq!(
        out,
        Outcome::Rejected(Rejection::Conflict(Constraint::CardCodeTaken))
    );
    assert!(
        store
            .read()
            .await
            .unwrap()
            .card("demo", "B1")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(count(&store, "write_receipt").await, 1);
}

#[tokio::test]
async fn unknown_unique_violations_are_internal_errors() {
    let store = seeded().await;
    let event = Change::Event(EventRow {
        kind: "plan".into(),
        ..EventRow::default()
    });
    let logic = Logic::new(move |_| ok(vec![event.clone(), event.clone()]));
    let out = store.execute(&request("w1", Some(1), None), &logic).await;
    assert!(matches!(out, Err(StoreError::Internal(_))), "{out:?}");
    assert_eq!(count(&store, "event").await, 0);
}

#[tokio::test]
async fn unique_keys_map_to_named_constraints() {
    let store = seeded().await;
    for (sql, want) in [
        (
            "INSERT INTO project (slug, name, created_at) VALUES ('demo', 'x', 't')",
            Constraint::ProjectSlugTaken,
        ),
        (
            "INSERT INTO plan (project_id, slug, title, workflow_id, created_at, updated_at)
               VALUES (1, 'p1', 'x', 1, 't', 't')",
            Constraint::PlanSlugTaken,
        ),
        (
            "INSERT INTO schema_def (project_id, plan_id, name, body, updated_at)
               VALUES (1, NULL, 'type', '{}', 't')",
            Constraint::SchemaNameTaken,
        ),
        (
            "INSERT INTO token_scope (token_id, project_id, plan_id) VALUES (2, 1, 1)",
            Constraint::TokenScopeTaken,
        ),
        (
            "INSERT INTO token_scope (token_id, project_id) VALUES (1, 1), (1, 1)",
            Constraint::TokenScopeTaken,
        ),
        (
            "INSERT INTO lane (plan_id, key, title, ord) VALUES (1, 'l', 'L', 1);
             INSERT INTO milestone (id, plan_id, code, title) VALUES (1, 1, 'm', 'M'), (2, 1, 'm', 'M')",
            Constraint::MilestoneCodeTaken,
        ),
        (
            "INSERT INTO decision (plan_id, ord, title, body) VALUES (1, 1, 't', 'b'), (1, 1, 't', 'b')",
            Constraint::DecisionOrdTaken,
        ),
        (
            "INSERT INTO finding (plan_id, ord, item, result) VALUES (1, 1, 'i', 'pass'), (1, 1, 'i', 'new')",
            Constraint::FindingOrdTaken,
        ),
        (
            "INSERT INTO card_group (dimension, key, title, ord) VALUES ('cycle', 'k', 'K', 1), ('cycle', 'k', 'K', 2)",
            Constraint::GroupKeyTaken,
        ),
        (
            "INSERT INTO card (id, title, fields) VALUES (50, 'Q',
               '{\"code\":{\"value\":\"Q\"},\"plan\":{\"project_id\":1,\"plan_id\":1},\"type\":{\"name\":\"c\"},\"workflow\":{\"state\":\"todo\"},\"lifecycle\":{},\"audit\":{\"updated_at\":\"t\"}}');
             INSERT INTO reservation VALUES ('n', 'a', 'A', 50, 't', NULL), ('n', 'a', 'A', 50, 't', NULL)",
            Constraint::ReservationTaken,
        ),
        (
            "INSERT INTO milestone (id, plan_id, code, title) VALUES (3, 1, 'z', 'Z');
             INSERT INTO milestone_dep VALUES (3, 50), (3, 50)",
            Constraint::MilestoneDepExists,
        ),
    ] {
        let err = sqlx::query(sql).execute(store.pool()).await.unwrap_err();
        let msg = err.as_database_error().unwrap().message().to_owned();
        assert_eq!(constraint_of(&msg), Some(want), "{msg}");
    }
    assert_eq!(
        constraint_of("UNIQUE constraint failed: event.write_id, event.seq"),
        None
    );
}

#[tokio::test]
async fn authorization_runs_first() {
    let store = seeded().await;
    create(
        &store,
        "w1",
        vec![
            ("A1", fields(1, "todo", json!([]))),
            ("A2", fields(2, "todo", json!([]))),
        ],
    )
    .await;
    let logic = Logic::new(|_| ok(vec![]));
    let mut no_project = request("x", Some(1), None);
    no_project.route.project = Some("nope".into());
    let mut session_no_project = request("x", Some(2), None);
    session_no_project.route.project = Some("nope".into());
    let mut session_other_project = request("x", Some(2), None);
    session_other_project.route.project = Some("other".into());
    let mut tokenless_api = request("x", None, Some("A1"));
    tokenless_api.identity.via = "api".into();
    sqlx::query(
        "INSERT INTO token (id, actor, hash, scope, expires_at, created_at) VALUES
           (4, 'old', x'04', 'owner', '2000-01-01T00:00:00Z', 't'),
           (5, 'new', x'05', 'owner', '2999-01-01T00:00:00Z', 't')",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let cases = [
        (tokenless_api, Rejection::TokenInvalid),
        (request("x", Some(4), Some("A1")), Rejection::TokenInvalid),
        (request("x", Some(3), Some("A1")), Rejection::TokenInvalid),
        (request("x", Some(42), Some("A1")), Rejection::TokenInvalid),
        (no_project, Rejection::NotFound),
        (session_no_project, Rejection::OutOfScope),
        (session_other_project, Rejection::OutOfScope),
        (request("x", Some(2), Some("A2")), Rejection::OutOfScope),
        // Bound to plan 1 only: a missing code could be in any plan.
        (request("x", Some(2), Some("ZZ")), Rejection::OutOfScope),
        (request("x", None, Some("ZZ")), Rejection::NotFound),
    ];
    for (req, want) in cases {
        let out = store.execute(&req, &logic).await.unwrap();
        assert_eq!(out, Outcome::Rejected(want), "{:?}", req.identity);
    }
    assert_eq!(logic.calls(), 0);
    let out = store
        .execute(&request("x", Some(2), Some("A1")), &logic)
        .await
        .unwrap();
    assert!(matches!(out, Outcome::Applied { .. }));
    let auth = logic.bases.lock().unwrap()[0].auth.clone();
    assert_eq!((auth.scope, auth.plans), (Scope::Session, Some(vec![1])));
    // A binding to the whole project lifts the plan limit; owners have none.
    sqlx::query("INSERT INTO token_scope (token_id, project_id) VALUES (2, 1)")
        .execute(store.pool())
        .await
        .unwrap();
    for (token, id) in [(2, "y"), (1, "z")] {
        store
            .execute(&request(id, Some(token), Some("A1")), &logic)
            .await
            .unwrap();
    }
    assert_eq!(
        store
            .execute(&request("x", Some(2), Some("ZZ")), &logic)
            .await
            .unwrap(),
        Outcome::Rejected(Rejection::NotFound)
    );
    let bases = logic.bases.lock().unwrap();
    assert_eq!(
        (bases[1].auth.plans.clone(), bases[2].auth.plans.clone()),
        (None, None)
    );
}

#[tokio::test]
async fn revoked_token_cannot_replay() {
    let store = seeded().await;
    let logic = Logic::new(|_| ok(vec![]));
    store
        .execute(&request("w1", Some(2), None), &logic)
        .await
        .unwrap();
    sqlx::query("UPDATE token SET revoked_at = 't' WHERE id = 2")
        .execute(store.pool())
        .await
        .unwrap();
    let out = store
        .execute(&request("w1", Some(2), None), &logic)
        .await
        .unwrap();
    assert_eq!(out, Outcome::Rejected(Rejection::TokenInvalid));
}

#[tokio::test]
async fn a_held_write_lock_answers_busy() {
    let path = temp_db();
    let store = store_at(&path).await;
    let waiting = SqliteStore::open(&path, LOCK_WAIT).await.unwrap();
    let mut held = store.pool().begin_with("BEGIN IMMEDIATE").await.unwrap();
    sqlx::query("INSERT INTO app_meta VALUES ('k', 'v')")
        .execute(&mut *held)
        .await
        .unwrap();
    let logic = Logic::new(|_| ok(vec![]));
    let mut req = request("w1", Some(1), None);
    req.route.project = None;
    let started = Instant::now();
    let out = waiting.execute(&req, &logic).await;
    assert!(matches!(out, Err(StoreError::Busy)), "{out:?}");
    // The lock wait ran out, not the pool wait, which is at least five seconds.
    assert!(started.elapsed() < LOCK_WAIT * 20);
    // The lock is taken before any read, so the logic never ran.
    assert_eq!(logic.calls(), 0);
    held.rollback().await.unwrap();
}

async fn open_connections(store: &SqliteStore) -> Vec<sqlx::pool::PoolConnection<sqlx::Sqlite>> {
    let mut conns = Vec::new();
    for _ in 0..5 {
        conns.push(store.pool().acquire().await.unwrap());
    }
    conns
}

/// Writes of one store that wait for the write lock take it in the order they asked, so
/// a waiting write is not overtaken by later ones.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn waiting_writes_take_the_lock_in_the_order_they_asked() {
    let store = seeded().await;
    // Open the writes' connections up front, so each queues for its turn at once.
    let warm: Vec<_> = open_connections(&store).await;
    drop(warm);
    let order = Arc::new(Mutex::new(Vec::new()));
    let (release, held) = std::sync::mpsc::channel::<()>();
    let held = Mutex::new(held);
    let first = {
        let order = order.clone();
        Logic::new(move |_| {
            // Holds the write lock until released, blocking one of the four workers. The
            // queued writes wait about half a second in all, within the store's timeout.
            held.lock().unwrap().recv().unwrap();
            order.lock().unwrap().push("first");
            ok(vec![])
        })
    };
    let then = |name: &'static str| {
        let order = order.clone();
        Logic::new(move |_| {
            order.lock().unwrap().push(name);
            ok(vec![])
        })
    };
    let mut writes = tokio::task::JoinSet::new();
    let spawn = |writes: &mut tokio::task::JoinSet<_>, id: &str, logic: Logic| {
        let (store, req) = (store.clone(), request(id, Some(1), None));
        writes.spawn(async move { store.execute(&req, &logic).await });
    };
    spawn(&mut writes, "w1", first);
    tokio::time::sleep(Duration::from_millis(100)).await;
    for (n, name) in ["second", "third", "fourth"].into_iter().enumerate() {
        spawn(&mut writes, &format!("w{}", n + 2), then(name));
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    release.send(()).unwrap();
    while let Some(out) = writes.join_next().await {
        let out = out.unwrap();
        assert!(matches!(out, Ok(Outcome::Applied { .. })), "{out:?}");
    }
    assert_eq!(
        *order.lock().unwrap(),
        ["first", "second", "third", "fourth"]
    );
}

/// A write of the same store that waits for its turn longer than the busy timeout answers
/// busy without running its logic. (SQLite's own lock wait answered busy here before the
/// store had a write turn; this keeps that answer.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_waiting_for_its_turn_too_long_answers_busy() {
    let path = temp_db();
    store_at(&path).await;
    let store = SqliteStore::open(&path, LOCK_WAIT).await.unwrap();
    let (running, started_slow) = std::sync::mpsc::channel::<()>();
    let running = Mutex::new(running);
    let slow = Logic::new(move |_| {
        running.lock().unwrap().send(()).unwrap();
        std::thread::sleep(LOCK_WAIT * 4);
        ok(vec![])
    });
    let mut req = request("w1", None, None);
    req.route.project = None;
    let first = {
        let (store, req) = (store.clone(), req.clone());
        tokio::spawn(async move { store.execute(&req, &slow).await })
    };
    // The first write holds the turn from here on.
    tokio::task::spawn_blocking(move || started_slow.recv().unwrap())
        .await
        .unwrap();
    let logic = Logic::new(|_| ok(vec![]));
    req.write_id = "w2".into();
    let started = Instant::now();
    let out = store.execute(&req, &logic).await;
    assert!(matches!(out, Err(StoreError::Busy)), "{out:?}");
    assert!(started.elapsed() < LOCK_WAIT * 3);
    assert_eq!(logic.calls(), 0);
    let first = first.await.unwrap();
    assert!(matches!(first, Ok(Outcome::Applied { .. })), "{first:?}");
}

struct Scripted(Mutex<Vec<Outcome>>, Arc<AtomicUsize>);

impl WriteStore for Scripted {
    async fn execute(&self, _: &WriteRequest, _: &dyn WriteLogic) -> Result<Outcome, StoreError> {
        self.1.fetch_add(1, Ordering::SeqCst);
        Ok(self.0.lock().unwrap().remove(0))
    }

    async fn check(&self, r: &WriteRequest, l: &dyn WriteLogic) -> Result<Outcome, StoreError> {
        self.execute(r, l).await
    }
}

#[tokio::test]
async fn retry_is_attempted_at_most_three_times() {
    let logic = Logic::new(|_| ok(vec![]));
    let req = request("w1", Some(1), None);
    let calls = Arc::new(AtomicUsize::new(0));
    let applied = Outcome::Applied {
        status: 200,
        response: json!({}),
        claim_hash: None,
        events: vec![],
    };
    let store = Scripted(
        Mutex::new(vec![Outcome::Retry, Outcome::Retry, applied.clone()]),
        calls.clone(),
    );
    assert_eq!(
        execute_with_retry(&store, &req, &logic).await.unwrap(),
        applied
    );
    let store = Scripted(Mutex::new(vec![Outcome::Retry; 4]), calls.clone());
    calls.store(0, Ordering::SeqCst);
    let out = execute_with_retry(&store, &req, &logic).await;
    assert!(matches!(out, Err(StoreError::Busy)));
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn imports_keep_their_audit_and_plans_in_the_read_plan_load_schemas() {
    let store = seeded().await;
    let changes = vec![insert("A1", fields(1, "todo", json!([])))];
    let mut logic = Logic::new(move |_| ok(changes.clone()));
    logic.reads.plans = vec![2];
    let mut req = request("w1", Some(1), None);
    req.identity.via = "import".into();
    store.execute(&req, &logic).await.unwrap();
    let a = store
        .read()
        .await
        .unwrap()
        .card("demo", "A1")
        .await
        .unwrap()
        .unwrap();
    let audit = &a.fields["audit"];
    assert_eq!(audit["updated_at"], "2026-12-10T08:00:00.000Z");
    assert_eq!(audit["created_at"], "2026-12-10T08:00:00.000Z");
    assert_eq!(
        (&audit["created_by"], &audit["updated_by"]),
        (&json!("owner"), &json!("owner"))
    );
    let snap = logic.seen.lock().unwrap()[0].clone();
    let base: Vec<_> = snap.base.schemas.iter().map(|s| s.plan_id).collect();
    let extra: Vec<_> = snap.schemas.iter().map(|s| s.plan_id).collect();
    assert_eq!((base, extra), (vec![None], vec![Some(2)]));
}

#[tokio::test]
async fn planned_reads_leave_out_missing_and_foreign_cards() {
    let store = seeded().await;
    sqlx::query(
        "INSERT INTO plan (id, project_id, slug, title, workflow_id, created_at, updated_at)
           VALUES (9, 2, 'p9', 'P9', 2, 't', 't')",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let mut foreign = fields(9, "todo", json!([]));
    foreign["plan"]["project_id"] = json!(2);
    foreign["code"]["value"] = json!("F");
    sqlx::query("INSERT INTO card (id, title, fields) VALUES (7, 'F', ?1)")
        .bind(foreign.to_string())
        .execute(store.pool())
        .await
        .unwrap();
    create(&store, "w1", vec![("A1", fields(1, "todo", json!([])))]).await;
    let a1 = store
        .read()
        .await
        .unwrap()
        .card("demo", "A1")
        .await
        .unwrap()
        .unwrap()
        .id;
    let mut logic = Logic::new(|_| ok(vec![]));
    logic.reads = ReadPlan {
        cards: vec![a1, 7, 99],
        reachable_from: vec![7, 99],
        plans: vec![],
        ..ReadPlan::default()
    };
    store
        .execute(&request("w2", Some(1), None), &logic)
        .await
        .unwrap();
    let snap = logic.seen.lock().unwrap()[0].clone();
    let ids: Vec<_> = snap.cards.iter().map(|c| c.id).collect();
    assert_eq!((ids, snap.edges), (vec![a1], vec![]));
}

#[tokio::test]
async fn writes_outside_the_route_project_are_internal_errors() {
    let store = seeded().await;
    sqlx::query(
        "INSERT INTO plan (id, project_id, slug, title, workflow_id, created_at, updated_at)
           VALUES (9, 2, 'p9', 'P9', 2, 't', 't')",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let mut foreign = fields(9, "todo", json!([]));
    foreign["plan"]["project_id"] = json!(2);
    foreign["code"]["value"] = json!("F");
    sqlx::query("INSERT INTO card (id, title, fields) VALUES (7, 'F', ?1)")
        .bind(foreign.to_string())
        .execute(store.pool())
        .await
        .unwrap();
    let event = |card| {
        Change::Event(EventRow {
            kind: "content".into(),
            card: Some(card),
            ..EventRow::default()
        })
    };
    let cases = vec![
        // Insert into another project.
        vec![insert("X", foreign.clone())],
        // Pull a card of another project into this one.
        vec![Change::UpdateCard {
            id: 7,
            title: None,
            fields: fields(1, "todo", json!([])),
            indexed: vec![],
        }],
        // Reindex a card of another project, or one that doesn't exist.
        vec![Change::Reindex {
            ids: vec![7],
            indexed: vec![],
        }],
        vec![Change::Reindex {
            ids: vec![99],
            indexed: vec![],
        }],
        // Events and inbox items on a card of another project.
        vec![event(CardRef::Id(7))],
        vec![event(CardRef::Id(99))],
        vec![Change::Event(EventRow {
            kind: "plan".into(),
            project_id: Some(2),
            ..EventRow::default()
        })],
        // An event on a plan of another project.
        vec![Change::Event(EventRow {
            kind: "plan".into(),
            project_id: Some(1),
            plan_id: Some(9),
            ..EventRow::default()
        })],
        // A code taken in the other project is not reported as a conflict.
        vec![insert("F", foreign.clone())],
        vec![
            insert("F", fields(1, "todo", json!([]))),
            Change::UpdateCard {
                id: 8,
                title: None,
                fields: foreign.clone(),
                indexed: vec![],
            },
        ],
    ];
    for (n, changes) in cases.into_iter().enumerate() {
        let logic = Logic::new(move |_| ok(changes.clone()));
        let out = store
            .execute(&request(&format!("w{n}"), Some(1), None), &logic)
            .await;
        assert!(matches!(out, Err(StoreError::Internal(_))), "{n}: {out:?}");
    }
    let f: String = sqlx::query("SELECT fields FROM card WHERE id = 7")
        .fetch_one(store.pool())
        .await
        .unwrap()
        .get(0);
    assert_eq!(serde_json::from_str::<Value>(&f).unwrap(), foreign);
    assert_eq!(count(&store, "card").await, 1);
    assert_eq!(count(&store, "event").await, 0);
    assert_eq!(count(&store, "write_receipt").await, 0);
}

#[tokio::test]
async fn a_decision_links_only_to_another_decision_of_its_plan_without_a_loop() {
    let store = seeded().await;
    // 4 is superseded by 5, which is superseded by 1: linking 1 to 4 or 5 would loop.
    sqlx::query(
        "INSERT INTO decision (id, plan_id, ord, title, body, superseded_by, reopened_at)
           VALUES (1, 1, 3, 'D', 'd', NULL, NULL), (2, 1, 1, 'Older', 'o', 6, 't'),
                  (3, 2, 4, 'Other plan', 'o', NULL, NULL), (4, 1, 5, 'A', 'a', 5, NULL),
                  (5, 1, 6, 'B', 'b', 1, NULL), (6, 1, 2, 'C', 'c', NULL, NULL)",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let link_from = |id, by| {
        vec![
            Change::LinkDecision { id, plan_id: 1, by },
            Change::Event(EventRow {
                kind: "plan".into(),
                project_id: Some(1),
                plan_id: Some(1),
                ..EventRow::default()
            }),
        ]
    };
    let link = |by| link_from(1, by);
    // Decision 2 is superseded already.
    let changes = link_from(2, 6);
    let logic = Logic::new(move |_| ok(changes.clone()));
    let out = store.execute(&request("s2", Some(1), None), &logic).await;
    assert!(matches!(out, Err(StoreError::Internal(_))), "{out:?}");
    for by in [1, 3, 4, 5, 99] {
        let changes = link(by);
        let logic = Logic::new(move |_| ok(changes.clone()));
        let out = store
            .execute(&request(&format!("w{by}"), Some(1), None), &logic)
            .await;
        assert!(matches!(out, Err(StoreError::Internal(_))), "{by}: {out:?}");
    }
    // An older, superseded and reopened decision may supersede it.
    let changes = link(2);
    let logic = Logic::new(move |_| ok(changes.clone()));
    store
        .execute(&request("w2", Some(1), None), &logic)
        .await
        .unwrap();
    let by: Option<i64> = sqlx::query("SELECT superseded_by FROM decision WHERE id = 1")
        .fetch_one(store.pool())
        .await
        .unwrap()
        .get(0);
    assert_eq!(by, Some(2));
}

#[tokio::test]
async fn audit_is_filled_whatever_the_logic_sends() {
    let store = seeded().await;
    let mut f = fields(1, "todo", json!([]));
    f["audit"] = Value::Null;
    create(&store, "w1", vec![("A1", f)]).await;
    let a = store
        .read()
        .await
        .unwrap()
        .card("demo", "A1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(a.fields["audit"]["created_by"], "owner");

    // An import that sends the stored audit back unchanged still records the update.
    let stored = a.fields.clone();
    let changes = vec![Change::UpdateCard {
        id: a.id,
        title: None,
        fields: stored.clone(),
        indexed: vec![],
    }];
    let logic = Logic::new(move |_| ok(changes.clone()));
    let mut req = request("w2", Some(1), Some("A1"));
    req.identity.via = "import".into();
    req.identity.actor = "importer".into();
    store.execute(&req, &logic).await.unwrap();
    let a = store
        .read()
        .await
        .unwrap()
        .card("demo", "A1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(a.fields["audit"]["updated_by"], "importer");
    assert_eq!(a.fields["audit"]["created_by"], "owner");
}

#[tokio::test]
async fn malformed_token_expiry_is_an_invalid_token() {
    let store = seeded().await;
    sqlx::query(
        "INSERT INTO token (id, actor, hash, scope, expires_at, created_at)
           VALUES (6, 'odd', x'06', 'owner', 'never', 't')",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let logic = Logic::new(|_| ok(vec![]));
    let out = store
        .execute(&request("w1", Some(6), None), &logic)
        .await
        .unwrap();
    assert_eq!(out, Outcome::Rejected(Rejection::TokenInvalid));
}

#[tokio::test]
async fn a_rejection_without_an_error_status_is_internal() {
    let store = seeded().await;
    let logic = Logic::new(|_| {
        Err(Reject {
            status: 200,
            code: "odd".into(),
            detail: json!({}),
        })
    });
    let out = store.execute(&request("w1", Some(1), None), &logic).await;
    assert!(matches!(out, Err(StoreError::Internal(_))), "{out:?}");
}

#[tokio::test]
async fn an_update_without_a_stored_creation_pair_keeps_the_last_update_as_creation() {
    let store = seeded().await;
    sqlx::query("INSERT INTO card (id, title, fields) VALUES (5, 'A1', ?1)")
        .bind(fields(1, "todo", json!([])).to_string())
        .execute(store.pool())
        .await
        .unwrap();
    let changes = vec![Change::UpdateCard {
        id: 5,
        title: None,
        fields: fields(1, "doing", json!([])),
        indexed: vec![],
    }];
    let logic = Logic::new(move |_| ok(changes.clone()));
    store
        .execute(&request("w1", Some(1), Some("A1")), &logic)
        .await
        .unwrap();
    let a = store
        .read()
        .await
        .unwrap()
        .card("demo", "A1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(a.fields["audit"]["created_at"], "2026-12-10T08:00:00.000Z");
    assert_eq!(a.fields["audit"]["updated_by"], "owner");
}

#[tokio::test]
async fn a_decision_without_a_success_status_is_internal() {
    let store = seeded().await;
    let logic = Logic::new(|_| {
        let mut d = ok(vec![insert("A1", fields(1, "todo", json!([])))])?;
        d.status = 302;
        Ok(d)
    });
    let out = store.execute(&request("w1", Some(1), None), &logic).await;
    assert!(matches!(out, Err(StoreError::Internal(_))), "{out:?}");
    assert_eq!(count(&store, "card").await, 0);
}

#[tokio::test]
async fn imports_keep_carried_pairs_only_when_they_are_new_text() {
    let store = seeded().await;
    let mut f = fields(1, "todo", json!([]));
    f["audit"] = json!({"created_at": "2026-01-01T00:00:00.000Z", "created_by": "src",
                        "updated_at": "2026-02-01T00:00:00.000Z", "updated_by": "src"});
    let changes = vec![insert("A1", f)];
    let logic = Logic::new(move |_| ok(changes.clone()));
    let mut req = request("w1", Some(1), None);
    req.identity.via = "import".into();
    store.execute(&req, &logic).await.unwrap();
    let a = store
        .read()
        .await
        .unwrap()
        .card("demo", "A1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(a.fields["audit"]["created_by"], "src");

    // A newer carried update pair is kept; a carried creation pair is ignored.
    let mut f = a.fields.clone();
    f["audit"] = json!({"created_at": "2020-01-01T00:00:00.000Z", "created_by": "x",
                        "updated_at": "2026-03-01T00:00:00.000Z", "updated_by": "src2"});
    let changes = vec![Change::UpdateCard {
        id: a.id,
        title: None,
        fields: f,
        indexed: vec![],
    }];
    let logic = Logic::new(move |_| ok(changes.clone()));
    let mut req = request("w2", Some(1), Some("A1"));
    req.identity.via = "import".into();
    store.execute(&req, &logic).await.unwrap();
    let a = store
        .read()
        .await
        .unwrap()
        .card("demo", "A1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        a.fields["audit"],
        json!({"created_at": "2026-01-01T00:00:00.000Z", "created_by": "src",
               "updated_at": "2026-03-01T00:00:00.000Z", "updated_by": "src2"})
    );

    // A time that is not text is replaced by the server pair.
    let mut f = a.fields.clone();
    f["audit"]["updated_at"] = json!(1);
    let changes = vec![Change::UpdateCard {
        id: a.id,
        title: None,
        fields: f,
        indexed: vec![],
    }];
    let logic = Logic::new(move |_| ok(changes.clone()));
    let mut req = request("w3", Some(1), Some("A1"));
    req.identity.via = "import".into();
    req.identity.actor = "importer".into();
    store.execute(&req, &logic).await.unwrap();
    let a = store
        .read()
        .await
        .unwrap()
        .card("demo", "A1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(a.fields["audit"]["updated_by"], "importer");
    assert_ne!(a.fields["audit"]["updated_at"], "2026-03-01T00:00:00.000Z");
}

#[tokio::test]
async fn a_change_without_an_event_is_internal_and_writes_nothing() {
    let store = seeded().await;
    let logic = Logic::new(|_| {
        Ok(Decision {
            changes: vec![insert("A1", fields(1, "todo", json!([])))],
            status: 200,
            response: json!({}),
            claim_hash: None,
        })
    });
    let out = store.execute(&request("w1", Some(1), None), &logic).await;
    assert!(matches!(out, Err(StoreError::Internal(_))), "{out:?}");
    for table in ["card", "event", "write_receipt"] {
        assert_eq!(count(&store, table).await, 0, "{table}");
    }
    // A write that changes nothing stores only its receipt.
    let logic = Logic::new(|_| ok(vec![]));
    let out = store.execute(&request("w2", Some(1), None), &logic).await;
    assert!(
        matches!(&out, Ok(Outcome::Applied { events, .. }) if events.is_empty()),
        "{out:?}"
    );
    assert_eq!(count(&store, "event").await, 0);
    assert_eq!(count(&store, "write_receipt").await, 1);
}

#[tokio::test]
async fn a_failing_event_inbox_or_receipt_insert_rolls_the_whole_write_back() {
    for (table, trigger) in [
        (
            "event",
            "CREATE TRIGGER fail BEFORE INSERT ON event BEGIN SELECT RAISE(ABORT, 'no'); END",
        ),
        (
            "inbox_item",
            "CREATE TRIGGER fail BEFORE INSERT ON inbox_item BEGIN SELECT RAISE(ABORT, 'no'); END",
        ),
        (
            "write_receipt",
            "CREATE TRIGGER fail BEFORE INSERT ON write_receipt BEGIN SELECT RAISE(ABORT, 'no'); END",
        ),
    ] {
        let store = seeded().await;
        sqlx::query(trigger).execute(store.pool()).await.unwrap();
        let logic = Logic::new(|_| {
            ok(vec![
                insert("A1", fields(1, "todo", json!([]))),
                Change::Event(EventRow {
                    kind: "content".into(),
                    project_id: Some(1),
                    card: Some(CardRef::New(0)),
                    ..EventRow::default()
                }),
                Change::Inbox {
                    event: 0,
                    card: CardRef::New(0),
                    seq: 0,
                    kind: "ask".into(),
                    text: "why".into(),
                },
            ])
        });
        let out = store.execute(&request("w1", Some(1), None), &logic).await;
        assert!(
            matches!(out, Err(StoreError::Internal(_))),
            "{table}: {out:?}"
        );
        for t in ["card", "card_index", "event", "inbox_item", "write_receipt"] {
            assert_eq!(
                count(&store, t).await,
                0,
                "{table} trigger left a row in {t}"
            );
        }
    }
}

#[tokio::test]
async fn incoming_edges_bring_their_sources_with_the_workflow_plans_and_decisions() {
    let store = seeded().await;
    create(
        &store,
        "w1",
        vec![
            ("A1", fields(1, "todo", json!([]))),
            ("A2", fields(2, "todo", json!([{"to": 1, "kind": "start"}]))),
            (
                "A3",
                fields(1, "todo", json!([{"to": 1, "kind": "finish"}])),
            ),
        ],
    )
    .await;
    sqlx::query(
        "INSERT INTO decision (plan_id, ord, title, body, card_id) VALUES (2, 1, 't', 'b', 2)",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let mut logic = Logic::new(|_| ok(vec![]));
    logic.reads = ReadPlan {
        incoming: vec![1, 999],
        card_plans: true,
        workflows: true,
        decisions: true,
        ..ReadPlan::default()
    };
    store
        .execute(&request("w2", Some(1), Some("A1")), &logic)
        .await
        .unwrap();
    let snap = logic.seen.lock().unwrap()[0].clone();
    let edge = |from, kind: &str| Edge {
        from,
        to: 1,
        kind: kind.into(),
    };
    assert_eq!(snap.incoming, vec![edge(2, "start"), edge(3, "finish")]);
    let ids: Vec<i64> = snap.cards.iter().map(|c| c.id).collect();
    assert_eq!(ids, [2, 3]);
    assert_eq!(snap.decided, [2]);
    // Card A2 lives in plan 2, so its plan's rows come along.
    assert!(snap.schemas.iter().any(|s| s.plan_id == Some(2)));
    let workflow = snap.workflows.unwrap().default;
    assert_eq!(workflow.name, "deferrable");
    assert!(workflow.states.iter().any(|s| s.key == "todo" && s.initial));
    assert!(
        workflow
            .transitions
            .iter()
            .any(|t| t.from == "todo" && t.to == "deferred")
    );
}

#[tokio::test]
async fn recorded_decisions_supersede_the_last_and_reopening_marks_the_current_one() {
    let store = seeded().await;
    create(&store, "w1", vec![("A1", fields(1, "todo", json!([])))]).await;
    let record = |body: &'static str| {
        Logic::new(move |_| {
            ok(vec![Change::RecordDecision {
                card: 1,
                title: "T".into(),
                body: body.into(),
                at: None,
            }])
        })
    };
    for (id, body) in [("w2", "first"), ("w3", "second")] {
        store
            .execute(&request(id, Some(1), Some("A1")), &record(body))
            .await
            .unwrap();
    }
    let rows: Vec<(i64, i64, Option<i64>)> =
        sqlx::query("SELECT id, ord, superseded_by FROM decision ORDER BY id")
            .fetch_all(store.pool())
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect();
    assert_eq!(rows, [(1, 1, Some(2)), (2, 2, None)]);
    let reopen = Logic::new(|_| ok(vec![Change::ReopenDecisions { card: 1 }]));
    store
        .execute(&request("w4", Some(1), Some("A1")), &reopen)
        .await
        .unwrap();
    let reopened: Vec<i64> = sqlx::query("SELECT id FROM decision WHERE reopened_at IS NOT NULL")
        .fetch_all(store.pool())
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(reopened, [2]);
    let version: i64 = sqlx::query("SELECT version FROM plan WHERE id = 1")
        .fetch_one(store.pool())
        .await
        .unwrap()
        .get(0);
    assert_eq!(version, 4);
}

#[tokio::test]
async fn reopening_without_a_current_decision_keeps_the_plan_version() {
    let store = seeded().await;
    create(&store, "w1", vec![("A1", fields(1, "todo", json!([])))]).await;
    let version = || async {
        sqlx::query("SELECT version FROM plan WHERE id = 1")
            .fetch_one(store.pool())
            .await
            .unwrap()
            .get::<i64, _>(0)
    };
    let before = version().await;
    let reopen = Logic::new(|_| ok(vec![Change::ReopenDecisions { card: 1 }]));
    store
        .execute(&request("w2", Some(1), Some("A1")), &reopen)
        .await
        .unwrap();
    assert_eq!(version().await, before);
}

#[tokio::test]
async fn workflow_and_decisions_load_only_when_asked() {
    let store = seeded().await;
    create(&store, "w1", vec![("A1", fields(1, "todo", json!([])))]).await;
    let logic = Logic::new(|_| ok(vec![]));
    store
        .execute(&request("w2", Some(1), Some("A1")), &logic)
        .await
        .unwrap();
    let snap = logic.seen.lock().unwrap()[0].clone();
    assert!(snap.workflows.is_none());
    assert!(snap.decided.is_empty());
}

#[tokio::test]
async fn a_decision_kept_under_an_earlier_plan_bumps_that_plan_when_reopened() {
    let store = seeded().await;
    create(&store, "w1", vec![("A1", fields(1, "todo", json!([])))]).await;
    let record = Logic::new(|_| {
        ok(vec![Change::RecordDecision {
            card: 1,
            title: "T".into(),
            body: "b".into(),
            at: None,
        }])
    });
    store
        .execute(&request("w2", Some(1), Some("A1")), &record)
        .await
        .unwrap();
    sqlx::query("UPDATE card SET fields = json_set(fields, '$.plan.plan_id', 2) WHERE id = 1")
        .execute(store.pool())
        .await
        .unwrap();
    let versions = || async {
        sqlx::query("SELECT version FROM plan ORDER BY id")
            .fetch_all(store.pool())
            .await
            .unwrap()
            .iter()
            .map(|r| r.get::<i64, _>(0))
            .collect::<Vec<_>>()
    };
    let before = versions().await;
    let reopen = Logic::new(|_| ok(vec![Change::ReopenDecisions { card: 1 }]));
    store
        .execute(&request("w3", Some(1), Some("A1")), &reopen)
        .await
        .unwrap();
    let mut expected = before.clone();
    expected[0] += 1;
    assert_eq!(versions().await, expected);
}

#[tokio::test]
async fn an_event_keeps_its_carried_time_only_for_imports() {
    let store = seeded().await;
    let event = Change::Event(EventRow {
        kind: "plan".into(),
        project_id: Some(1),
        at: Some("2020-01-01T00:00:00.000Z".into()),
        ..EventRow::default()
    });
    for (write_id, via) in [("w1", "cli"), ("w2", "import")] {
        let event = event.clone();
        let logic = Logic::new(move |_| ok(vec![event.clone()]));
        let mut req = request(write_id, Some(1), None);
        req.identity.via = via.into();
        store.execute(&req, &logic).await.unwrap();
    }
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT e.via, e.created_at FROM event e ORDER BY e.id")
            .fetch_all(store.pool())
            .await
            .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].0, "cli");
    assert_ne!(rows[0].1, "2020-01-01T00:00:00.000Z");
    assert_eq!(
        rows[1],
        ("import".into(), "2020-01-01T00:00:00.000Z".into())
    );
}

#[tokio::test]
async fn a_recorded_decision_keeps_its_carried_time_only_for_imports() {
    let store = seeded().await;
    create(&store, "w1", vec![("A1", fields(1, "todo", json!([])))]).await;
    for (write_id, via) in [("w2", "cli"), ("w3", "import")] {
        let logic = Logic::new(|_| {
            ok(vec![Change::RecordDecision {
                card: 1,
                title: "T".into(),
                body: "b".into(),
                at: Some("2020-01-01T00:00:00.000Z".into()),
            }])
        });
        let mut req = request(write_id, Some(1), Some("A1"));
        req.identity.via = via.into();
        store.execute(&req, &logic).await.unwrap();
    }
    let times: Vec<(String,)> =
        sqlx::query_as("SELECT decided_at FROM decision WHERE card_id = 1 ORDER BY id")
            .fetch_all(store.pool())
            .await
            .unwrap();
    assert_eq!(times.len(), 2);
    assert_ne!(times[0].0, "2020-01-01T00:00:00.000Z");
    assert_eq!(times[1].0, "2020-01-01T00:00:00.000Z");
}
