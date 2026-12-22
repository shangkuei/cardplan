use cardplan_core::module::Caller;
use cardplan_core::workflow::{RuleDef, Workflow};
use cardplan_server::app::{secret::Secret, start};
use cardplan_server::store::{
    AdminStore, CardHead, Edge, ReadStore, Reads, SqliteStore, StoreError, index_rows,
};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Row};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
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

async fn exec(store: &SqliteStore, sql: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(store.pool())
        .await
        .unwrap();
}

/// Projects `demo` (plans 1, 2) and `other` (plan 3).
async fn seeded() -> SqliteStore {
    let store = store_at(&temp_db()).await;
    exec(
        &store,
        "INSERT INTO project (id, slug, name, created_at) VALUES (1, 'demo', 'Demo', 't'),
           (2, 'other', 'Other', 't');
         INSERT INTO plan (id, project_id, slug, title, workflow_id, created_at, updated_at)
           VALUES (1, 1, 'p1', 'P1', 2, 't', 't'), (2, 1, 'p2', 'P2', 1, 't', 't'),
                  (3, 2, 'p3', 'P3', 2, 't', 't');",
    )
    .await;
    store
}

fn fields(project: i64, plan: i64, state: &str, links: Value) -> Value {
    json!({
        "code": {"_v": 1, "value": "X"},
        "plan": {"_v": 1, "project_id": project, "plan_id": plan, "lane": "1", "phase": null},
        "type": {"_v": 1, "name": "code"},
        "workflow": {"_v": 1, "state": state},
        "lifecycle": {"_v": 1, "archived_at": null, "merged_into": null},
        "links": {"_v": 1, "items": links},
        "audit": {"updated_at": "2026-12-10T08:00:00.000Z"},
        "demo": {"_v": 1, "effort": 2, "tags": ["a", "b", "a"]}
    })
}

async fn put_card(store: &SqliteStore, id: i64, code: &str, mut fields: Value) {
    fields["code"] = json!({"_v": 1, "value": code});
    sqlx::query("INSERT INTO card (id, title, fields) VALUES (?1, ?2, ?3)")
        .bind(id)
        .bind(format!("Card {code}"))
        .bind(fields.to_string())
        .execute(store.pool())
        .await
        .unwrap();
}

fn indexed(_: &CardHead) -> Vec<String> {
    vec!["demo.effort".into(), "demo.tags".into()]
}

#[tokio::test]
async fn migrations_run_from_empty_with_all_tables_and_no_pragma() {
    let store = store_at(&temp_db()).await;
    let tables: i64 = sqlx::query(
        "SELECT count(*) FROM sqlite_schema WHERE type = 'table'
           AND name NOT LIKE 'sqlite_%' AND name NOT LIKE '_sqlx_%'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap()
    .get(0);
    assert_eq!(tables, 25);
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../migrations/sqlite");
    for entry in std::fs::read_dir(dir).unwrap() {
        let sql = std::fs::read_to_string(entry.unwrap().path()).unwrap();
        assert!(!sql.to_uppercase().contains("PRAGMA"));
    }
    // Running again is a no-op.
    assert!(!store.migrate().await.unwrap());
}

fn rules(stored: &str) -> Vec<RuleDef> {
    let list: Vec<Value> = serde_json::from_str(stored).unwrap();
    list.iter()
        .map(|r| RuleDef::from_json(r).unwrap())
        .collect()
}

#[tokio::test]
async fn seeded_workflows_match_the_core_builtins() {
    let store = store_at(&temp_db()).await;
    for wf in Workflow::builtins() {
        let states: Vec<(String, String, String, bool, Vec<RuleDef>)> = sqlx::query(
            "SELECT s.key, s.label, s.class, s.is_initial, s.rules FROM workflow_state s
               JOIN workflow w ON w.id = s.workflow_id WHERE w.name = ?1 ORDER BY s.ord",
        )
        .bind(wf.name())
        .fetch_all(store.pool())
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), rules(r.get(4))))
        .collect();
        let want: Vec<_> = wf
            .states()
            .iter()
            .map(|s| {
                let initial = s.key == wf.initial();
                (
                    s.key.clone(),
                    s.label.clone(),
                    s.class.as_str().to_owned(),
                    initial,
                    s.rules.clone(),
                )
            })
            .collect();
        assert_eq!(states, want, "{}", wf.name());
        let mut moves: Vec<(String, String, bool, bool, Vec<RuleDef>)> = sqlx::query(
            "SELECT t.from_key, t.to_key, t.session_ok, t.owner_ok, t.rules FROM workflow_transition t
               JOIN workflow w ON w.id = t.workflow_id WHERE w.name = ?1",
        )
        .bind(wf.name())
        .fetch_all(store.pool())
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), rules(r.get(4))))
        .collect();
        let mut want: Vec<_> = wf
            .transitions()
            .iter()
            .map(|t| {
                (
                    t.from.clone(),
                    t.to.clone(),
                    t.by.contains(&Caller::Session),
                    t.by.contains(&Caller::Owner),
                    t.rules.clone(),
                )
            })
            .collect();
        moves.sort_by_key(|m| (m.0.clone(), m.1.clone()));
        want.sort_by_key(|m| (m.0.clone(), m.1.clone()));
        assert_eq!(moves, want, "{}", wf.name());
    }
}

