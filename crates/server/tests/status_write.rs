use cardplan_core::module::Registry;
use cardplan_server::app::secret::{Secret, claim_hash};
use cardplan_server::app::status;
use cardplan_server::app::write::{App, Incoming, prepare};
use cardplan_server::store::{
    AdminStore, Identity, Outcome, ReadStore, Reads, Rejection, Route, SqliteStore, WriteRequest,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

fn temp_db() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "cardplan-status-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("db.sqlite")
}

const OWNER: i64 = 1;
const SESSION: i64 = 2;

fn card_sql(id: i64, code: &str, plan: i64, ty: &str, state: &str, links: Value) -> String {
    let fields = json!({
        "code": {"_v": 1, "value": code},
        "plan": {"_v": 1, "project_id": 1, "plan_id": plan, "lane": "1", "phase": null},
        "type": {"_v": 1, "name": ty},
        "workflow": {"_v": 1, "state": state},
        "lifecycle": {"_v": 1, "archived_at": null, "merged_into": null},
        "links": {"_v": 1, "items": links},
        "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}
    });
    format!("INSERT INTO card (id, title, fields) VALUES ({id}, 'Card {code}', '{fields}')")
}

/// Project `demo`: plan p1 (merge workflow) and p2 (deferrable). Owner token 1, session
/// token 2 bound to p1. Cards: A1 (todo), A2 (todo, starts after A1), A3 (todo, finishes
/// after decision D1), D1 (decision card in p2, todo).
async fn seeded() -> (App<SqliteStore>, Registry) {
    let store = SqliteStore::open(&temp_db(), Duration::from_secs(5))
        .await
        .unwrap();
    store.migrate().await.unwrap();
    let types = json!({"types": {
        "code": {"schemas": [], "handled_by": "session", "finish_targets": ["decide"]},
        "decide": {"schemas": []}
    }});
    let mut sql = vec![
        "INSERT INTO project (id, slug, name, created_at) VALUES (1, 'demo', 'Demo', 't')".into(),
        "INSERT INTO plan (id, project_id, slug, title, workflow_id, created_at, updated_at)
           VALUES (1, 1, 'p1', 'P1', 1, 't', 't'), (2, 1, 'p2', 'P2', 2, 't', 't')"
            .into(),
        "INSERT INTO plan_workflow (plan_id, type, workflow_id)
           SELECT p.id, t.column1, w.id FROM plan p, workflow w,
                  (VALUES ('code', 1, 'merge-pr'), ('code', 2, 'deferrable-pr'),
                          ('decide', 2, 'deferrable-decide')) t
            WHERE p.id = t.column2 AND w.name = t.column3"
            .into(),
        "INSERT INTO token (id, actor, hash, scope, created_at) VALUES
           (1, 'owner', x'01', 'owner', 't'), (2, 'sess', x'02', 'session', 't')"
            .into(),
        "INSERT INTO token_scope (token_id, project_id, plan_id) VALUES (2, 1, 1)".into(),
        format!(
            "INSERT INTO schema_def (project_id, plan_id, name, body, updated_at)
               VALUES (1, NULL, 'type', '{types}', 't')"
        ),
        card_sql(1, "A1", 1, "code", "todo", json!([])),
        card_sql(
            2,
            "A2",
            1,
            "code",
            "todo",
            json!([{"to": 1, "kind": "start"}]),
        ),
        card_sql(
            3,
            "A3",
            1,
            "code",
            "todo",
            json!([{"to": 4, "kind": "finish"}]),
        ),
        card_sql(4, "D1", 2, "decide", "todo", json!([])),
    ];
    // The derived index the store keeps for links.
    sql.push(
        "INSERT INTO card_index (card_id, path, value) VALUES
           (2, 'links.start', '1'), (3, 'links.finish', '4')"
            .into(),
    );
    for s in sql {
        sqlx::query(sqlx::AssertSqlSafe(s))
            .execute(store.pool())
            .await
            .unwrap();
    }
    let secret = Secret::new("status-test-secret-".repeat(2)).unwrap();
    (App::new(store, secret), Registry::new(vec![], &[]).unwrap())
}

