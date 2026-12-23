//! `POST /api/v1/import/artifact/{project}?statusOnly=1&plan=PLAN`: the source states
//! and notes of a plan's untouched cards.

mod common;

use axum::http::StatusCode;
use cardplan_core::module::{
    CardModule, Effect, InboxKind, ModuleField, ModuleSchema, ModuleType, Operation, ReadSpec,
    RefCard, Reject, Source, WriteContext,
};
use common::{server, server_with};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const IMPORT: &str = "/api/v1/import/artifact/seed";
const STATUS: &str = "/api/v1/import/artifact/seed?statusOnly=1&plan=main";

fn fixture(file: &str) -> String {
    let path = format!(
        "{}/../../fixtures/import/db-plan/{file}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn jsonl(file: &str) -> Value {
    fixture(file)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect()
}

fn snapshot() -> Value {
    json!({
        "format": "cardplan-artifact-snapshot/1",
        "project": "seed",
        "schema": "seed",
        "shape": "database",
        "source": serde_json::from_str::<Value>(&fixture("source.json")).unwrap(),
        "plans": [{
            "slug": "main",
            "title": "Seed plan",
            "revision": "r1",
            "decisions": [{"title": "Seed decision", "body": "Seed decision body."}],
            "collections": {
                "cards": jsonl("cards.jsonl"),
                "status": jsonl("status.jsonl"),
                "meta": jsonl("meta.jsonl"),
            },
        }],
    })
}

/// Project `seed` with the snapshot's plan and cards as content alone: every card in
/// its initial state, with no status event and no recorded decision, as a plan built
/// from its content (`apply`) leaves them.
async fn with_untouched_plan() -> common::Server {
    untouched_plan_on(server().await).await
}

async fn untouched_plan_on(s: common::Server) -> common::Server {
    sqlx::query("INSERT INTO project (id, slug, name, created_at) VALUES (3, 'seed', 'Seed', 't')")
        .execute(s.store.pool())
        .await
        .unwrap();
    let (status, answer) = s
        .send("POST", IMPORT, Some(&s.owner), Some("c1"), Some(snapshot()))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    for sql in [
        "UPDATE card SET fields = json_remove(json_set(fields, '$.workflow.state', 'todo',
           '$.audit.updated_at', '2026-12-01T00:00:00.000Z', '$.audit.updated_by', 'owner'),
           '$.workflow.note') WHERE project_id = 3",
        "DELETE FROM event WHERE kind = 'status'",
        "DELETE FROM decision WHERE card_id IS NOT NULL",
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    s
}

/// Makes the seed project's `decision` cards record a decision when they finish.
async fn decisions_are_recorded(s: &common::Server) {
    sqlx::query(
        "INSERT INTO plan_workflow (plan_id, type, workflow_id)
         SELECT p.id, 'decision', w.id FROM plan p, workflow w
          WHERE p.project_id = 3 AND w.name = 'deferrable-decide'",
    )
    .execute(s.store.pool())
    .await
    .unwrap();
}

async fn status_only(s: &common::Server, key: &str, body: Value) -> (StatusCode, Value) {
    s.send("POST", STATUS, Some(&s.owner), Some(key), Some(body))
        .await
}

