//! Linking cards: `POST` and `DELETE /api/v1/cards/{project}/{code}/links`.

mod common;

use axum::http::StatusCode;
use common::{SESSION, Server, server};
use serde_json::{Value, json};

const LINKS: &str = "/api/v1/cards/demo/A1/links";

/// The fixture plus cards A2 (p1, type `op`) and Z1 (p1, archived).
async fn setup() -> Server {
    let s = server().await;
    sqlx::query(
        r#"INSERT INTO card (id, title, fields) VALUES
             (6, 'A2', '{"code": {"_v": 1, "value": "A2"}, "plan": {"_v": 1, "project_id": 1, "plan_id": 1},
               "type": {"_v": 1, "name": "op"}, "workflow": {"_v": 1, "state": "todo"},
               "lifecycle": {"_v": 1}, "links": {"_v": 1, "items": []},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}'),
             (7, 'Z1', '{"code": {"_v": 1, "value": "Z1"}, "plan": {"_v": 1, "project_id": 1, "plan_id": 1},
               "type": {"_v": 1, "name": "op"}, "workflow": {"_v": 1, "state": "todo"},
               "lifecycle": {"_v": 2, "archived_at": "2026-12-10T09:00:00.000Z"},
               "links": {"_v": 1, "items": []},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}')"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    s
}

async fn send(s: &Server, method: &str, uri: &str, key: &str, body: Value) -> (StatusCode, Value) {
    s.send(method, uri, Some(&s.owner), Some(key), Some(body))
        .await
}

fn link(to: &str, kind: &str, v: u64) -> Value {
    json!({"to": to, "kind": kind, "ifVersion": {"links": v}})
}

async fn items(s: &Server, code: &str) -> Value {
    let (_, card) = s.get(&format!("/api/v1/cards/demo/{code}"), &s.owner).await;
    card["fields"]["links"]["items"].clone()
}

#[tokio::test]
async fn the_owner_adds_and_removes_links() {
    let s = setup().await;
    let (status, answer) = send(&s, "POST", LINKS, "a1", link("A2", "start", 1)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["versions"]["links"], 2);
    let (status, answer) = send(&s, "POST", LINKS, "a2", link("B1", "finish", 2)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        items(&s, "A1").await,
        json!([{"to": "A2", "kind": "start"}, {"to": "B1", "kind": "finish"}])
    );
    // The same pair may hold both kinds.
    let (status, answer) = send(&s, "POST", LINKS, "a3", link("A2", "finish", 3)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");

    let (status, answer) = send(&s, "DELETE", LINKS, "r1", link("A2", "start", 4)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["versions"]["links"], 5);
    assert_eq!(
        items(&s, "A1").await,
        json!([{"to": "B1", "kind": "finish"}, {"to": "A2", "kind": "finish"}])
    );
    let events: Vec<String> = s.events().await.into_iter().map(|e| e.0).collect();
    assert_eq!(events, ["link"; 4]);
    let payloads = s.payloads().await;
    assert_eq!(
        payloads[0],
        json!({"op": "add", "links": {"added": [{"to": 6, "kind": "start"}], "removed": []}})
    );
    assert_eq!(
        payloads[3],
        json!({"op": "remove", "links": {"added": [], "removed": [{"to": 6, "kind": "start"}]}})
    );

    // Removing a link that is not there changes nothing.
    let (status, answer) = send(&s, "DELETE", LINKS, "r2", link("A2", "start", 5)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["versions"]["links"], 5);
    assert_eq!(s.payloads().await.len(), 4);
}

#[tokio::test]
async fn link_rules_hold() {
    let s = setup().await;
    let (status, _) = send(&s, "POST", LINKS, "d1", link("A2", "start", 1)).await;
    assert_eq!(status, StatusCode::OK);
    let (status, answer) = send(&s, "POST", LINKS, "d2", link("A2", "start", 2)).await;
    assert_eq!(
        (
            status,
            answer["code"].as_str(),
            answer["detail"]["message"].as_str()
        ),
        (StatusCode::CONFLICT, Some("conflict"), Some("link_exists")),
        "{answer}"
    );
    let (status, answer) = send(&s, "POST", LINKS, "z", link("Z1", "start", 2)).await;
    assert_eq!(
        (status, answer["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("card_archived")),
        "{answer}"
    );
    assert_eq!(answer["detail"]["cards"][0]["ref"], "demo/Z1");
    let (status, answer) = send(
        &s,
        "POST",
        "/api/v1/cards/demo/A2/links",
        "c",
        link("A1", "finish", 1),
    )
    .await;
    assert_eq!(
        (status, answer["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("link_cycle")),
        "{answer}"
    );
    assert_eq!(
        answer["detail"]["path"],
        json!(["demo/A2", "demo/A1", "demo/A2"])
    );
}

#[tokio::test]
async fn archiving_limits_adding_only() {
    let s = setup().await;
    // A link to an archived card, made before it was archived, can still go.
    sqlx::query(
        r#"UPDATE card SET fields = json_set(fields, '$.links',
             json('{"_v": 1, "items": [{"to": 7, "kind": "start"}]}')) WHERE id = 1"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (status, answer) = send(&s, "DELETE", LINKS, "x1", link("Z1", "start", 1)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(items(&s, "A1").await, json!([]));
    // An archived card takes new links of its own.
    let (status, answer) = send(
        &s,
        "POST",
        "/api/v1/cards/demo/Z1/links",
        "x2",
        link("A2", "start", 1),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
}

#[tokio::test]
async fn bad_requests_are_refused() {
    let s = setup().await;
    for (body, status, code, path) in [
        (link("NOPE", "start", 1), 422, "field_invalid", Some("/to")),
        (link("A1", "start", 1), 422, "field_invalid", Some("/to")),
        (link("A2", "both", 1), 422, "field_invalid", Some("/kind")),
        (
            json!({"kind": "start", "ifVersion": {"links": 1}}),
            422,
            "field_invalid",
            Some("/to"),
        ),
        (
            json!({"to": 6, "kind": "start", "ifVersion": {"links": 1}}),
            422,
            "field_invalid",
            Some("/to"),
        ),
        (
            json!({"to": "A2", "ifVersion": {"links": 1}}),
            422,
            "field_invalid",
            Some("/kind"),
        ),
        (
            {
                let mut b = link("A2", "start", 1);
                b["nope"] = json!(1);
                b
            },
            422,
            "field_invalid",
            Some("/nope"),
        ),
        (
            json!({"to": "A2", "kind": "start"}),
            400,
            "if_version_missing",
            None,
        ),
        (link("A2", "start", 9), 409, "version_conflict", None),
    ] {
        let (got, answer) = send(&s, "POST", LINKS, "b", body.clone()).await;
        assert_eq!(got.as_u16(), status, "{body}: {answer}");
        assert_eq!(answer["code"], code, "{body}: {answer}");
        if let Some(path) = path {
            assert_eq!(answer["detail"]["path"], path, "{body}: {answer}");
        }
    }
    // A session learns nothing about the body.
    let (status, answer) = s
        .send(
            "POST",
            LINKS,
            Some(SESSION),
            Some("s"),
            Some(json!({"nope": 1})),
        )
        .await;
    assert_eq!(
        (status, answer["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("out_of_scope"))
    );
    let (status, _) = s
        .send(
            "POST",
            LINKS,
            Some(&s.owner),
            None,
            Some(link("A2", "start", 1)),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = send(
        &s,
        "DELETE",
        "/api/v1/cards/demo/NOPE/links",
        "n",
        link("A2", "start", 1),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    sqlx::query("UPDATE plan SET status = 'archived' WHERE id = 1")
        .execute(s.store.pool())
        .await
        .unwrap();
    let (status, answer) = send(&s, "POST", LINKS, "p", link("A2", "start", 1)).await;
    assert_eq!(
        (status, answer["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("plan_archived"))
    );
    assert!(s.payloads().await.is_empty());
}

#[tokio::test]
async fn removals_are_checked_too() {
    let s = setup().await;
    for (body, status, code, path) in [
        (link("NOPE", "start", 1), 422, "field_invalid", Some("/to")),
        (link("A1", "start", 1), 422, "field_invalid", Some("/to")),
        (link("A2", "both", 1), 422, "field_invalid", Some("/kind")),
        (
            json!({"to": "A2", "kind": "start"}),
            400,
            "if_version_missing",
            None,
        ),
        (link("A2", "start", 9), 409, "version_conflict", None),
    ] {
        let (got, answer) = send(&s, "DELETE", LINKS, "b", body.clone()).await;
        assert_eq!(got.as_u16(), status, "{body}: {answer}");
        assert_eq!(answer["code"], code, "{body}: {answer}");
        if let Some(path) = path {
            assert_eq!(answer["detail"]["path"], path, "{body}: {answer}");
        }
    }
}

#[tokio::test]
async fn stored_items_are_kept_as_they_are() {
    let s = setup().await;
    // A link to no card of the project stays through other links' writes.
    sqlx::query(
        r#"UPDATE card SET fields = json_set(fields, '$.links',
             json('{"_v": 1, "items": [{"to": 999, "kind": "start"}]}')) WHERE id = 1"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (status, answer) = send(&s, "POST", LINKS, "k1", link("A2", "start", 1)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (status, answer) = send(&s, "DELETE", LINKS, "k2", link("A2", "start", 2)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let stored: String =
        sqlx::query_scalar("SELECT json_extract(fields, '$.links.items') FROM card WHERE id = 1")
            .fetch_one(s.store.pool())
            .await
            .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&stored).unwrap(),
        json!([{"to": 999, "kind": "start"}])
    );
}

#[tokio::test]
async fn a_bad_stored_item_is_not_blamed_on_the_request() {
    let s = setup().await;
    sqlx::query(
        r#"UPDATE card SET fields = json_set(fields, '$.links',
             json('{"_v": 1, "items": [{"to": 6, "kind": "both"}]}')) WHERE id = 1"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (status, answer) = send(&s, "POST", LINKS, "q", link("B1", "start", 1)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_ne!(answer["detail"]["path"], "/to", "{answer}");
}

#[tokio::test]
async fn removals_are_refused_first_like_adds() {
    let s = setup().await;
    let (status, answer) = s
        .send(
            "DELETE",
            LINKS,
            Some(SESSION),
            Some("s"),
            Some(json!({"nope": 1})),
        )
        .await;
    assert_eq!(
        (status, answer["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("out_of_scope"))
    );
    let (status, _) = s
        .send(
            "DELETE",
            LINKS,
            Some(&s.owner),
            None,
            Some(link("A2", "start", 1)),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    sqlx::query("UPDATE plan SET status = 'archived' WHERE id = 1")
        .execute(s.store.pool())
        .await
        .unwrap();
    let (status, answer) = send(&s, "DELETE", LINKS, "p", link("A2", "start", 1)).await;
    assert_eq!(
        (status, answer["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("plan_archived"))
    );
}

#[tokio::test]
async fn a_link_stored_twice_counts_once() {
    let s = setup().await;
    sqlx::query(
        r#"UPDATE card SET fields = json_set(fields, '$.links', json('{"_v": 1, "items":
             [{"to": 6, "kind": "start"}, {"to": 6, "kind": "start"}, {"to": 2, "kind": "finish"}]}'))
           WHERE id = 1"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (status, answer) = send(&s, "DELETE", LINKS, "t1", link("B1", "finish", 1)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        items(&s, "A1").await,
        json!([{"to": "A2", "kind": "start"}])
    );
    assert_eq!(
        s.payloads().await.pop().unwrap(),
        json!({"op": "remove", "links": {"added": [], "removed": [{"to": 2, "kind": "finish"}]}})
    );
}

#[tokio::test]
async fn a_duplicate_stays_until_a_write_changes_the_list() {
    let s = setup().await;
    sqlx::query(
        r#"UPDATE card SET fields = json_set(fields, '$.links', json('{"_v": 1, "items":
             [{"to": 6, "kind": "start"}, {"to": 6, "kind": "start"}]}'))
           WHERE id = 1"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    // Adding the stored link again is refused; removing a link not there is a no-op.
    let (status, answer) = send(&s, "POST", LINKS, "u1", link("A2", "start", 1)).await;
    assert_eq!(
        (status, answer["detail"]["message"].as_str()),
        (StatusCode::CONFLICT, Some("link_exists")),
        "{answer}"
    );
    let (status, answer) = send(&s, "DELETE", LINKS, "u2", link("B1", "start", 1)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["versions"]["links"], 1);
    assert!(s.payloads().await.is_empty());
    // Removing the stored link drops every copy and names it once.
    let (status, answer) = send(&s, "DELETE", LINKS, "u3", link("A2", "start", 1)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(items(&s, "A1").await, json!([]));
    assert_eq!(
        s.payloads().await.pop().unwrap(),
        json!({"op": "remove", "links": {"added": [], "removed": [{"to": 6, "kind": "start"}]}})
    );
}

#[tokio::test]
async fn incoming_links_are_not_read() {
    let s = setup().await;
    // A2 links to A1 and has a state outside the workflow.
    sqlx::query(
        r#"UPDATE card SET fields = json_set(fields,
             '$.links', json('{"_v": 1, "items": [{"to": 1, "kind": "start"}]}'),
             '$.workflow.state', 'nope') WHERE id = 6"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (status, answer) = send(&s, "POST", LINKS, "i", link("B1", "start", 1)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
}

#[tokio::test]
async fn a_merged_card_takes_new_links() {
    let s = setup().await;
    sqlx::query(
        r#"UPDATE card SET fields = json_set(fields, '$.lifecycle', json('{"_v": 1, "merged_into": 2}'))
           WHERE id = 1"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (status, answer) = send(&s, "POST", LINKS, "m", link("A2", "start", 1)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
}