fn request(write_id: &str, token: i64, code: &str, body: Value) -> WriteRequest {
    let path = format!("/api/v1/cards/demo/{code}/status");
    prepare(Incoming {
        write_id: Some(write_id),
        identity: Identity {
            token_id: Some(token),
            via: "cli".into(),
            actor: if token == OWNER { "owner" } else { "sess" }.into(),
        },
        route: Route {
            project: Some("demo".into()),
            card: Some(code.into()),
            plan: None,
            inbox: None,
            reservation: None,
        },
        method: "POST",
        path_and_query: &path,
        body: body.to_string().into_bytes(),
    })
    .unwrap()
}

async fn send(
    app: &App<SqliteStore>,
    registry: &Registry,
    write_id: &str,
    token: i64,
    code: &str,
    body: Value,
) -> Outcome {
    status::write(app, registry, &request(write_id, token, code, body))
        .await
        .unwrap()
}

fn applied(out: Outcome) -> Value {
    match out {
        Outcome::Applied { response, .. } => response,
        other => panic!("not applied: {other:?}"),
    }
}

fn refused(out: Outcome) -> (u16, String, Value) {
    match out {
        Outcome::Rejected(r) => (r.status(), r.code().to_owned(), r.detail()),
        other => panic!("not refused: {other:?}"),
    }
}

async fn card(app: &App<SqliteStore>, code: &str) -> Value {
    app.store()
        .read()
        .await
        .unwrap()
        .card("demo", code)
        .await
        .unwrap()
        .unwrap()
        .fields
}

async fn count(app: &App<SqliteStore>, sql: &'static str) -> i64 {
    sqlx::query(sql)
        .fetch_one(app.store().pool())
        .await
        .unwrap()
        .get(0)
}