#[tokio::test]
async fn untouched_cards_take_their_source_state_note_and_time() {
    let s = with_untouched_plan().await;
    let (status, answer) = status_only(&s, "s1", snapshot()).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    // S6 is still in todo with no note in the source: nothing to write.
    assert_eq!(answer["cards"], 7, "{answer}");
    assert_eq!(answer["plan"], "main", "{answer}");
    assert!(
        answer["review"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["reason"] == "status_missing" && r["card"] == "T1"),
        "{answer}"
    );

    let (_, card) = s.get("/api/v1/cards/seed/S2", &s.owner).await;
    let fields = &card["fields"];
    assert_eq!(fields["workflow"]["state"], "review", "{card}");
    assert_eq!(fields["workflow"]["note"], "種子備註 S2。", "{card}");
    assert_eq!(
        fields["audit"]["updated_at"], "2026-01-06T11:00:00.000Z",
        "{card}"
    );
    assert_eq!(fields["audit"]["updated_by"], "artifact", "{card}");
    // Active in the source, and no claim here.
    let (_, s8) = s.get("/api/v1/cards/seed/S8", &s.owner).await;
    assert_eq!(s8["fields"]["workflow"]["state"], "doing", "{s8}");
    assert_eq!(s8["fields"]["workflow"]["claimed"], false, "{s8}");
    // S3 is merged into S2 and still takes its status.
    let (_, s3) = s.get("/api/v1/cards/seed/S3", &s.owner).await;
    assert_eq!(s3["fields"]["workflow"]["state"], "done", "{s3}");

    let rows: Vec<(String, String, String, String, i64)> = sqlx::query_as(
        "SELECT e.via, e.actor, e.created_at, c.code, e.seq FROM event e
           JOIN card c ON c.id = e.card_id WHERE e.kind = 'status' ORDER BY e.seq",
    )
    .fetch_all(s.store.pool())
    .await
    .unwrap();
    assert_eq!(rows.len(), 7, "{rows:?}");
    assert!(rows.iter().all(|r| r.0 == "import" && r.1 == "artifact"));
    assert_eq!(
        rows.iter().map(|r| r.4).collect::<Vec<_>>(),
        (0..7).collect::<Vec<_>>()
    );
    let s2 = rows.iter().find(|r| r.3 == "S2").unwrap();
    assert_eq!(s2.2, "2026-01-06T11:00:00.000Z");

    // The same write replays; a new one finds the plan touched.
    let (status, again) = status_only(&s, "s1", snapshot()).await;
    assert_eq!((status, &again), (StatusCode::OK, &answer));
    let (status, taken) = status_only(&s, "s2", snapshot()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{taken}");
    assert_eq!(taken["code"], "not_clean", "{taken}");
    assert!(
        taken["detail"]["cards"]
            .as_array()
            .unwrap()
            .contains(&json!("S2"))
    );
}

#[tokio::test]
async fn a_claimed_card_or_one_with_history_is_not_clean_and_nothing_is_written() {
    let s = with_untouched_plan().await;
    sqlx::query(
        "UPDATE card SET fields = json_set(fields, '$.workflow.claim_hash', 'h')
          WHERE code = 'S6'",
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (status, answer) = status_only(&s, "n1", snapshot()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["code"], "not_clean");
    assert_eq!(answer["detail"]["cards"], json!(["S6"]), "{answer}");
    let (events,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM event WHERE kind = 'status'")
        .fetch_one(s.store.pool())
        .await
        .unwrap();
    assert_eq!(events, 0);

    let s = with_untouched_plan().await;
    sqlx::query(
        "INSERT INTO decision (plan_id, ord, card_id, title, body, decided_at)
         SELECT plan_id, 99, id, 'T', 'B', 't' FROM card WHERE code = 'S1'",
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (status, answer) = status_only(&s, "n2", snapshot()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["detail"]["cards"], json!(["S1"]), "{answer}");
}

#[tokio::test]
async fn a_source_state_is_one_of_the_workflow_of_the_cards_type() {
    let s = with_untouched_plan().await;
    // S5 is an operator card, deferred in the source; `merge` has no such state.
    sqlx::query(
        "INSERT INTO plan_workflow (plan_id, type, workflow_id)
         SELECT p.id, 'operator', w.id FROM plan p, workflow w
          WHERE p.project_id = 3 AND w.name = 'merge'",
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (status, answer) = status_only(&s, "w1", snapshot()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["code"], "field_invalid", "{answer}");
    let at = "/plans/0/collections/cards/4";
    assert_eq!(answer["detail"]["path"], at, "{answer}");
}

#[tokio::test]
async fn every_source_card_must_name_a_card_of_the_plan() {
    let s = with_untouched_plan().await;
    let mut snap = snapshot();
    let cards = snap["plans"][0]["collections"]["cards"]
        .as_array_mut()
        .unwrap();
    let mut extra = cards[0].clone();
    extra["id"] = json!("S10");
    cards.push(extra);
    let (status, answer) = status_only(&s, "u1", snap).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(
        answer["detail"]["path"], "/plans/0/collections/cards/9/id",
        "{answer}"
    );
    assert_eq!(answer["detail"]["reason"], "unknown_card", "{answer}");

    let mut other = snapshot();
    other["plans"][0]["slug"] = json!("other");
    let (status, answer) = status_only(&s, "u2", other).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["detail"]["path"], "/plans", "{answer}");
}

#[tokio::test]
async fn the_query_names_the_plan_only_with_status_only() {
    let s = with_untouched_plan().await;
    for (uri, path) in [
        ("/api/v1/import/artifact/seed?statusOnly=1", "?plan"),
        ("/api/v1/import/artifact/seed?plan=main", "?plan"),
        (
            "/api/v1/import/artifact/seed?statusOnly=yes&plan=main",
            "?statusOnly",
        ),
        (
            "/api/v1/import/artifact/seed?statusOnly=1&plan=main&x=1",
            "?x",
        ),
    ] {
        let (status, answer) = s
            .send("POST", uri, Some(&s.owner), Some("q1"), Some(snapshot()))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{uri}: {answer}");
        assert_eq!(answer["detail"]["path"], path, "{uri}: {answer}");
    }
    let (status, answer) = s
        .send(
            "POST",
            "/api/v1/import/artifact/seed?statusOnly=1&plan=nope",
            Some(&s.owner),
            Some("q2"),
            Some(snapshot()),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
}

#[tokio::test]
async fn a_decision_card_done_in_the_source_records_its_decision_at_the_source_time() {
    let s = with_untouched_plan().await;
    decisions_are_recorded(&s).await;
    let (status, answer) = status_only(&s, "d1", snapshot()).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["decisions"], 1, "{answer}");
    let (body, at): (String, String) = sqlx::query_as(
        "SELECT d.body, d.decided_at FROM decision d JOIN card c ON c.id = d.card_id
          WHERE c.code = 'S7'",
    )
    .fetch_one(s.store.pool())
    .await
    .unwrap();
    assert_eq!(
        (body.as_str(), at.as_str()),
        ("種子備註 S7。", "2026-01-07T09:30:00.000Z")
    );

    // A decision finished with no note is refused, and nothing is written.
    let s = with_untouched_plan().await;
    decisions_are_recorded(&s).await;
    let mut empty = snapshot();
    empty["plans"][0]["collections"]["status"][6]["data"]["note"] = json!("");
    let (status, answer) = status_only(&s, "d2", empty).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["detail"]["reason"], "decision_empty", "{answer}");
    assert_eq!(
        answer["detail"]["path"], "/plans/0/collections/cards/6",
        "{answer}"
    );
}

#[tokio::test]
async fn an_archived_card_is_refused_and_an_archived_plan_takes_nothing() {
    let s = with_untouched_plan().await;
    sqlx::query(
        "UPDATE card SET fields = json_set(fields, '$.lifecycle.archived_at',
           '2026-12-01T00:00:00.000Z') WHERE code = 'S2'",
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (status, answer) = status_only(&s, "a1", snapshot()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["detail"]["reason"], "card_archived", "{answer}");
    assert_eq!(
        answer["detail"]["path"], "/plans/0/collections/cards/1",
        "{answer}"
    );

    let s = with_untouched_plan().await;
    sqlx::query("UPDATE plan SET status = 'archived' WHERE slug = 'main' AND project_id = 3")
        .execute(s.store.pool())
        .await
        .unwrap();
    let (status, answer) = status_only(&s, "a2", snapshot()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["code"], "plan_archived", "{answer}");
}

#[tokio::test]
async fn a_card_that_only_a_change_of_workflow_moved_is_clean() {
    let s = with_untouched_plan().await;
    sqlx::query(
        "INSERT INTO event (write_id, seq, kind, project_id, card_id, actor, via, created_at,
                            payload)
         SELECT 'old', 0, 'status', 3, id, 'owner', 'cli', 't', '{\"op\": \"state_map\"}'
           FROM card WHERE code = 'S6'",
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (status, answer) = status_only(&s, "m1", snapshot()).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
}

#[tokio::test]
async fn a_type_that_applies_an_undefined_schema_refuses_its_cards() {
    let s = with_untouched_plan().await;
    sqlx::query(
        "UPDATE schema_def SET body = json_set(body, '$.types.code.schemas',
           json('[\"seed\", \"ghost\"]')) WHERE project_id = 3 AND name = 'type'",
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (status, answer) = status_only(&s, "g1", snapshot()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(
        answer["detail"]["path"], "/plans/0/collections/cards/0",
        "{answer}"
    );
    assert_ne!(answer["code"], "internal", "{answer}");
}

#[tokio::test]
async fn a_status_event_a_moved_state_or_a_note_alone_is_not_clean() {
    for (key, sql) in [
        (
            "h1",
            "INSERT INTO event (write_id, seq, kind, project_id, card_id, actor, via, created_at)
             SELECT 'old', 0, 'status', 3, id, 'owner', 'cli', 't' FROM card WHERE code = 'S6'",
        ),
        (
            "h2",
            "UPDATE card SET fields = json_set(fields, '$.workflow.state', 'deferred')
              WHERE code = 'S6'",
        ),
        (
            "h3",
            "UPDATE card SET fields = json_set(fields, '$.workflow.note', 'kept')
              WHERE code = 'S6'",
        ),
    ] {
        let s = with_untouched_plan().await;
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
        let (status, answer) = status_only(&s, key, snapshot()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{key}: {answer}");
        assert_eq!(answer["detail"]["cards"], json!(["S6"]), "{key}: {answer}");
    }
}

#[tokio::test]
async fn a_card_without_a_source_time_takes_the_write_time_for_its_event_and_decision() {
    let s = with_untouched_plan().await;
    decisions_are_recorded(&s).await;
    let mut snap = snapshot();
    // S7's status and card documents carry no time at all.
    for collection in ["status", "cards"] {
        let doc = snap["plans"][0]["collections"][collection][6]
            .as_object_mut()
            .unwrap();
        doc.remove("updatedAt");
        doc["data"].as_object_mut().unwrap().remove("updatedAt");
    }
    let (status, answer) = status_only(&s, "t1", snap).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (event_at, decided_at): (String, String) = sqlx::query_as(
        "SELECT e.created_at, d.decided_at FROM event e
           JOIN card c ON c.id = e.card_id JOIN decision d ON d.card_id = c.id
          WHERE c.code = 'S7' AND e.kind = 'status'",
    )
    .fetch_one(s.store.pool())
    .await
    .unwrap();
    assert_eq!(event_at, decided_at);
    assert!(
        event_at.starts_with("20") && !event_at.starts_with("2026-01-07"),
        "{event_at}"
    );
}

#[tokio::test]
async fn recorded_decisions_are_numbered_in_the_order_they_were_decided() {
    let s = with_untouched_plan().await;
    decisions_are_recorded(&s).await;
    // S1 is a decision card too, done on 2026-01-05.
    sqlx::query(
        "UPDATE card SET fields = json_set(fields, '$.type.name', 'decision') WHERE code = 'S1'",
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    // S7 comes after S1 in the plan but was decided earlier.
    let mut snap = snapshot();
    snap["plans"][0]["collections"]["status"][6]["data"]["updatedAt"] =
        json!("2026-01-01T00:00:00Z");
    let (status, answer) = status_only(&s, "o1", snap).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["decisions"], 2, "{answer}");
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT c.code, d.decided_at FROM decision d JOIN card c ON c.id = d.card_id
          ORDER BY d.ord",
    )
    .fetch_all(s.store.pool())
    .await
    .unwrap();
    assert_eq!(
        rows,
        [
            ("S7".to_owned(), "2026-01-01T00:00:00.000Z".to_owned()),
            ("S1".to_owned(), "2026-01-05T12:00:00.000Z".to_owned()),
        ]
    );
}

#[tokio::test]
async fn links_from_other_plans_are_read_and_bad_link_items_are_left_out() {
    let s = with_untouched_plan().await;
    for sql in [
        "INSERT INTO plan (id, project_id, slug, title, workflow_id, created_at, updated_at)
         SELECT 90, 3, 'side', 'Side', workflow_id, 't', 't' FROM plan WHERE slug = 'main'",
        // X in another plan starts after S1, and holds items that do not parse.
        "INSERT INTO card (id, title, fields)
         SELECT 900, 'X1', json_object(
           'code', json_object('_v', 1, 'value', 'X1'),
           'plan', json_object('_v', 1, 'project_id', 3, 'plan_id', 90),
           'type', json_object('_v', 1, 'name', 'code'),
           'workflow', json_object('_v', 1, 'state', 'todo'),
           'lifecycle', json_object('_v', 1),
           'links', json_object('_v', 1, 'items', json_array(
             json_object('to', id, 'kind', 'start'),
             json_object('to', id, 'kind', 'sideways'),
             json_object('kind', 'start'))),
           'audit', json_object('updated_at', '2026-12-01T00:00:00.000Z'))
         FROM card WHERE code = 'S1'",
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    let (status, answer) = status_only(&s, "l1", snapshot()).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["cards"], 7, "{answer}");
    // X1 is not the import's to write.
    let (_, x1) = s.get("/api/v1/cards/seed/X1", &s.owner).await;
    assert_eq!(x1["fields"]["workflow"]["state"], "todo", "{x1}");
}

static WATCHER: ModuleSchema = ModuleSchema {
    name: "watcher",
    versioned: true,
    fields: &[ModuleField {
        name: "up",
        ty: ModuleType::CardRef,
        nullable: true,
        server_managed: false,
        max_length: None,
    }],
};

/// Asks for the plan and reference reads on every write, and keeps what `validate` saw.
struct Watcher(Arc<Mutex<Vec<Value>>>, Arc<Mutex<Vec<References>>>);

/// A card, the cards its references lead to, and the cards that name it.
type References = (i64, Vec<(i64, String)>, Vec<(i64, String)>);

impl CardModule for Watcher {
    fn name(&self) -> &'static str {
        "watcher"
    }
    fn schema(&self) -> Option<&ModuleSchema> {
        Some(&WATCHER)
    }
    fn index_paths(&self) -> &'static [&'static str] {
        &["watcher.up"]
    }
    fn every_type(&self) -> bool {
        true
    }
    fn reads(&self, _: Operation) -> Vec<ReadSpec> {
        vec![
            ReadSpec::PlanSettings,
            ReadSpec::PlanDecisions,
            ReadSpec::AncestorsByPath { path: "watcher.up" },
            ReadSpec::ReferrersByPath { path: "watcher.up" },
        ]
    }
    fn validate(&self, ctx: &WriteContext<'_>) -> Result<(), Reject> {
        assert_eq!(ctx.source, Source::Import);
        let ids = |cards: &[RefCard]| {
            cards
                .iter()
                .map(|c| (c.id, c.state.clone()))
                .collect::<Vec<_>>()
        };
        let above = ids(&ctx.refs.ancestors("watcher.up").unwrap().cards);
        let below = ids(&ctx.refs.referrers("watcher.up").unwrap().cards);
        if !above.is_empty() || !below.is_empty() {
            self.1.lock().unwrap().push((ctx.card.id, above, below));
        }
        self.0.lock().unwrap().push(json!({
            "op": format!("{:?}", ctx.op),
            "write": ctx.writer.write_id,
            "actor": ctx.writer.actor,
            "lanes": ctx.plan.unwrap().lanes.len(),
            "decisions": ctx.decisions.unwrap().len(),
        }));
        Ok(())
    }
}

#[tokio::test]
async fn module_hooks_see_the_import_and_the_plans_rows() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let refs = Arc::new(Mutex::new(Vec::new()));
    let watcher = Watcher(seen.clone(), refs.clone());
    let s = untouched_plan_on(server_with(vec![Box::new(watcher)]).await).await;
    let created = std::mem::take(&mut *seen.lock().unwrap());
    assert!(!created.is_empty());
    let lanes = created[0]["lanes"].clone();
    assert_ne!(lanes, 0);
    // The project was empty: no decision was stored when the cards were written.
    let import =
        json!({"op": "Create", "write": "c1", "actor": "artifact", "lanes": lanes, "decisions": 0});
    assert!(created.iter().all(|c| *c == import), "{created:?}");

    // `S1` names `S2`, and every type lists the plugin.
    let id = async |code: &str| -> i64 {
        sqlx::query_scalar("SELECT id FROM card WHERE project_id = 3 AND code = ?")
            .bind(code)
            .fetch_one(s.store.pool())
            .await
            .unwrap()
    };
    let (from, to) = (id("S1").await, id("S2").await);
    sqlx::query("UPDATE card SET fields = json_set(fields, '$.watcher', json(?)) WHERE id = ?")
        .bind(json!({"_v": 1, "up": to}).to_string())
        .bind(from)
        .execute(s.store.pool())
        .await
        .unwrap();
    let (_, listed) = s.get("/api/v1/schemas/seed", &s.owner).await;
    let shown = listed["schemas"].as_array().unwrap().iter();
    let mut types = shown.clone().find(|x| x["kind"] == "config").unwrap()["definition"].clone();
    for def in types["types"].as_object_mut().unwrap().values_mut() {
        def["modules"] = json!(["watcher"]);
    }
    sqlx::query("UPDATE schema_def SET body = ? WHERE project_id = 3 AND name = 'type'")
        .bind(types.to_string())
        .execute(s.store.pool())
        .await
        .unwrap();

    let (status, answer) = status_only(&s, "s1", snapshot()).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let mut found = refs.lock().unwrap().clone();
    found.sort();
    // Each sees the other in the state the import leaves it in.
    let state = async |id: i64| -> (i64, String) {
        let state = sqlx::query_scalar("SELECT state FROM card WHERE id = ?")
            .bind(id)
            .fetch_one(s.store.pool())
            .await
            .unwrap();
        (id, state)
    };
    let (one, two) = (state(from).await, state(to).await);
    assert!(one.1 != "todo" && two.1 != "todo", "{one:?} {two:?}");
    assert_eq!(found, [(from, vec![two], vec![]), (to, vec![], vec![one])]);
    let written = seen.lock().unwrap().clone();
    let import =
        json!({"op": "Status", "write": "s1", "actor": "artifact", "lanes": lanes, "decisions": 1});
    assert!(
        !written.is_empty() && written.iter().all(|c| *c == import),
        "{written:?}"
    );
}

/// Tells the inbox of every card a write moves.
struct Pager;

impl CardModule for Pager {
    fn name(&self) -> &'static str {
        "pager"
    }
    fn on_change(&self, ctx: &WriteContext<'_>) -> Result<Vec<Effect>, Reject> {
        let text = format!("{} moved", ctx.card.code());
        let kind = InboxKind::Todo;
        let moved = ctx.old.state != ctx.new.state;
        Ok(moved
            .then_some(Effect::AddInbox { kind, text })
            .into_iter()
            .collect())
    }
}

