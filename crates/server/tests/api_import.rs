//! `POST /api/v1/import/artifact/{project}`: an artifact plan snapshot into an empty
//! project, in one write.

mod common;

use axum::http::StatusCode;
use common::server;
use serde_json::{Value, json};

const IMPORT: &str = "/api/v1/import/artifact/seed";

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

async fn with_empty_project() -> common::Server {
    let s = server().await;
    sqlx::query("INSERT INTO project (id, slug, name, created_at) VALUES (3, 'seed', 'Seed', 't')")
        .execute(s.store.pool())
        .await
        .unwrap();
    s
}

#[tokio::test]
async fn a_snapshot_imports_every_card_with_its_state_note_time_and_links() {
    let s = with_empty_project().await;
    let (status, answer) = s
        .send("POST", IMPORT, Some(&s.owner), Some("i1"), Some(snapshot()))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    assert_eq!(answer["cards"], 9, "{answer}");
    assert_eq!(
        answer["plans"],
        json!([{"slug": "main", "cards": 9, "decisions": 1}])
    );
    assert!(
        answer["review"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["reason"] == "status_missing" && r["card"] == "T1"),
        "{answer}"
    );
    let (_, plan) = s.get("/api/v1/plans/seed/main", &s.owner).await;
    assert_eq!(
        plan["plan"]["workflows"],
        json!({"default": "deferrable", "code": "deferrable-pr"})
    );

    let (status, card) = s.get("/api/v1/cards/seed/S2", &s.owner).await;
    assert_eq!(status, StatusCode::OK, "{card}");
    let fields = &card["fields"];
    assert_eq!(fields["workflow"]["state"], "review", "{card}");
    assert_eq!(fields["workflow"]["note"], "種子備註 S2。", "{card}");
    assert_eq!(fields["workflow"]["claimed"], false, "{card}");
    assert_eq!(fields["plan"]["lane"], "fix", "{card}");
    assert_eq!(fields["plan"]["order"], 2, "{card}");
    assert_eq!(
        fields["links"]["items"],
        json!([{"to": "S1", "kind": "start"}])
    );
    assert_eq!(
        fields["audit"]["updated_at"], "2026-01-06T11:00:00.000Z",
        "{card}"
    );
    assert_eq!(fields["audit"]["updated_by"], "artifact", "{card}");
    assert_eq!(fields["seed"]["prompt"], "Seed prompt S2.", "{card}");

    let (status, list) = s.get("/api/v1/plans/seed/main/decisions", &s.owner).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let decisions = list["decisions"].as_array().unwrap();
    assert_eq!(decisions.len(), 1, "{list}");
    assert_eq!(decisions[0]["title"], "Seed decision", "{list}");
    assert_eq!(decisions[0]["body"], "Seed decision body.", "{list}");

    let (_, merged) = s.get("/api/v1/cards/seed/S3", &s.owner).await;
    assert_eq!(
        merged["fields"]["lifecycle"]["merged_into"], "S2",
        "{merged}"
    );

    // One status event per card, at the source's time, by the import.
    let rows: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT e.via, e.actor, e.created_at, c.code FROM event e JOIN card c ON c.id = e.card_id
         WHERE e.kind = 'status' ORDER BY c.code",
    )
    .fetch_all(s.store.pool())
    .await
    .unwrap();
    assert_eq!(rows.len(), 9);
    assert!(rows.iter().all(|r| r.0 == "import" && r.1 == "artifact"));
    let s2 = rows.iter().find(|r| r.3 == "S2").unwrap();
    assert_eq!(s2.2, "2026-01-06T11:00:00.000Z");

    // The same write again replays; a new one finds the project taken.
    let (status, again) = s
        .send("POST", IMPORT, Some(&s.owner), Some("i1"), Some(snapshot()))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(again, answer);
    let (status, taken) = s
        .send("POST", IMPORT, Some(&s.owner), Some("i2"), Some(snapshot()))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{taken}");
    assert_eq!(taken["code"], "not_clean", "{taken}");
}