fn hex_sha256(s: &str) -> String {
    Sha256::digest(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[tokio::test]
async fn a_session_claims_a_ready_card_and_keeps_writing_with_its_claim() {
    let (app, reg) = seeded().await;
    let body = json!({"to": "doing", "ifVersion": {"workflow": 1}});
    let out = applied(send(&app, &reg, "w1", SESSION, "A1", body).await);
    let claim = out["claimId"].as_str().unwrap().to_owned();
    assert_eq!(claim, app.secret().claim_id("w1"));
    assert_eq!(
        out["versions"],
        json!({"lifecycle": 1, "links": 1, "plan": 1, "title": 1, "type": 1, "workflow": 2})
    );
    let fields = card(&app, "A1").await;
    assert_eq!(fields["workflow"]["state"], "doing");
    assert_eq!(
        fields["workflow"]["claim_hash"],
        hex_sha256(&claim).as_str()
    );
    let receipt: Option<Vec<u8>> =
        sqlx::query("SELECT claim_hash FROM write_receipt WHERE write_id = 'w1'")
            .fetch_one(app.store().pool())
            .await
            .unwrap()
            .get(0);
    assert_eq!(receipt, Some(claim_hash(&claim)));
    let event = sqlx::query("SELECT kind, from_state, to_state, card_id FROM event")
        .fetch_one(app.store().pool())
        .await
        .unwrap();
    let event: (String, String, String, i64) =
        (event.get(0), event.get(1), event.get(2), event.get(3));
    assert_eq!(event, ("status".into(), "todo".into(), "doing".into(), 1));

    // Without the claim the card is someone else's.
    let review = json!({"to": "review", "pr": 7, "ifVersion": {"workflow": 2}});
    let (status, code, _) = refused(send(&app, &reg, "w2", SESSION, "A1", review.clone()).await);
    assert_eq!((status, code.as_str()), (409, "already_claimed"));

    let mut with_claim = review;
    with_claim["claimId"] = json!(claim);
    let out = applied(send(&app, &reg, "w3", SESSION, "A1", with_claim).await);
    assert_eq!(out.get("claimId"), None);
    assert_eq!(card(&app, "A1").await["workflow"]["pr"], 7);
    let receipt: Option<Vec<u8>> =
        sqlx::query("SELECT claim_hash FROM write_receipt WHERE write_id = 'w3'")
            .fetch_one(app.store().pool())
            .await
            .unwrap()
            .get(0);
    assert_eq!(receipt, None);
}

#[tokio::test]
async fn a_card_waiting_on_its_start_links_is_not_ready() {
    let (app, reg) = seeded().await;
    let body = json!({"to": "doing", "ifVersion": {"workflow": 1}});
    let (status, code, detail) = refused(send(&app, &reg, "w1", SESSION, "A2", body).await);
    assert_eq!((status, code.as_str()), (422, "not_ready"));
    assert_eq!(detail["cards"][0]["ref"], "demo/A1");
    assert_eq!(count(&app, "SELECT count(*) FROM write_receipt").await, 0);
}

#[tokio::test]
async fn a_decision_card_records_and_reopens_its_decision_and_opens_the_gate() {
    let (app, reg) = seeded().await;
    let force =
        |to: &str, v: i64| json!({"to": to, "pr": 9, "force": true, "ifVersion": {"workflow": v}});
    applied(send(&app, &reg, "w1", OWNER, "A3", force("review", 1)).await);
    let merge = json!({"to": "merged", "ifVersion": {"workflow": 2}});
    let (status, code, detail) = refused(send(&app, &reg, "w2", OWNER, "A3", merge.clone()).await);
    assert_eq!((status, code.as_str()), (422, "gate_open"));
    assert_eq!(detail["cards"][0]["ref"], "demo/D1");

    let decide = json!({"to": "done", "note": "use the plain store", "force": true,
                        "ifVersion": {"workflow": 1}});
    applied(send(&app, &reg, "w3", OWNER, "D1", decide).await);
    let row = sqlx::query("SELECT title, body, card_id, plan_id, ord FROM decision")
        .fetch_one(app.store().pool())
        .await
        .unwrap();
    let row: (String, String, i64, i64, i64) =
        (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4));
    assert_eq!(
        row,
        ("Card D1".into(), "use the plain store".into(), 4, 2, 1)
    );
    assert_eq!(
        count(&app, "SELECT version FROM plan WHERE id = 2").await,
        2
    );

    applied(send(&app, &reg, "w4", OWNER, "A3", merge).await);
    assert_eq!(card(&app, "A3").await["workflow"]["state"], "merged");

    let reopen = json!({"to": "todo", "force": true, "ifVersion": {"workflow": 2}});
    applied(send(&app, &reg, "w5", OWNER, "D1", reopen).await);
    assert_eq!(
        count(
            &app,
            "SELECT count(*) FROM decision WHERE reopened_at IS NOT NULL"
        )
        .await,
        1
    );
    assert_eq!(
        count(&app, "SELECT version FROM plan WHERE id = 2").await,
        3
    );
}

#[tokio::test]
async fn todo_and_ask_items_join_the_event_and_an_unchanged_write_stores_only_a_receipt() {
    let (app, reg) = seeded().await;
    let body = json!({"note": "waiting", "todo": ["check it"], "ask": ["which one?"],
                      "ifVersion": {"workflow": 1}});
    applied(send(&app, &reg, "w1", OWNER, "A1", body).await);
    let items: Vec<(String, String, i64)> = sqlx::query(
        "SELECT i.kind, i.text, i.seq FROM inbox_item i JOIN event e ON e.id = i.event_id
          ORDER BY i.seq",
    )
    .fetch_all(app.store().pool())
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1), r.get(2)))
    .collect();
    assert_eq!(
        items,
        vec![
            ("todo".into(), "check it".into(), 0),
            ("ask".into(), "which one?".into(), 1)
        ]
    );
    assert_eq!(count(&app, "SELECT count(*) FROM event").await, 1);

    let same = json!({"note": "waiting", "ifVersion": {"workflow": 2}});
    let out = applied(send(&app, &reg, "w2", OWNER, "A1", same).await);
    assert_eq!(out["versions"]["workflow"], 2);
    assert_eq!(count(&app, "SELECT count(*) FROM event").await, 1);
    assert_eq!(count(&app, "SELECT count(*) FROM write_receipt").await, 2);
}