#[tokio::test]
async fn a_plugins_inbox_items_go_with_each_cards_event() {
    let s = untouched_plan_on(server_with(vec![Box::new(Pager)]).await).await;
    let (_, list) = s.get("/api/v1/schemas/seed", &s.owner).await;
    let schemas = list["schemas"].as_array().unwrap();
    let mut types = schemas.iter().find(|x| x["kind"] == "config").unwrap()["definition"].clone();
    for ty in types["types"].as_object_mut().unwrap().values_mut() {
        ty["modules"] = json!(["pager"]);
    }
    let body = json!({"definition": types, "ifVersion": 1});
    let (status, answer) = s
        .put("/api/v1/schemas/seed/type", &s.owner, "t1", body)
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");

    let (status, answer) = status_only(&s, "s1", snapshot()).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT c.code, count(i.id) FROM event e JOIN card c ON c.id = e.card_id
         LEFT JOIN inbox_item i ON i.event_id = e.id AND i.card_id = c.id
           AND i.text = c.code || ' moved'
         WHERE e.write_id = 's1' AND e.from_state <> e.to_state GROUP BY e.id",
    )
    .fetch_all(s.store.pool())
    .await
    .unwrap();
    assert!(rows.len() > 1, "{rows:?}");
    assert!(rows.iter().all(|(_, n)| *n == 1), "{rows:?}");
}