#[tokio::test]
async fn a_refused_snapshot_writes_nothing_and_lists_every_issue() {
    let s = with_empty_project().await;
    let mut bad = snapshot();
    bad["plans"][0]["collections"]["cards"][1]["data"]["deps"] = json!(["X9"]);
    bad["plans"][0]["collections"]["status"][0]["data"]["state"] = json!("merged");
    let (status, answer) = s
        .send("POST", IMPORT, Some(&s.owner), Some("b1"), Some(bad))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["code"], "field_invalid", "{answer}");
    let paths: Vec<&str> = answer["detail"]["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["path"].as_str().unwrap())
        .collect();
    assert!(
        paths.contains(&"/plans/0/collections/status/0/data/state"),
        "{answer}"
    );
    assert!(
        paths.contains(&"/plans/0/collections/cards/1/data/deps"),
        "{answer}"
    );
    let (cards,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM card WHERE code LIKE 'S%'")
        .fetch_one(s.store.pool())
        .await
        .unwrap();
    assert_eq!(cards, 0);
}

#[tokio::test]
async fn the_snapshot_names_the_route_project_and_the_server_checks_its_texts() {
    let s = with_empty_project().await;
    let mut other = snapshot();
    other["project"] = json!("other");
    let (status, answer) = s
        .send("POST", IMPORT, Some(&s.owner), Some("p1"), Some(other))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["detail"]["path"], "/project", "{answer}");

    let mut slug = snapshot();
    slug["plans"][0]["slug"] = json!("Main Plan");
    let (status, answer) = s
        .send("POST", IMPORT, Some(&s.owner), Some("p2"), Some(slug))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["detail"]["path"], "/plans/0/slug", "{answer}");

    // Lanes the cards add, and the opening texts, are named where the snapshot holds
    // them; every bad lane is listed.
    let mut texts = snapshot();
    let cards = &mut texts["plans"][0]["collections"]["cards"];
    cards[0]["data"]["category"] = json!("bad key");
    cards[1]["data"]["category"] = json!("other bad");
    texts["plans"][0]["collections"]["meta"][0]["data"]["text"] = json!("x".repeat(100_001));
    let (status, answer) = s
        .send("POST", IMPORT, Some(&s.owner), Some("p3"), Some(texts))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    let paths: Vec<&str> = answer["detail"]["issues"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["path"].as_str())
        .collect();
    assert_eq!(
        paths,
        [
            "/plans/0/collections/meta/0/data/text",
            "/plans/0/collections/cards/0/data/category",
            "/plans/0/collections/cards/1/data/category",
        ],
        "{answer}"
    );
}

#[tokio::test]
async fn card_ids_follow_the_page_code_order_and_other_methods_are_not_allowed() {
    let s = with_empty_project().await;
    let mut snap = snapshot();
    let cards = snap["plans"][0]["collections"]["cards"]
        .as_array_mut()
        .unwrap();
    let mut s10 = cards[0].clone();
    s10["id"] = json!("S10");
    cards.push(s10);
    let (status, answer) = s
        .send("POST", IMPORT, Some(&s.owner), Some("o1"), Some(snap))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    let codes: Vec<(String,)> = sqlx::query_as("SELECT code FROM card ORDER BY id")
        .fetch_all(s.store.pool())
        .await
        .unwrap();
    let codes: Vec<&str> = codes.iter().map(|c| c.0.as_str()).collect();
    let s2 = codes.iter().position(|c| *c == "S2").unwrap();
    let s10 = codes.iter().position(|c| *c == "S10").unwrap();
    assert!(s2 < s10, "{codes:?}");

    let (status, answer) = s.send("GET", IMPORT, None, None, None).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{answer}");
}

