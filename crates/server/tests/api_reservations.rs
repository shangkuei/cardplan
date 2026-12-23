//! `GET /api/v1/reservations`, `POST /api/v1/reservations` and
//! `POST /api/v1/reservations/{namespace}/{value}/release`: numbers reserved for cards,
//! unique per namespace across projects, released but never deleted or reissued.

mod common;

use axum::http::StatusCode;
use common::{SESSION, Server, WHOLE, server};
use serde_json::{Value, json};
use sqlx::Row;

/// [`server`] plus card X1 in project `other`.
async fn setup() -> Server {
    let s = server().await;
    sqlx::query(
        r#"INSERT INTO card (id, title, fields) VALUES
             (3, 'X1', '{"code": {"_v": 1, "value": "X1"}, "plan": {"_v": 1, "project_id": 2, "plan_id": 3},
               "type": {"_v": 1, "name": "code"}, "workflow": {"_v": 1, "state": "todo"},
               "lifecycle": {"_v": 1}, "links": {"_v": 1, "items": []},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}')"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    s
}

async fn reserve(s: &Server, token: &str, key: &str, body: Value) -> (StatusCode, Value) {
    s.send(
        "POST",
        "/api/v1/reservations",
        Some(token),
        Some(key),
        Some(body),
    )
    .await
}

async fn release(s: &Server, token: &str, key: &str, path: &str) -> (StatusCode, Value) {
    s.send(
        "POST",
        &format!("/api/v1/reservations/{path}/release"),
        Some(token),
        Some(key),
        None,
    )
    .await
}

fn number(namespace: &str, value: &str, card: &str) -> Value {
    json!({"namespace": namespace, "value": value, "card": card})
}

/// `(namespace, value, card)` of each listed item.
fn listed(list: &Value) -> Vec<(String, String, String)> {
    list["items"]
        .as_array()
        .unwrap_or_else(|| panic!("no items: {list}"))
        .iter()
        .map(|i| {
            (
                i["namespace"].as_str().unwrap().to_owned(),
                i["value"].as_str().unwrap().to_owned(),
                i["card"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn triple(namespace: &str, value: &str, card: &str) -> (String, String, String) {
    (namespace.into(), value.into(), card.into())
}

async fn reservation_events(s: &Server) -> Vec<(Option<i64>, Option<i64>, Option<i64>, Value)> {
    sqlx::query(
        "SELECT project_id, plan_id, card_id, payload FROM event
          WHERE kind = 'reservation' ORDER BY id",
    )
    .fetch_all(s.store.pool())
    .await
    .unwrap()
    .iter()
    .map(|r| {
        let payload: String = r.get(3);
        (
            r.get(0),
            r.get(1),
            r.get(2),
            serde_json::from_str(&payload).unwrap(),
        )
    })
    .collect()
}

async fn rows(s: &Server) -> Vec<(String, String, String, i64, bool)> {
    sqlx::query(
        "SELECT namespace, value, value_key, card_id, released_at IS NOT NULL
           FROM reservation ORDER BY namespace, value_key",
    )
    .fetch_all(s.store.pool())
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
    .collect()
}

#[tokio::test]
async fn reserving_gives_a_number_to_a_card_as_written() {
    let s = setup().await;
    let (code, body) = reserve(&s, &s.owner, "k1", number("test", "Rx9-57", "demo/A1")).await;
    assert_eq!(code, StatusCode::CREATED, "{body}");
    let at = body["reserved_at"].as_str().unwrap().to_owned();
    assert!(at.ends_with('Z'), "{body}");
    assert_eq!(
        body,
        json!({"namespace": "test", "value": "Rx9-57", "card": "demo/A1",
               "reserved_at": at, "released_at": null})
    );
    assert_eq!(
        rows(&s).await,
        [("test".into(), "Rx9-57".into(), "RX9-57".into(), 1, false)]
    );
    assert_eq!(
        reservation_events(&s).await,
        [(
            Some(1),
            Some(1),
            Some(1),
            json!({"reserved": {"namespace": "test", "value": "Rx9-57"}})
        )]
    );
    let receipt: Option<i64> =
        sqlx::query_scalar("SELECT project_id FROM write_receipt WHERE write_id = 'k1'")
            .fetch_one(s.store.pool())
            .await
            .unwrap();
    assert_eq!(receipt, Some(1));
    // Leading and trailing whitespace is not part of the number as written.
    let (code, body) = reserve(&s, &s.owner, "k2", number("device", " HW-18\t", "demo/B1")).await;
    assert_eq!(code, StatusCode::CREATED, "{body}");
    assert_eq!(body["value"], "HW-18");
    // prime lists the card's live numbers.
    let (_, prime) = s.get("/api/v1/cards/demo/A1/prime", &s.owner).await;
    assert_eq!(prime["reserved"], json!({"test": ["Rx9-57"]}), "{prime}");
}

#[tokio::test]
async fn a_number_is_unique_in_its_namespace_across_projects() {
    let s = setup().await;
    let (code, _) = reserve(&s, &s.owner, "k1", number("test", "Rx9-57", "demo/A1")).await;
    assert_eq!(code, StatusCode::CREATED);
    for (n, (value, card)) in [
        ("rx9-57", "demo/A1"),
        ("RX9 - 57", "demo/B1"),
        ("Ｒｘ９－５７", "demo/B1"),
        // Another project shares the namespace.
        ("Rx9-57", "other/X1"),
    ]
    .into_iter()
    .enumerate()
    {
        let (code, body) =
            reserve(&s, &s.owner, &format!("c{n}"), number("test", value, card)).await;
        assert_eq!(code, StatusCode::CONFLICT, "{value}: {body}");
        assert_eq!(body["code"], "conflict");
        assert_eq!(body["detail"]["constraint"], "reservation_taken");
    }
    // The same number in another namespace is another number.
    let (code, body) = reserve(&s, &s.owner, "k2", number("backlog", "Rx9-57", "other/X1")).await;
    assert_eq!(code, StatusCode::CREATED, "{body}");
    assert_eq!(reservation_events(&s).await.len(), 2);
}

#[tokio::test]
async fn releasing_finds_any_spelling_and_the_number_is_never_reissued() {
    let s = setup().await;
    reserve(&s, &s.owner, "k1", number("test", "Rx9-57", "demo/A1")).await;
    reserve(&s, &s.owner, "k2", number("test", "Rx9-58", "demo/A1")).await;
    let (code, body) = release(&s, &s.owner, "r1", "test/rx9%20-%2057").await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let at = body["released_at"].as_str().unwrap().to_owned();
    assert_eq!(body["value"], "Rx9-57", "{body}");
    assert_eq!(body["card"], "demo/A1");
    assert_eq!(
        reservation_events(&s).await[2],
        (
            Some(1),
            Some(1),
            Some(1),
            json!({"released": {"namespace": "test", "value": "Rx9-57"}})
        )
    );
    // Released again under a new write id, by its full-width spelling: the stored time,
    // and no event.
    let (code, again) = release(&s, &s.owner, "r2", "test/%EF%BC%B2%EF%BD%98%EF%BC%99-57").await;
    assert_eq!(code, StatusCode::OK, "{again}");
    assert_eq!(again["released_at"], at.as_str());
    assert_eq!(reservation_events(&s).await.len(), 3);
    // prime lists only live numbers; the row stays.
    let (_, prime) = s.get("/api/v1/cards/demo/A1/prime", &s.owner).await;
    assert_eq!(prime["reserved"], json!({"test": ["Rx9-58"]}), "{prime}");
    assert_eq!(rows(&s).await.len(), 2);
    // A released number is not issued again, to any card.
    let (code, body) = reserve(&s, &s.owner, "k3", number("test", "rx9-57", "demo/B1")).await;
    assert_eq!(code, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["detail"]["constraint"], "reservation_taken");
}

#[tokio::test]
async fn only_the_owner_reserves_and_releases() {
    let s = setup().await;
    reserve(&s, &s.owner, "k1", number("test", "Rx9-57", "demo/A1")).await;
    s.whole_project_session().await;
    for token in [SESSION, WHOLE] {
        let (code, body) = reserve(&s, token, "s1", number("test", "Rx9-60", "demo/A1")).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["code"], "out_of_scope");
        // Refused whatever the body or the number.
        let (code, _) = reserve(&s, token, "s2", json!("x")).await;
        assert_eq!(code, StatusCode::FORBIDDEN);
        // Whatever the card, even one that does not exist.
        for (n, card) in ["demo/Z9", "nope/A1", "other/X1"].into_iter().enumerate() {
            let (code, body) =
                reserve(&s, token, &format!("s{n}z"), number("test", "T-9", card)).await;
            assert_eq!(code, StatusCode::FORBIDDEN, "{card}: {body}");
        }
        for path in ["test/Rx9-57", "test/nope"] {
            let (code, body) = release(&s, token, "s3", path).await;
            assert_eq!(code, StatusCode::FORBIDDEN, "{path}: {body}");
        }
        // Before the query and the body are read.
        let (code, body) = s
            .send(
                "POST",
                "/api/v1/reservations/test/Rx9-57/release?x=1",
                Some(token),
                Some("s5"),
                Some(json!({"x": 1})),
            )
            .await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{body}");
    }
    assert_eq!(reservation_events(&s).await.len(), 1);
    let (code, _) = s
        .send(
            "POST",
            "/api/v1/reservations",
            None,
            Some("s4"),
            Some(json!({})),
        )
        .await;
    assert_eq!(code, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn unknown_cards_and_numbers_are_not_found() {
    let s = setup().await;
    for (n, card) in ["demo/Z9", "nope/A1"].into_iter().enumerate() {
        let (code, body) =
            reserve(&s, &s.owner, &format!("n{n}"), number("test", "T-1", card)).await;
        assert_eq!(code, StatusCode::NOT_FOUND, "{card}: {body}");
        assert_eq!(body["code"], "not_found");
    }
    for path in ["test/T-1", "TEST/T-1"] {
        let (code, body) = release(&s, &s.owner, "n9", path).await;
        assert_eq!(code, StatusCode::NOT_FOUND, "{path}: {body}");
    }
    assert!(rows(&s).await.is_empty());
}

#[tokio::test]
async fn a_malformed_reservation_is_refused() {
    let s = setup().await;
    let long = "x".repeat(65);
    for (n, (body, path)) in [
        (json!("x"), ""),
        (json!({"namespace": "test", "value": "T-1"}), "/card"),
        (number("test", "T-1", "A1"), "/card"),
        (number("test", "T-1", "demo/"), "/card"),
        (
            json!({"namespace": "test", "value": "T-1", "card": 1}),
            "/card",
        ),
        (json!({"value": "T-1", "card": "demo/A1"}), "/namespace"),
        (number("Test", "T-1", "demo/A1"), "/namespace"),
        (number("", "T-1", "demo/A1"), "/namespace"),
        (number("a b", "T-1", "demo/A1"), "/namespace"),
        (number("1test", "T-1", "demo/A1"), "/namespace"),
        (number("ls", "T-1", "demo/A1"), "/namespace"),
        (number("release", "T-1", "demo/A1"), "/namespace"),
        (number("help", "T-1", "demo/A1"), "/namespace"),
        (number(&"n".repeat(33), "T-1", "demo/A1"), "/namespace"),
        (
            json!({"namespace": 1, "value": "T-1", "card": "demo/A1"}),
            "/namespace",
        ),
        (json!({"namespace": "test", "card": "demo/A1"}), "/value"),
        (number("test", "", "demo/A1"), "/value"),
        (number("test", " \t", "demo/A1"), "/value"),
        (number("test", &long, "demo/A1"), "/value"),
        (number("test", "T\u{7}1", "demo/A1"), "/value"),
        (number("test", "T\u{200b}1", "demo/A1"), "/value"),
        (
            json!({"namespace": "test", "value": 1, "card": "demo/A1"}),
            "/value",
        ),
        (
            json!({"namespace": "test", "value": "T-1", "card": "demo/A1", "note": "x"}),
            "/note",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let (code, reply) = reserve(&s, &s.owner, &format!("m{n}"), body.clone()).await;
        assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {reply}");
        assert_eq!(reply["code"], "field_invalid", "{body}: {reply}");
        assert_eq!(reply["detail"]["path"], path, "{body}: {reply}");
    }
    // 64 characters are fine, whatever their width.
    let (code, reply) = reserve(
        &s,
        &s.owner,
        "ok",
        number("test-2", &"編".repeat(64), "demo/A1"),
    )
    .await;
    assert_eq!(code, StatusCode::CREATED, "{reply}");
    assert_eq!(rows(&s).await.len(), 1);
    // A release takes no body.
    reserve(&s, &s.owner, "ok2", number("test-2", "x", "demo/A1")).await;
    let (code, reply) = s
        .send(
            "POST",
            "/api/v1/reservations/test-2/x/release",
            Some(&s.owner),
            Some("b1"),
            Some(json!({"note": 1})),
        )
        .await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    // Writes need a write id.
    let (code, reply) = s
        .send(
            "POST",
            "/api/v1/reservations",
            Some(&s.owner),
            None,
            Some(number("test", "T-2", "demo/A1")),
        )
        .await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{reply}");
    assert_eq!(reply["code"], "write_id_missing");
}

#[tokio::test]
async fn a_replay_answers_the_stored_response() {
    let s = setup().await;
    let (_, first) = reserve(&s, &s.owner, "k1", number("test", "T-1", "demo/A1")).await;
    let (code, replay) = reserve(&s, &s.owner, "k1", number("test", "T-1", "demo/A1")).await;
    assert_eq!((code, replay), (StatusCode::CREATED, first));
    let (code, reused) = reserve(&s, &s.owner, "k1", number("test", "T-2", "demo/A1")).await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{reused}");
    assert_eq!(reused["code"], "write_id_reused");
    let (_, released) = release(&s, &s.owner, "r1", "test/T-1").await;
    let (code, replay) = release(&s, &s.owner, "r1", "test/T-1").await;
    assert_eq!((code, replay), (StatusCode::OK, released));
    assert_eq!(reservation_events(&s).await.len(), 2);
    // A release records the project of the number's card.
    reserve(&s, &s.owner, "k2", number("test", "X-1", "other/X1")).await;
    release(&s, &s.owner, "r2", "test/X-1").await;
    let receipt: Option<i64> =
        sqlx::query_scalar("SELECT project_id FROM write_receipt WHERE write_id = 'r2'")
            .fetch_one(s.store.pool())
            .await
            .unwrap();
    assert_eq!(receipt, Some(2));
}

#[tokio::test]
async fn an_archived_plan_refuses_reserving_and_releasing() {
    let s = setup().await;
    let (_, before) = reserve(&s, &s.owner, "k1", number("test", "T-1", "demo/A1")).await;
    sqlx::query("UPDATE plan SET status = 'archived' WHERE id = 1")
        .execute(s.store.pool())
        .await
        .unwrap();
    let (code, body) = reserve(&s, &s.owner, "k2", number("test", "T-2", "demo/A1")).await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "plan_archived");
    let (code, body) = release(&s, &s.owner, "r1", "test/T-1").await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "plan_archived");
    // Before the rest of the body is read.
    let (code, body) = reserve(
        &s,
        &s.owner,
        "k3",
        json!({"namespace": "Bad", "value": "", "card": "demo/A1", "note": 1}),
    )
    .await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "plan_archived");
    let (code, replay) = reserve(&s, &s.owner, "k1", number("test", "T-1", "demo/A1")).await;
    assert_eq!((code, replay), (StatusCode::CREATED, before));
    assert_eq!(reservation_events(&s).await.len(), 1);
}

#[tokio::test]
async fn an_archived_or_merged_card_takes_no_numbers_but_releases_them() {
    let s = setup().await;
    reserve(&s, &s.owner, "k0", number("test", "T-1", "demo/A1")).await;
    reserve(&s, &s.owner, "k1", number("test", "T-2", "demo/B1")).await;
    for sql in [
        // Archived and merged: the archive is named.
        r#"UPDATE card SET fields = json_set(fields, '$.lifecycle.archived_at',
             '2026-12-11T00:00:00.000Z', '$.lifecycle.merged_into', 2) WHERE id = 1"#,
        r#"UPDATE card SET fields = json_set(fields, '$.lifecycle.merged_into', 1) WHERE id = 2"#,
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    let (before_rows, before_events) = (rows(&s).await, reservation_events(&s).await);
    for (key, card, refused) in [
        ("k2", "demo/A1", "card_archived"),
        ("k3", "demo/B1", "card_merged"),
    ] {
        // Before the rest of the body is read.
        let body = json!({"namespace": "Bad", "value": "T-9", "card": card});
        let (code, reply) = reserve(&s, &s.owner, key, body).await;
        assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{card}: {reply}");
        assert_eq!(reply["code"], refused, "{card}: {reply}");
    }
    // A refusal writes nothing.
    assert_eq!(rows(&s).await, before_rows);
    assert_eq!(reservation_events(&s).await, before_events);
    // Their numbers are still released.
    for (key, path) in [("r1", "test/T-1"), ("r2", "test/T-2")] {
        let (code, body) = release(&s, &s.owner, key, path).await;
        assert_eq!(code, StatusCode::OK, "{path}: {body}");
    }
    // The archived plan comes first.
    sqlx::query("UPDATE plan SET status = 'archived' WHERE id = 1")
        .execute(s.store.pool())
        .await
        .unwrap();
    let (code, reply) = reserve(&s, &s.owner, "k4", number("test", "T-9", "demo/A1")).await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["code"], "plan_archived", "{reply}");
}

#[tokio::test]
async fn the_listing_shows_the_numbers_of_cards_the_caller_reads() {
    let s = setup().await;
    reserve(&s, &s.owner, "k1", number("test", "T-1", "demo/A1")).await;
    reserve(&s, &s.owner, "k2", number("test", "T-2", "demo/B1")).await;
    reserve(
        &s,
        &s.owner,
        "k3",
        number("backlog", "Q1-TASK-46", "other/X1"),
    )
    .await;
    reserve(&s, &s.owner, "k4", number("device", "HW-18", "demo/A1")).await;
    let (_, released) = release(&s, &s.owner, "r1", "device/hw-18").await;

    let (code, list) = s.get("/api/v1/reservations", &s.owner).await;
    assert_eq!(code, StatusCode::OK, "{list}");
    // By namespace, then by when they were reserved.
    assert_eq!(
        listed(&list),
        [
            triple("backlog", "Q1-TASK-46", "other/X1"),
            triple("device", "HW-18", "demo/A1"),
            triple("test", "T-1", "demo/A1"),
            triple("test", "T-2", "demo/B1"),
        ]
    );
    // Released numbers stay listed, with their time.
    assert_eq!(list["items"][1], released, "{list}");
    assert_eq!(list["items"][0]["released_at"], Value::Null);

    // A session reads the numbers of the plans it reads.
    let (code, list) = s.get("/api/v1/reservations", SESSION).await;
    assert_eq!(code, StatusCode::OK, "{list}");
    assert_eq!(
        listed(&list),
        [
            triple("device", "HW-18", "demo/A1"),
            triple("test", "T-1", "demo/A1"),
        ]
    );
    s.whole_project_session().await;
    let (_, list) = s.get("/api/v1/reservations", WHOLE).await;
    assert_eq!(listed(&list).len(), 3, "{list}");

    // Filters.
    let (_, list) = s.get("/api/v1/reservations?namespace=test", &s.owner).await;
    assert_eq!(
        listed(&list),
        [
            triple("test", "T-1", "demo/A1"),
            triple("test", "T-2", "demo/B1"),
        ]
    );
    let (_, list) = s
        .get("/api/v1/reservations?card=demo/A1&namespace=test", &s.owner)
        .await;
    assert_eq!(listed(&list), [triple("test", "T-1", "demo/A1")]);
    let (_, list) = s.get("/api/v1/reservations?card=demo/B1", SESSION).await;
    assert!(listed(&list).is_empty(), "{list}");
    for bad in ["namespace=Test", "card=A1", "card=demo/a1", "card=demo/"] {
        let (code, body) = s
            .get(&format!("/api/v1/reservations?{bad}"), &s.owner)
            .await;
        assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{bad}: {body}");
        assert_eq!(body["code"], "field_invalid", "{bad}: {body}");
    }
    let (code, body) = s.get("/api/v1/reservations?all=1", &s.owner).await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let (code, _) = s
        .send("GET", "/api/v1/reservations", None, None, None)
        .await;
    assert_eq!(code, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn numbers_reserved_at_once_are_listed_by_number() {
    let s = setup().await;
    reserve(&s, &s.owner, "k1", number("test", "a-1", "demo/A1")).await;
    reserve(&s, &s.owner, "k2", number("test", "B-2", "demo/A1")).await;
    sqlx::query("UPDATE reservation SET reserved_at = '2026-12-11T00:00:00.000Z'")
        .execute(s.store.pool())
        .await
        .unwrap();
    let (_, list) = s.get("/api/v1/reservations", &s.owner).await;
    // By key, whatever the case as written.
    assert_eq!(
        listed(&list),
        [
            triple("test", "a-1", "demo/A1"),
            triple("test", "B-2", "demo/A1"),
        ]
    );
}

#[tokio::test]
async fn a_number_with_a_slash_is_released_through_an_encoded_segment() {
    let s = setup().await;
    let (code, body) = reserve(&s, &s.owner, "k1", number("test", "A/B 1", "demo/A1")).await;
    assert_eq!(code, StatusCode::CREATED, "{body}");
    let (code, body) = release(&s, &s.owner, "r1", "test/a%2Fb1").await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(body["value"], "A/B 1");
}