#[tokio::test]
async fn malformed_bodies_and_missing_versions_are_refused() {
    let (app, reg) = seeded().await;
    for (body, status, code) in [
        (json!([]), 422, "field_invalid"),
        (
            json!({"to": 3, "ifVersion": {"workflow": 1}}),
            422,
            "field_invalid",
        ),
        (
            json!({"to": "doing", "extra": 1, "ifVersion": {"workflow": 1}}),
            422,
            "field_invalid",
        ),
        (json!({"to": "doing"}), 400, "if_version_missing"),
        (
            json!({"to": "doing", "ifVersion": {"workflow": 5}}),
            409,
            "version_conflict",
        ),
    ] {
        let out = send(&app, &reg, "w1", OWNER, "A1", body.clone()).await;
        let (s, c, _) = refused(out);
        assert_eq!((s, c.as_str()), (status, code), "{body}");
    }
    let raw = WriteRequest {
        body: b"{not json".to_vec(),
        ..request("w9", OWNER, "A1", json!({}))
    };
    let out = status::write(&app, &reg, &raw).await.unwrap();
    assert!(matches!(out, Outcome::Rejected(Rejection::Logic(ref r)) if r.code == "field_invalid"));
}

#[tokio::test]
async fn a_replayed_claim_write_returns_the_same_claim() {
    let (app, reg) = seeded().await;
    let body = json!({"to": "doing", "ifVersion": {"workflow": 1}});
    let first = applied(send(&app, &reg, "w1", SESSION, "A1", body.clone()).await);
    let again = send(&app, &reg, "w1", SESSION, "A1", body).await;
    let Outcome::Replayed(receipt) = again else {
        panic!("not replayed: {again:?}");
    };
    assert_eq!(receipt.response, first);
    assert_eq!(count(&app, "SELECT count(*) FROM event").await, 1);
}

#[tokio::test]
async fn the_event_records_every_version_after_the_write_and_the_flags() {
    let (app, reg) = seeded().await;
    let body = json!({"to": "review", "pr": 3, "force": true, "ifVersion": {"workflow": 1}});
    let out = applied(send(&app, &reg, "w1", OWNER, "A1", body).await);
    let row = sqlx::query("SELECT versions, flags FROM event")
        .fetch_one(app.store().pool())
        .await
        .unwrap();
    let versions: Value = serde_json::from_str(&row.get::<String, _>(0)).unwrap();
    let flags: Value = serde_json::from_str(&row.get::<String, _>(1)).unwrap();
    assert_eq!(versions, out["versions"]);
    assert_eq!(versions["plan"], 1);
    assert_eq!(versions["workflow"], 2);
    assert_eq!(flags, json!({"force": true}));
}

#[tokio::test]
async fn a_session_may_not_force() {
    let (app, reg) = seeded().await;
    let body = json!({"to": "doing", "force": true, "ifVersion": {"workflow": 1}});
    let (status, code, _) = refused(send(&app, &reg, "w1", SESSION, "A1", body).await);
    assert_eq!((status, code.as_str()), (403, "out_of_scope"));
}

#[tokio::test]
async fn a_decision_without_a_note_is_refused() {
    let (app, reg) = seeded().await;
    let body = json!({"to": "done", "force": true, "ifVersion": {"workflow": 1}});
    let (status, code, _) = refused(send(&app, &reg, "w1", OWNER, "D1", body).await);
    assert_eq!((status, code.as_str()), (422, "decision_empty"));
    assert_eq!(count(&app, "SELECT count(*) FROM decision").await, 0);
}

#[tokio::test]
async fn a_decision_done_again_after_reopening_supersedes_and_the_gate_follows_it() {
    let (app, reg) = seeded().await;
    let done = |note: &str, v: i64| json!({"to": "done", "note": note, "force": true, "ifVersion": {"workflow": v}});
    let reopen = |v: i64| json!({"to": "todo", "force": true, "ifVersion": {"workflow": v}});
    applied(send(&app, &reg, "w1", OWNER, "D1", done("first", 1)).await);
    applied(send(&app, &reg, "w2", OWNER, "D1", reopen(2)).await);
    let review = json!({"to": "review", "pr": 9, "force": true, "ifVersion": {"workflow": 1}});
    applied(send(&app, &reg, "w3", OWNER, "A3", review).await);
    let merge = json!({"to": "merged", "ifVersion": {"workflow": 2}});
    let (_, code, _) = refused(send(&app, &reg, "w4", OWNER, "A3", merge.clone()).await);
    assert_eq!(code, "gate_open");

    applied(send(&app, &reg, "w5", OWNER, "D1", done("second", 3)).await);
    let rows: Vec<(i64, Option<i64>)> =
        sqlx::query("SELECT ord, superseded_by FROM decision ORDER BY id")
            .fetch_all(app.store().pool())
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
    assert_eq!(rows, [(1, Some(2)), (2, None)]);
    applied(send(&app, &reg, "w6", OWNER, "A3", merge).await);
}