#[tokio::test]
async fn only_an_empty_project_and_only_the_owner_import() {
    let s = server().await;
    // demo already has plans, schemas and cards.
    let mut demo = snapshot();
    demo["project"] = json!("demo");
    let (status, answer) = s
        .send(
            "POST",
            "/api/v1/import/artifact/demo",
            Some(&s.owner),
            Some("d1"),
            Some(demo),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["code"], "not_clean", "{answer}");

    let s = with_empty_project().await;
    sqlx::query("INSERT INTO token_scope (token_id, project_id, plan_id) VALUES (9, 3, NULL)")
        .execute(s.store.pool())
        .await
        .unwrap();
    let (status, answer) = s
        .send(
            "POST",
            IMPORT,
            Some(common::SESSION),
            Some("s1"),
            Some(snapshot()),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert_eq!(answer["code"], "out_of_scope", "{answer}");

    // A project that holds only a schema is not empty either.
    let s = with_empty_project().await;
    sqlx::query(
        "INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at)
         VALUES (3, NULL, 'extra', '{}', 1, 't')",
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (status, answer) = s
        .send("POST", IMPORT, Some(&s.owner), Some("e1"), Some(snapshot()))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["code"], "not_clean", "{answer}");
}

#[tokio::test]
async fn one_write_holds_the_settings_the_plan_and_every_event() {
    let s = with_empty_project().await;
    let mut snap = snapshot();
    // T1 has no status; without its own time either, the write's time is used.
    snap["plans"][0]["collections"]["cards"][8]
        .as_object_mut()
        .unwrap()
        .remove("updatedAt");
    // A blank revision is no revision.
    snap["plans"][0]["revision"] = json!("");
    let (status, answer) = s
        .send("POST", IMPORT, Some(&s.owner), Some("w1"), Some(snap))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");

    let schemas: Vec<(String, i64)> =
        sqlx::query_as("SELECT name, version FROM schema_def WHERE project_id = 3 ORDER BY name")
            .fetch_all(s.store.pool())
            .await
            .unwrap();
    assert_eq!(schemas, [("seed".to_owned(), 1), ("type".to_owned(), 1)]);

    let events: Vec<(String, i64, String)> =
        sqlx::query_as("SELECT write_id, seq, kind FROM event WHERE project_id = 3 ORDER BY seq")
            .fetch_all(s.store.pool())
            .await
            .unwrap();
    let ids: std::collections::BTreeSet<&str> = events.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(ids.len(), 1, "{events:?}");
    let seqs: Vec<i64> = events.iter().map(|e| e.1).collect();
    assert_eq!(
        seqs,
        (0..i64::try_from(events.len()).unwrap()).collect::<Vec<_>>()
    );
    let kinds: Vec<&str> = events.iter().map(|e| e.2.as_str()).collect();
    assert_eq!(kinds[..4], ["schema", "schema", "plan", "plan"]);
    let (added,): (String,) =
        sqlx::query_as("SELECT payload FROM event WHERE project_id = 3 AND seq = 3")
            .fetch_one(s.store.pool())
            .await
            .unwrap();
    let added: Value = serde_json::from_str(&added).unwrap();
    assert_eq!(added["op"], "decision_add", "{added}");
    assert_eq!(added["ord"], 1, "{added}");

    let (_, t1) = s.get("/api/v1/cards/seed/T1", &s.owner).await;
    let audit = &t1["fields"]["audit"];
    assert_eq!(audit["updated_by"], "artifact", "{t1}");
    let (at,): (String,) = sqlx::query_as(
        "SELECT e.created_at FROM event e JOIN card c ON c.id = e.card_id WHERE c.code = 'T1'",
    )
    .fetch_one(s.store.pool())
    .await
    .unwrap();
    assert_eq!(audit["updated_at"], at, "{t1}");
    assert!(
        at.starts_with("20") && !at.starts_with("2026-01-09"),
        "{at}"
    );

    let (_, plan) = s.get("/api/v1/plans/seed/main", &s.owner).await;
    assert_eq!(plan["plan"]["slug"], "main", "{plan}");
    assert!(plan["plan"]["revision"].is_null(), "{plan}");
    assert_eq!(
        plan["plan"]["preamble"], "Seed opening text for {CODE} {TITLE} ({PAGE_URL}).",
        "{plan}"
    );
}

#[tokio::test]
async fn only_an_owner_token_gets_a_large_snapshot_read() {
    let s = with_empty_project().await;
    sqlx::query("INSERT INTO token_scope (token_id, project_id, plan_id) VALUES (9, 3, NULL)")
        .execute(s.store.pool())
        .await
        .unwrap();
    let padded = |mib: usize| {
        let mut big = snapshot();
        big["padding"] = json!("x".repeat(mib * 1024 * 1024));
        big
    };
    // Over the 32 MiB limit: a 413 would mean the body was read before the token.
    let (status, _) = s
        .send("POST", IMPORT, None, Some("b1"), Some(padded(33)))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, answer) = s
        .send(
            "POST",
            IMPORT,
            Some(common::SESSION),
            Some("b2"),
            Some(padded(33)),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert_eq!(answer["code"], "out_of_scope", "{answer}");
    let (status, answer) = s
        .send("POST", IMPORT, Some(&s.owner), Some("b3"), Some(padded(33)))
        .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{answer}");
    // Past the usual 2 MiB limit, the owner's snapshot is read.
    let (status, answer) = s
        .send("POST", IMPORT, Some(&s.owner), Some("b4"), Some(padded(3)))
        .await;
    assert_ne!(status, StatusCode::PAYLOAD_TOO_LARGE, "{answer}");
}