/// A store with the migrations before `name`, and that migration.
async fn before(name: &str) -> (SqliteStore, String) {
    let store = SqliteStore::open(&temp_db(), TIMEOUT).await.unwrap();
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../migrations/sqlite");
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    files.sort();
    let at = files.iter().position(|f| f.ends_with(name)).unwrap();
    for file in &files[..at] {
        exec(&store, &std::fs::read_to_string(file).unwrap()).await;
    }
    let next = std::fs::read_to_string(&files[at]).unwrap();
    (store, next)
}

#[tokio::test]
async fn behaviours_of_types_become_workflows_and_who_handles_them() {
    let (store, migration) = before("0009_rules_replace_behaviours.sql").await;
    exec(
        &store,
        r#"INSERT INTO workflow (id, name) VALUES (9, 'custom');
           INSERT INTO project (id, slug, name, created_at) VALUES
             (1, 'demo', 'Demo', 't'), (2, 'other', 'Other', 't');
           INSERT INTO plan (id, project_id, slug, title, workflow_id, created_at, updated_at)
             SELECT p.column1, p.column2, p.column3, 'P', w.id, 't', 't' FROM workflow w,
                    (VALUES (1, 1, 'p1', 'merge'), (2, 1, 'p2', 'deferrable'),
                            (3, 1, 'p3', 'custom'), (4, 2, 'x', 'merge')) p
              WHERE w.name = p.column4;
           INSERT INTO plan_workflow (plan_id, type, workflow_id)
             SELECT 2, 'kept', id FROM workflow WHERE name = 'merge';
           INSERT INTO schema_def (project_id, plan_id, name, body, updated_at) VALUES
             (1, NULL, 'type', '{"types": {
               "code": {"schemas": ["extra"], "behaviours": ["pr_on_review"]},
               "a-b.c": {"behaviours": [{"name": "pr_on_review", "settings": {"stage": "review"}}]},
               "decide": {"behaviours": ["decision_on_done"], "preamble": "preamble"},
               "kept": {"behaviours": ["pr_on_review"]},
               "none": {"behaviours": null}, "op": {"schemas": []}, "bad": 3}}', 't'),
             (1, 1, 'type', '{"types": {"local": {"behaviours": ["pr_on_review"]}}}', 't'),
             (1, NULL, 'extra', '{"properties": {"behaviours": {"type": "string"}}}', 't'),
             (2, NULL, 'type', '{"types": 3}', 't');"#,
    )
    .await;
    exec(&store, &migration).await;
    let rows: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT m.plan_id, m.type, w.name FROM plan_workflow m
           JOIN workflow w ON w.id = m.workflow_id ORDER BY m.plan_id, m.type",
    )
    .fetch_all(store.pool())
    .await
    .unwrap();
    let rows: Vec<(i64, &str, &str)> = rows
        .iter()
        .map(|(plan, ty, name)| (*plan, ty.as_str(), name.as_str()))
        .collect();
    // A type without cards takes a workflow with its rule where no built-in has the same
    // states too: plan 1's `decide` and all of plan 3.
    assert_eq!(
        rows,
        [
            (1, "a-b.c", "merge-pr"),
            (1, "code", "merge-pr"),
            (1, "decide", "deferrable-decide"),
            (1, "kept", "merge-pr"),
            (1, "local", "merge-pr"),
            (2, "a-b.c", "deferrable-pr"),
            (2, "code", "deferrable-pr"),
            (2, "decide", "deferrable-decide"),
            (2, "kept", "merge-pr"),
            (3, "a-b.c", "deferrable-pr"),
            (3, "code", "deferrable-pr"),
            (3, "decide", "deferrable-decide"),
            (3, "kept", "deferrable-pr"),
        ]
    );
    // An edit prepared before the move is refused as stale.
    let versions: Vec<i64> = sqlx::query_scalar("SELECT version FROM plan ORDER BY id")
        .fetch_all(store.pool())
        .await
        .unwrap();
    assert_eq!(versions, [2, 2, 2, 1]);
    let bodies: Vec<String> = sqlx::query_scalar("SELECT body FROM schema_def ORDER BY id")
        .fetch_all(store.pool())
        .await
        .unwrap();
    let bodies: Vec<Value> = bodies
        .iter()
        .map(|b| serde_json::from_str(b).unwrap())
        .collect();
    assert_eq!(
        bodies,
        [
            json!({"types": {
                "code": {"schemas": ["extra"], "handled_by": "session"},
                "a-b.c": {"handled_by": "session"},
                "decide": {"preamble": "preamble", "handled_by": "owner"},
                "kept": {"handled_by": "session"},
                "none": {"handled_by": "owner"},
                "op": {"schemas": [], "handled_by": "owner"}, "bad": 3}}),
            json!({"types": {"local": {"handled_by": "session"}}}),
            json!({"properties": {"behaviours": {"type": "string"}}}),
            json!({"types": 3}),
        ]
    );
}