#[tokio::test]
async fn version_refusals_carry_their_keys_and_the_current_versions() {
    let (app, reg) = seeded().await;
    let missing = json!({"to": "doing"});
    let (_, _, detail) = refused(send(&app, &reg, "w1", OWNER, "A1", missing).await);
    assert_eq!(detail["keys"], json!(["workflow"]));
    let stale = json!({"to": "doing", "ifVersion": {"workflow": 5}});
    let (_, _, detail) = refused(send(&app, &reg, "w2", OWNER, "A1", stale).await);
    assert_eq!(
        detail["mismatches"],
        json!([{"key": "workflow", "expected": 5, "actual": 1}])
    );
    assert_eq!(detail["versions"]["workflow"], 1);
}

#[tokio::test]
async fn a_plan_bound_session_sees_cards_of_other_plans_only_as_hidden() {
    let (app, reg) = seeded().await;
    let doing = json!({"to": "doing", "ifVersion": {"workflow": 1}});
    let out = applied(send(&app, &reg, "w1", SESSION, "A3", doing).await);
    let claim = out["claimId"].as_str().unwrap().to_owned();
    let review = json!({"to": "review", "pr": 9, "claimId": claim, "ifVersion": {"workflow": 2}});
    applied(send(&app, &reg, "w2", SESSION, "A3", review).await);
    let merge = json!({"to": "merged", "claimId": claim, "ifVersion": {"workflow": 3}});
    let (_, code, detail) = refused(send(&app, &reg, "w3", SESSION, "A3", merge).await);
    assert_eq!(code, "gate_open");
    assert_eq!(detail["cards"], json!([{"hidden": true, "kind": "finish"}]));
}

#[tokio::test]
async fn a_failed_insert_rolls_back_the_card_and_the_event() {
    let (app, reg) = seeded().await;
    sqlx::query(
        "CREATE TRIGGER fail BEFORE INSERT ON inbox_item BEGIN SELECT RAISE(ABORT, 'no'); END",
    )
    .execute(app.store().pool())
    .await
    .unwrap();
    let body = json!({"to": "doing", "todo": ["x"], "ifVersion": {"workflow": 1}});
    let out = status::write(&app, &reg, &request("w1", OWNER, "A1", body)).await;
    assert!(out.is_err(), "{out:?}");
    assert_eq!(card(&app, "A1").await["workflow"]["state"], "todo");
    assert_eq!(count(&app, "SELECT count(*) FROM event").await, 0);
    assert_eq!(count(&app, "SELECT count(*) FROM write_receipt").await, 0);
}

#[tokio::test]
async fn field_paths_escape_their_keys() {
    let (app, reg) = seeded().await;
    let body = json!({"to": "doing", "ifVersion": {"a/b~c": "x"}});
    let (_, code, detail) = refused(send(&app, &reg, "w1", OWNER, "A1", body).await);
    assert_eq!(code, "field_invalid");
    assert_eq!(detail["path"], "/ifVersion/a~1b~0c");
}

#[tokio::test]
async fn a_recorded_decision_takes_the_time_of_its_event() {
    let (app, reg) = seeded().await;
    let body = json!({"to": "done", "note": "n", "force": true, "ifVersion": {"workflow": 1}});
    applied(send(&app, &reg, "w1", OWNER, "D1", body).await);
    let row = sqlx::query("SELECT d.decided_at, e.created_at FROM decision d, event e")
        .fetch_one(app.store().pool())
        .await
        .unwrap();
    let (decided, at): (String, String) = (row.get(0), row.get(1));
    assert_eq!(decided, at);
    assert!(at.ends_with('Z') && at.len() == "2026-12-11T06:06:04.123Z".len());
}

