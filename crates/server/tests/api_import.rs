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
    let (status, answer) = s
        .send(
            "POST",
            IMPORT,
            Some(common::SESSION),
            Some("s1"),
            Some(snapshot()),
        )
        .await;
    assert!(
        status == StatusCode::FORBIDDEN || status == StatusCode::NOT_FOUND,
        "{status} {answer}"
    );
}