#[tokio::test]
async fn a_type_whose_behaviours_no_built_in_workflow_keeps_stops_the_migration() {
    let (pr, decides) = (r#"["pr_on_review"]"#, r#"["decision_on_done"]"#);
    let at_done = r#"[{"name": "pr_on_review", "settings": {"stage": "done"}}]"#;
    let both = r#"["pr_on_review", "decision_on_done"]"#;
    for (workflow, ty, behaviours, with_card, fails) in [
        ("merge", "decide", decides, true, true),
        ("custom", "code", pr, true, true),
        ("deferrable", "code", both, false, true),
        ("deferrable", "code", at_done, false, true),
        ("deferrable", "code", r#"["carry_over"]"#, false, true),
        ("deferrable", "default", pr, false, true),
        ("deferrable-decide", "code", pr, false, true),
        ("merge-pr", "decide", decides, false, true),
        ("deferrable", "decide", decides, true, false),
        ("merge", "decide", decides, false, false),
        ("merge", "code", "[]", true, false),
    ] {
        let (store, migration) = before("0009_rules_replace_behaviours.sql").await;
        let stored = format!(
            r#"INSERT INTO workflow (id, name) VALUES (9, 'custom');
               INSERT INTO project (id, slug, name, created_at) VALUES (1, 'demo', 'Demo', 't');
               INSERT INTO plan (id, project_id, slug, title, workflow_id, created_at, updated_at)
                 SELECT 1, 1, 'p1', 'P1', id, 't', 't' FROM workflow WHERE name = '{workflow}';
               INSERT INTO schema_def (project_id, plan_id, name, body, updated_at) VALUES
                 (1, NULL, 'type', '{{"types": {{"{ty}": {{"behaviours": {behaviours}}}}}}}', 't');"#
        );
        exec(&store, &stored).await;
        if with_card {
            let card = format!(
                r#"INSERT INTO card (id, code, title, fields) VALUES
                     (1, 'A1', 'A1', '{{"plan": {{"_v": 1, "project_id": 1, "plan_id": 1}},
                       "type": {{"_v": 1, "name": "{ty}"}}, "workflow": {{"_v": 1, "state": "todo"}},
                       "lifecycle": {{"_v": 1}}, "links": {{"_v": 1, "items": []}},
                       "audit": {{"updated_at": "t"}}}}');"#
            );
            exec(&store, &card).await;
        }
        // As `migrate` runs it: in one transaction.
        let mut tx = store.pool().begin().await.unwrap();
        let done = sqlx::raw_sql(sqlx::AssertSqlSafe(migration))
            .execute(&mut *tx)
            .await;
        let case = format!("{workflow} {ty} {behaviours} {with_card}");
        assert_eq!(done.is_err(), fails, "{case}: {done:?}");
        let Err(e) = done else {
            tx.commit().await.unwrap();
            continue;
        };
        assert!(
            e.to_string().contains("workflow_with_the_same_rules"),
            "{e}"
        );
        tx.rollback().await.unwrap();
        let left: (String, i64) =
            sqlx::query_as("SELECT body, (SELECT count(*) FROM plan_workflow) FROM schema_def")
                .fetch_one(store.pool())
                .await
                .unwrap();
        assert!(
            left.0.contains("behaviours") && left.1 == 0,
            "{case}: {left:?}"
        );
        exec(&store, "SELECT is_review FROM workflow_state").await;
    }
}

#[tokio::test]
async fn workflows_by_type_leave_stored_plans_and_cards_on_the_plans_own() {
    let (store, by_type) = before("0008_plan_type_workflows.sql").await;
    exec(
        &store,
        r#"INSERT INTO project (id, slug, name, created_at) VALUES (1, 'demo', 'Demo', 't');
           INSERT INTO plan (id, project_id, slug, title, workflow_id, created_at, updated_at)
             VALUES (1, 1, 'p1', 'P1', 2, 't', 't');
           INSERT INTO card (id, code, title, fields) VALUES
             (1, 'A1', 'A1', '{"plan": {"_v": 1, "project_id": 1, "plan_id": 1},
               "type": {"_v": 1, "name": "code"}, "workflow": {"_v": 1, "state": "done"},
               "lifecycle": {"_v": 1}, "links": {"_v": 1, "items": []},
               "audit": {"updated_at": "t"}}');"#,
    )
    .await;
    exec(&store, &by_type).await;
    let read = store.read().await.unwrap();
    let plans = read.plans(Some("demo")).await.unwrap();
    let names: Vec<_> = plans[0].workflows.iter().collect();
    assert_eq!(names, [(&"default".to_owned(), &"deferrable".to_owned())]);
    let card = read.card("demo", "A1").await.unwrap().unwrap();
    assert_eq!((card.class.as_deref(), card.decides), (Some("done"), false));
}

#[tokio::test]
async fn adding_rules_keeps_stored_workflows_plans_and_their_meaning() {
    let (store, rules) = before("0006_workflow_rules.sql").await;
    exec(
        &store,
        "INSERT INTO workflow (id, name) VALUES (9, 'custom');
         INSERT INTO workflow_state (workflow_id, key, label, class, ord, is_initial) VALUES
           (9, 'todo', 'todo', 'open', 1, 1), (9, 'done', 'done', 'done', 2, 0);
         INSERT INTO workflow_transition (workflow_id, from_key, to_key, session_ok) VALUES
           (9, 'todo', 'done', 0), (9, 'done', 'todo', 1);
         INSERT INTO project (id, slug, name, created_at) VALUES (1, 'demo', 'Demo', 't');
         INSERT INTO plan (id, project_id, slug, title, workflow_id, created_at, updated_at)
           VALUES (1, 1, 'p1', 'P1', 9, 't', 't');",
    )
    .await;
    exec(&store, &rules).await;
    let moves: Vec<(String, bool, bool, String)> = sqlx::query(
        "SELECT t.from_key, t.session_ok, t.owner_ok, t.rules FROM workflow_transition t
           JOIN plan p ON p.workflow_id = t.workflow_id ORDER BY t.from_key",
    )
    .fetch_all(store.pool())
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
    .collect();
    let none = || "[]".to_owned();
    assert_eq!(
        moves,
        [
            ("done".to_owned(), true, true, none()),
            ("todo".to_owned(), false, true, none())
        ]
    );
    let broken = sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(store.pool())
        .await
        .unwrap();
    assert!(broken.is_empty());
}

#[tokio::test]
async fn deciding_workflows_are_those_with_the_rule_on_a_state() {
    let store = store_at(&temp_db()).await;
    exec(
        &store,
        r#"INSERT INTO workflow (id, name) VALUES (90, 'own'), (91, 'other');
           INSERT INTO workflow_state (workflow_id, key, label, class, ord, is_initial, rules) VALUES
             (90, 'todo', 'todo', 'open', 1, 1, '[]'),
             (90, 'done', 'done', 'done', 2, 0,
               '[{"rule": "require_field", "field": "workflow.pr"}, {"rule": "record_decision"}]'),
             (91, 'todo', 'todo', 'open', 1, 1, '[]'),
             (91, 'done', 'done', 'done', 2, 0,
               '[{"rule": "require_field", "field": "record_decision"}]');"#,
    )
    .await;
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT w.name FROM deciding_workflow d JOIN workflow w ON w.id = d.workflow_id
          ORDER BY w.name",
    )
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert_eq!(names, ["deferrable-decide", "own"]);
}