#[tokio::test]
async fn todo_and_ask_items_must_hold_text_no_longer_than_a_note() {
    let (app, reg) = seeded().await;
    let long = "字".repeat(cardplan_core::module::NOTE_MAX_LENGTH as usize + 1);
    let max = cardplan_core::module::NOTE_MAX_LENGTH;
    let required = |p: &str| json!({"path": p, "reason": "required"});
    for (id, body, path, error) in [
        (
            "w1a",
            json!({"todo": [""], "ifVersion": {"workflow": 1}}),
            "/todo/0",
            required("/todo/0"),
        ),
        (
            "w1b",
            json!({"ask": ["ok", "  "], "ifVersion": {"workflow": 1}}),
            "/ask/1",
            required("/ask/1"),
        ),
        (
            "w1c",
            json!({"todo": [long], "ifVersion": {"workflow": 1}}),
            "/todo/0",
            json!({"path": "/todo/0", "reason": "too_long", "max": max}),
        ),
    ] {
        let (status, code, detail) = refused(send(&app, &reg, id, OWNER, "A1", body).await);
        assert_eq!((status, code.as_str()), (422, "field_invalid"));
        assert_eq!(detail["path"], path);
        assert_eq!(detail["errors"], json!([error]));
    }
    let fits = "字".repeat(cardplan_core::module::NOTE_MAX_LENGTH as usize);
    applied(
        send(
            &app,
            &reg,
            "w2",
            OWNER,
            "A1",
            json!({"todo": [fits], "ifVersion": {"workflow": 1}}),
        )
        .await,
    );
}

#[tokio::test]
async fn every_field_refusal_names_its_path_and_reason() {
    let (app, reg) = seeded().await;
    for (id, body, path, reason) in [
        (
            "w1",
            json!({"to": "doing", "extra": 1, "ifVersion": {"workflow": 1}}),
            "/extra",
            "unknown",
        ),
        (
            "w2",
            json!({"to": 3, "ifVersion": {"workflow": 1}}),
            "/to",
            "invalid",
        ),
        (
            "w3",
            json!({"to": "review", "pr": 0, "ifVersion": {"workflow": 1}}),
            "/pr",
            "invalid",
        ),
        (
            "w4",
            json!({"to": "review", "pr": -2, "ifVersion": {"workflow": 1}}),
            "/pr",
            "invalid",
        ),
    ] {
        let (status, code, detail) = refused(send(&app, &reg, id, OWNER, "A1", body).await);
        assert_eq!((status, code.as_str()), (422, "field_invalid"));
        assert_eq!(detail["path"], path);
        assert_eq!(detail["errors"], json!([{"path": path, "reason": reason}]));
    }
}

#[tokio::test]
async fn a_route_without_a_card_is_missing_or_out_of_scope() {
    let (app, reg) = seeded().await;
    let body = json!({"to": "doing", "ifVersion": {"workflow": 1}});
    for (id, token, status, code) in [
        ("w1", OWNER, 404, "not_found"),
        ("w2", SESSION, 403, "out_of_scope"),
    ] {
        let mut req = request(id, token, "A1", body.clone());
        req.route.card = None;
        let out = status::write(&app, &reg, &req).await.unwrap();
        let (s, c, _) = refused(out);
        assert_eq!((s, c.as_str()), (status, code));
    }
}