#[tokio::test]
async fn a_short_lock_wait_does_not_bound_opening_a_connection() {
    let path = temp_db();
    // Keep the setup store open, so closing its last connection can't checkpoint meanwhile.
    let _setup = store_at(&path).await;
    let other = SqliteStore::open(&path, Duration::ZERO).await.unwrap();
    assert_eq!(
        other
            .read()
            .await
            .unwrap()
            .card("demo", "A1")
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn reopened_connections_keep_foreign_keys_and_wal() {
    let path = temp_db();
    store_at(&path).await.pool().close().await;
    let store = SqliteStore::open(&path, TIMEOUT).await.unwrap();
    let mode: String = sqlx::query("PRAGMA journal_mode")
        .fetch_one(store.pool())
        .await
        .unwrap()
        .get(0);
    assert_eq!(mode, "wal");
    let fk: i64 = sqlx::query("PRAGMA foreign_keys")
        .fetch_one(store.pool())
        .await
        .unwrap()
        .get(0);
    assert_eq!(fk, 1);
    let wait: i64 = sqlx::query("PRAGMA busy_timeout")
        .fetch_one(store.pool())
        .await
        .unwrap()
        .get(0);
    assert_eq!(wait, TIMEOUT.as_millis() as i64);
    let orphan = sqlx::query(
        "INSERT INTO plan (project_id, slug, title, workflow_id, created_at, updated_at)
           VALUES (99, 's', 't', 1, 't', 't')",
    )
    .execute(store.pool())
    .await;
    assert!(orphan.is_err());
}

#[tokio::test]
async fn generated_columns_follow_fields() {
    let store = seeded().await;
    put_card(&store, 1, "A1", fields(1, 1, "todo", json!([]))).await;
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

    let mut f = fields(1, 1, "review", json!([]));
    f["code"]["value"] = json!("A1");
    f["lifecycle"]["archived_at"] = json!("2026-12-11T00:00:00.000Z");
    sqlx::query("UPDATE card SET fields = ?1 WHERE id = 1")
        .bind(f.to_string())
        .execute(store.pool())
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
        (a.state.as_str(), a.class.as_deref(), a.archived),
        ("review", Some("active"), true)
    );

    // The plan must belong to the card's project.
    let bad = sqlx::query("INSERT INTO card (title, fields) VALUES ('X', ?1)")
        .bind(fields(2, 1, "todo", json!([])).to_string())
        .execute(store.pool())
        .await;
    assert!(bad.is_err());
    // Missing derived values are refused.
    let mut f = fields(1, 1, "todo", json!([]));
    f["audit"] = json!({});
    let bad = sqlx::query("INSERT INTO card (title, fields) VALUES ('Y', ?1)")
        .bind(f.to_string())
        .execute(store.pool())
        .await;
    assert!(bad.is_err());
}

#[tokio::test]
async fn rebuild_writes_the_index_recomputed_from_fields() {
    let store = seeded().await;
    put_card(&store, 1, "A1", fields(1, 1, "todo", json!([]))).await;
    put_card(
        &store,
        2,
        "A2",
        fields(1, 1, "todo", json!([{"to": 1, "kind": "start"}])),
    )
    .await;
    exec(
        &store,
        "INSERT INTO card_index VALUES (1, 'stale.path', 'x');
         INSERT INTO app_meta VALUES ('index_rebuild_pending', '1');",
    )
    .await;
    assert!(store.migrate().await.unwrap());
    store.rebuild_index(&indexed).await.unwrap();
    assert!(!store.migrate().await.unwrap());
    for code in ["A1", "A2"] {
        let c = store
            .read()
            .await
            .unwrap()
            .card("demo", code)
            .await
            .unwrap()
            .unwrap();
        let rows = store.read().await.unwrap().index_of(c.id).await.unwrap();
        assert_eq!(rows, index_rows(&c.fields, &indexed(&c)));
    }
    let rows: Vec<_> = store
        .read()
        .await
        .unwrap()
        .index_of(2)
        .await
        .unwrap()
        .into_iter()
        .map(|r| format!("{}={}", r.path, r.value))
        .collect();
    assert_eq!(
        rows,
        [
            "demo.effort=2",
            "demo.tags=a",
            "demo.tags=b",
            "links.start=1",
            "plan.lane=1"
        ]
    );
    // Rebuilding again gives the same rows.
    let before = store.read().await.unwrap().index_of(2).await.unwrap();
    store.rebuild_index(&indexed).await.unwrap();
    assert_eq!(
        store.read().await.unwrap().index_of(2).await.unwrap(),
        before
    );
}

#[tokio::test]
async fn cards_in_unknown_states_stay_readable_and_indexed() {
    let store = seeded().await;
    put_card(&store, 1, "A1", fields(1, 1, "bogus", json!([]))).await;
    let a = store
        .read()
        .await
        .unwrap()
        .card("demo", "A1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!((a.state.as_str(), a.class.as_deref()), ("bogus", None));
    store.rebuild_index(&indexed).await.unwrap();
    assert_eq!(
        store.read().await.unwrap().index_of(1).await.unwrap(),
        index_rows(&a.fields, &indexed(&a))
    );
}

#[tokio::test]
async fn reachable_follows_links_within_the_project_and_stops_on_cycles() {
    let store = seeded().await;
    let link = |to: i64, kind: &str| json!([{"to": to, "kind": kind}]);
    put_card(&store, 1, "A", fields(1, 1, "todo", link(2, "start"))).await;
    put_card(&store, 2, "B", fields(1, 2, "todo", link(3, "finish"))).await;
    put_card(&store, 3, "C", fields(1, 1, "todo", link(1, "start"))).await;
    put_card(&store, 4, "D", fields(1, 1, "todo", link(1, "start"))).await;
    // A link into another project is not followed.
    put_card(&store, 5, "E", fields(2, 3, "todo", json!([]))).await;
    let mut f = fields(1, 1, "todo", link(5, "start"));
    f["links"]["items"]
        .as_array_mut()
        .unwrap()
        .push(json!({"to": 1, "kind": "finish"}));
    put_card(&store, 6, "F", f).await;
    store.rebuild_index(&indexed).await.unwrap();
    let edge = |from, to, kind: &str| Edge {
        from,
        to,
        kind: kind.into(),
    };
    let cycle = vec![
        edge(1, 2, "start"),
        edge(2, 3, "finish"),
        edge(3, 1, "start"),
    ];
    assert_eq!(
        store.read().await.unwrap().reachable(2).await.unwrap(),
        cycle
    );
    let mut want = cycle.clone();
    want.push(edge(6, 1, "finish"));
    assert_eq!(
        store.read().await.unwrap().reachable(6).await.unwrap(),
        want
    );
    assert_eq!(
        store.read().await.unwrap().reachable(5).await.unwrap(),
        vec![]
    );
}

#[tokio::test]
async fn bootstrap_creates_an_owner_token() {
    let store = store_at(&temp_db()).await;
    let id = store.bootstrap_token("owner", &[1; 32]).await.unwrap();
    let row = sqlx::query("SELECT actor, hash, scope FROM token WHERE id = ?1")
        .bind(id)
        .fetch_one(store.pool())
        .await
        .unwrap();
    let (actor, hash, scope): (String, Vec<u8>, String) = (row.get(0), row.get(1), row.get(2));
    assert_eq!(
        (actor.as_str(), hash, scope.as_str()),
        ("owner", vec![1; 32], "owner")
    );
    assert!(store.bootstrap_token("again", &[1; 32]).await.is_err());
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
    let started = Instant::now();
    let out = waiting.rebuild_index(&indexed).await;
    assert!(matches!(out, Err(StoreError::Busy)), "{out:?}");
    // The lock wait ran out, not the pool wait, which is at least five seconds.
    assert!(started.elapsed() < LOCK_WAIT * 20);
    held.rollback().await.unwrap();
    waiting.rebuild_index(&indexed).await.unwrap();
}

#[tokio::test]
async fn a_migration_waiting_on_the_lock_answers_busy() {
    let path = temp_db();
    let store = store_at(&path).await;
    // Put the database one migration behind.
    exec(
        &store,
        "DELETE FROM workflow_transition; DELETE FROM workflow_state; DELETE FROM workflow;
         DELETE FROM _sqlx_migrations WHERE version = 2;",
    )
    .await;
    let waiting = SqliteStore::open(&path, LOCK_WAIT).await.unwrap();
    let mut held = store.pool().begin_with("BEGIN IMMEDIATE").await.unwrap();
    sqlx::query("INSERT INTO app_meta VALUES ('k', 'v')")
        .execute(&mut *held)
        .await
        .unwrap();
    let started = Instant::now();
    let out = waiting.migrate().await;
    assert!(matches!(out, Err(StoreError::Busy)), "{out:?}");
    // The lock wait ran out, not the pool wait, which is at least five seconds.
    assert!(started.elapsed() < LOCK_WAIT * 20);
    held.rollback().await.unwrap();
    assert!(!waiting.migrate().await.unwrap());
}

#[tokio::test]
async fn the_pool_holds_a_read_per_connection_up_to_its_set_size() {
    use cardplan_server::store::sqlite::MAX_CONNECTIONS;
    let store = seeded().await;
    assert_eq!(
        store.pool().options().get_max_connections(),
        MAX_CONNECTIONS
    );
    // Every connection can hold a request's read at once.
    let mut held = vec![];
    for _ in 0..MAX_CONNECTIONS {
        held.push(store.read().await.unwrap());
    }
    for read in &held {
        read.card("demo", "A1").await.unwrap();
    }
}

/// Every migration before the one that moves the code into the fields, then `sql`, then
/// that migration.
async fn move_codes(sql: &str) -> (sqlx::SqlitePool, Result<(), sqlx::Error>) {
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(temp_db())
        .create_if_missing(true)
        .foreign_keys(true);
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../migrations/sqlite");
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    files.sort();
    let at = files
        .iter()
        .position(|p| p.ends_with("0007_card_code_module.sql"))
        .unwrap();
    let run = async |sql: String| {
        sqlx::raw_sql(AssertSqlSafe(sql))
            .execute(&pool)
            .await
            .map(|_| ())
    };
    for file in &files[..at] {
        run(std::fs::read_to_string(file).unwrap()).await.unwrap();
    }
    run(sql.to_owned()).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    let moved = sqlx::raw_sql(AssertSqlSafe(std::fs::read_to_string(&files[at]).unwrap()))
        .execute(&mut *tx)
        .await
        .map(|_| ());
    match &moved {
        Ok(()) => tx.commit().await.unwrap(),
        Err(_) => tx.rollback().await.unwrap(),
    }
    (pool, moved)
}

const OLD_CARDS: &str = r#"
    INSERT INTO project (id, slug, name, created_at) VALUES (1, 'demo', 'Demo', 't');
    INSERT INTO plan (id, project_id, slug, title, workflow_id, created_at, updated_at)
      VALUES (1, 1, 'p1', 'P1', 2, 't', 't');
    INSERT INTO card (id, code, title, fields) VALUES
      (1, 'A1', 'First', '{"plan": {"_v": 1, "project_id": 1, "plan_id": 1},
         "type": {"_v": 1, "name": "code"}, "workflow": {"_v": 3, "state": "todo"},
         "audit": {"updated_at": "t"}}'),
      (2, 'A2', 'Second', '{"plan": {"_v": 1, "project_id": 1, "plan_id": 1},
         "type": {"_v": 1, "name": "code"}, "workflow": {"_v": 1, "state": "todo"},
         "audit": {"updated_at": "t"}}');
    INSERT INTO card_index VALUES (1, 'extra.model', 'm');
"#;

#[tokio::test]
async fn the_code_of_a_stored_card_moves_into_its_fields() {
    let (pool, moved) = move_codes(OLD_CARDS).await;
    moved.unwrap();
    let rows: Vec<(i64, String, String)> =
        sqlx::query_as("SELECT id, code, fields FROM card ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    let codes: Vec<(i64, &str)> = rows.iter().map(|r| (r.0, r.1.as_str())).collect();
    assert_eq!(codes, [(1, "A1"), (2, "A2")]);
    let fields: Value = serde_json::from_str(&rows[0].2).unwrap();
    assert_eq!(fields["code"], json!({"_v": 1, "value": "A1"}));
    assert_eq!(fields["workflow"], json!({"_v": 3, "state": "todo"}));
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM card_index")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(kept, 1);
    // A code stays unique in its project, and every card has one.
    for (change, refused) in [
        (
            "UPDATE card SET fields = json_set(fields, '$.code.value', 'A1') WHERE id = 2",
            "UNIQUE constraint failed: card.project_id, card.code",
        ),
        (
            "UPDATE card SET fields = json_remove(fields, '$.code') WHERE id = 2",
            "NOT NULL constraint failed: card.code",
        ),
    ] {
        let err = sqlx::query(change).execute(&pool).await.unwrap_err();
        assert!(err.to_string().contains(refused), "{err}");
    }
}

#[tokio::test]
async fn a_data_schema_or_field_named_code_stops_the_move() {
    let schema = "no_data_schema_or_field_may_be_named_code";
    for (sql, constraint) in [
        (
            "INSERT INTO schema_def (project_id, name, body, updated_at)
           VALUES (1, 'code', '{\"properties\": {}}', 't');",
            schema,
        ),
        (
            "INSERT INTO schema_def (project_id, plan_id, name, body, updated_at)
           VALUES (1, 1, 'extra', '{\"properties\": {\"code\": {\"type\": \"string\"}}}', 't');",
            schema,
        ),
        (
            "UPDATE card SET fields = json_set(fields, '$.code', json('{\"_v\": 2, \"x\": 1}'))
           WHERE id = 2;",
            "no_card_may_hold_other_code_data",
        ),
    ] {
        let (pool, moved) = move_codes(&format!("{OLD_CARDS}{sql}")).await;
        let err = moved.unwrap_err().to_string();
        assert!(err.contains(constraint), "{err}");
        let code: String = sqlx::query_scalar("SELECT code FROM card WHERE id = 2")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(code, "A2");
    }
}

#[tokio::test]
async fn a_database_behind_the_migrations_does_not_start() {
    let path = temp_db();
    let store = store_at(&path).await;
    store.check_migrated().await.unwrap();
    let last = "DELETE FROM _sqlx_migrations
                WHERE version = (SELECT max(version) FROM _sqlx_migrations)";
    exec(&store, last).await;
    let secret = Secret::new("s".repeat(32)).unwrap();
    let started = start::sqlite(&path, LOCK_WAIT, secret, vec![]).await;
    let err = started.err().expect("refused").to_string();
    assert!(err.contains("run migrate first"), "{err}");
}