#[tokio::test]
async fn an_archived_plan_takes_no_status_writes_but_replays_still_answer() {
    let (app, reg) = seeded().await;
    let body = json!({"to": "doing", "ifVersion": {"workflow": 1}});
    let first = applied(send(&app, &reg, "w1", OWNER, "A1", body.clone()).await);
    sqlx::query("UPDATE plan SET status = 'archived' WHERE id = 1")
        .execute(app.store().pool())
        .await
        .unwrap();
    for (key, code) in [("w2", "A2"), ("w3", "A1")] {
        let body = json!({"note": "n", "ifVersion": {"workflow": 1}});
        let (status, code, _) = refused(send(&app, &reg, key, OWNER, code, body).await);
        assert_eq!((status, code.as_str()), (422, "plan_archived"));
    }
    // Even a write that would change nothing.
    let same = json!({"to": "todo", "ifVersion": {"workflow": 1}});
    let (status, code, _) = refused(send(&app, &reg, "w7", OWNER, "A2", same).await);
    assert_eq!((status, code.as_str()), (422, "plan_archived"));
    // Scope refusals come first: a session outside its plans, or asking for force.
    let (status, _, _) = refused(send(&app, &reg, "w4", SESSION, "D1", json!({})).await);
    assert_eq!(status, 403);
    let forced = json!({"to": "doing", "force": true, "ifVersion": {"workflow": 1}});
    let (status, _, _) = refused(send(&app, &reg, "w5", SESSION, "A2", forced).await);
    assert_eq!(status, 403);
    let skipped = json!({"to": "doing", "ignoreGates": true, "ifVersion": {"workflow": 1}});
    let (status, _, _) = refused(send(&app, &reg, "w8", SESSION, "A2", skipped).await);
    assert_eq!(status, 403);
    // A session in scope learns the plan is archived.
    let note = json!({"note": "n", "ifVersion": {"workflow": 1}});
    let (status, code, _) = refused(send(&app, &reg, "w6", SESSION, "A2", note).await);
    assert_eq!((status, code.as_str()), (422, "plan_archived"));
    match send(&app, &reg, "w1", OWNER, "A1", body).await {
        Outcome::Replayed(receipt) => assert_eq!(receipt.response, first),
        other => panic!("not replayed: {other:?}"),
    }
}

#[tokio::test]
async fn a_type_listing_an_undefined_schema_refuses_status_writes() {
    let (app, reg) = seeded().await;
    let types = json!({"types": {
        "code": {"schemas": ["later"], "handled_by": "session", "finish_targets": ["decide"]},
        "decide": {"schemas": []}
    }});
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE schema_def SET body = '{types}' WHERE name = 'type' AND plan_id IS NULL"
    )))
    .execute(app.store().pool())
    .await
    .unwrap();
    // A plan layer alone does not define it.
    sqlx::query(
        r#"INSERT INTO schema_def (project_id, plan_id, name, body, updated_at)
             VALUES (1, 1, 'later', '{"properties": {}}', 't')"#,
    )
    .execute(app.store().pool())
    .await
    .unwrap();
    let body = json!({"to": "doing", "ifVersion": {"workflow": 1}});
    let (status, code, detail) = refused(send(&app, &reg, "w1", OWNER, "A1", body).await);
    assert_eq!((status, code.as_str()), (422, "schema_incompatible"));
    assert_eq!(
        detail,
        json!({"issues": [{"reason": "unknown_schema", "detail": "later",
                           "path": "/types/code/schemas/0"}]})
    );
    // Scope comes first: a session may not force.
    let force = json!({"to": "doing", "force": true, "ifVersion": {"workflow": 1}});
    let (status, code, _) = refused(send(&app, &reg, "w2", SESSION, "A1", force).await);
    assert_eq!((status, code.as_str()), (403, "out_of_scope"));
    // A type from the plan's own layer: the issue names no plan.
    for sql in [
        r#"INSERT INTO schema_def (project_id, plan_id, name, body, updated_at)
             VALUES (1, 1, 'type', '{"types": {"local": {"schemas": ["nope"]}}}', 't')"#,
        r#"UPDATE card SET fields = json_set(fields, '$.type.name', 'local') WHERE id = 1"#,
    ] {
        sqlx::query(sql).execute(app.store().pool()).await.unwrap();
    }
    let body = json!({"to": "doing", "ifVersion": {"workflow": 1}});
    let (status, _, detail) = refused(send(&app, &reg, "w3", OWNER, "A1", body).await);
    assert_eq!(status, 422);
    assert_eq!(
        detail,
        json!({"issues": [{"reason": "unknown_schema", "detail": "nope",
                           "path": "/types/local/schemas/0"}]})
    );
    assert_eq!(card(&app, "A1").await["workflow"]["state"], "todo");
    assert_eq!(count(&app, "SELECT count(*) FROM event").await, 0);
}
