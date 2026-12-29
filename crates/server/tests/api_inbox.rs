//! `GET /api/v1/inbox` and `POST /api/v1/inbox/{id}/done`: the unhandled todo and ask
//! items, and settling one.

mod common;

use axum::http::StatusCode;
use common::{SESSION, Server, WHOLE, server};
use serde_json::{Value, json};
use sqlx::Row;

/// Events 1 (status on A1, note and PR) and 2 (on B1, no note), and items: 1 `todo` on A1
/// (oldest), 2 `ask` on A1, 3 `todo` on B1 (newest), 4 on A1 already handled, 5 on X1 in
/// project `other`. A1 holds PR 7.
async fn setup() -> Server {
    let s = server().await;
    for sql in [
        r#"UPDATE card SET fields = json_set(fields, '$.workflow.pr', 7) WHERE id = 1"#,
        r#"INSERT INTO card (id, title, fields) VALUES
             (3, 'X1', '{"code": {"_v": 1, "value": "X1"}, "plan": {"_v": 1, "project_id": 2, "plan_id": 3},
               "type": {"_v": 1, "name": "code"}, "workflow": {"_v": 1, "state": "todo"},
               "lifecycle": {"_v": 1}, "links": {"_v": 1, "items": []},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}')"#,
        "INSERT INTO event (id, write_id, seq, kind, project_id, plan_id, card_id, note,
                            pr_number, actor, via, created_at) VALUES
           (1, 'w1', 0, 'status', 1, 1, 1, 'blocked on the device', 7, 'sess', 'api', 't1'),
           (2, 'w2', 0, 'status', 1, 2, 2, NULL, NULL, 'sess', 'api', 't2'),
           (3, 'w3', 0, 'status', 2, 3, 3, NULL, NULL, 'sess', 'api', 't3')",
        "INSERT INTO inbox_item (id, card_id, event_id, seq, kind, text, created_at, handled_at)
           VALUES (1, 1, 1, 0, 'todo', 'check on the device', '2026-12-11T01:00:00.000Z', NULL),
                  (2, 1, 1, 1, 'ask', 'which port?', '2026-12-11T01:00:00.000Z', NULL),
                  (3, 2, 2, 0, 'todo', 'merge the fix', '2026-12-11T02:00:00.000Z', NULL),
                  (4, 1, 1, 2, 'todo', 'done already', '2026-12-11T01:00:00.000Z',
                   '2026-12-11T03:00:00.000Z'),
                  (5, 3, 3, 0, 'todo', 'other project', '2026-12-11T04:00:00.000Z', NULL)",
    ] {
        sqlx::query(sql)
            .execute(s.store.pool())
            .await
            .unwrap_or_else(|e| panic!("{e}: {sql}"));
    }
    s
}

fn ids(list: &Value) -> Vec<i64> {
    list["items"]
        .as_array()
        .unwrap_or_else(|| panic!("no items: {list}"))
        .iter()
        .map(|i| i["id"].as_i64().unwrap())
        .collect()
}

async fn done(s: &Server, id: &str, token: &str, key: &str) -> (StatusCode, Value) {
    s.send(
        "POST",
        &format!("/api/v1/inbox/{id}/done"),
        Some(token),
        Some(key),
        None,
    )
    .await
}

async fn inbox_events(s: &Server) -> Vec<(Option<i64>, Option<i64>, Option<i64>, Value)> {
    sqlx::query(
        "SELECT project_id, plan_id, card_id, payload FROM event WHERE kind = 'inbox' ORDER BY id",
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

#[tokio::test]
async fn the_inbox_lists_unhandled_items_newest_first() {
    let s = setup().await;
    let (code, inbox) = s.get("/api/v1/inbox", &s.owner).await;
    assert_eq!(code, StatusCode::OK, "{inbox}");
    assert_eq!(ids(&inbox), [5, 3, 1, 2], "{inbox}");
    assert_eq!(
        inbox["items"][3],
        json!({"id": 2, "kind": "ask", "text": "which port?",
               "created_at": "2026-12-11T01:00:00.000Z",
               "card": {"ref": "demo/A1", "code": "A1", "title": "A1"},
               "plan": "demo/p1", "pr": 7, "note": "blocked on the device"}),
        "{inbox}"
    );
    assert_eq!(
        (&inbox["items"][1]["pr"], &inbox["items"][1]["note"]),
        (&Value::Null, &Value::Null)
    );
}

#[tokio::test]
async fn a_session_sees_only_the_items_of_plans_it_reads() {
    let s = setup().await;
    let (code, inbox) = s.get("/api/v1/inbox", SESSION).await;
    assert_eq!(code, StatusCode::OK, "{inbox}");
    assert_eq!(ids(&inbox), [1, 2]);
    s.whole_project_session().await;
    let (_, inbox) = s.get("/api/v1/inbox", WHOLE).await;
    assert_eq!(ids(&inbox), [3, 1, 2]);
}

#[tokio::test]
async fn the_inbox_takes_no_query_and_needs_a_token() {
    let s = setup().await;
    let (code, body) = s.get("/api/v1/inbox?all=1", &s.owner).await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let (code, _) = s.send("GET", "/api/v1/inbox", None, None, None).await;
    assert_eq!(code, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn done_settles_an_item_once_and_writes_one_event() {
    let s = setup().await;
    let (code, first) = done(&s, "2", &s.owner, "k1").await;
    assert_eq!(code, StatusCode::OK, "{first}");
    assert_eq!(first["id"], 2);
    let handled = first["handled_at"].as_str().unwrap().to_owned();
    assert!(handled.ends_with('Z'), "{first}");
    assert_eq!(
        inbox_events(&s).await,
        [(Some(1), Some(1), Some(1), json!({"inbox": 2}))]
    );
    let (_, inbox) = s.get("/api/v1/inbox", &s.owner).await;
    assert_eq!(ids(&inbox), [5, 3, 1]);

    // Settling again with a new write id answers the original time and writes no event.
    let (code, again) = done(&s, "2", &s.owner, "k2").await;
    assert_eq!(code, StatusCode::OK, "{again}");
    assert_eq!(again, json!({"id": 2, "handled_at": handled}));
    assert_eq!(inbox_events(&s).await.len(), 1);

    // An item handled before answers its stored time, and so does a replay of that.
    for _ in 0..2 {
        let (code, old) = done(&s, "4", &s.owner, "k3").await;
        assert_eq!(code, StatusCode::OK, "{old}");
        assert_eq!(
            old,
            json!({"id": 4, "handled_at": "2026-12-11T03:00:00.000Z"})
        );
    }
    assert_eq!(inbox_events(&s).await.len(), 1);

    // The event carries the write's time, channel and actor.
    let row = sqlx::query("SELECT created_at, via, token_id FROM event WHERE kind = 'inbox'")
        .fetch_one(s.store.pool())
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>(0), handled);
    assert_eq!(row.get::<String, _>(1), "api");
    assert!(row.get::<Option<i64>, _>(2).is_some());
}

#[tokio::test]
async fn a_replay_answers_the_stored_response() {
    let s = setup().await;
    let (_, first) = done(&s, "1", &s.owner, "k1").await;
    let (code, replay) = done(&s, "1", &s.owner, "k1").await;
    assert_eq!(code, StatusCode::OK, "{replay}");
    assert_eq!(replay, first);
    // The same write id on another item is a reused id.
    let (code, reused) = done(&s, "3", &s.owner, "k1").await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{reused}");
    assert_eq!(reused["code"], "write_id_reused");
    let receipt: Option<i64> =
        sqlx::query_scalar("SELECT project_id FROM write_receipt WHERE write_id = 'k1'")
            .fetch_one(s.store.pool())
            .await
            .unwrap();
    assert_eq!(receipt, Some(1));
    // An item of another project's card records that project.
    let (code, _) = done(&s, "5", &s.owner, "k5").await;
    assert_eq!(code, StatusCode::OK);
    let receipt: Option<i64> =
        sqlx::query_scalar("SELECT project_id FROM write_receipt WHERE write_id = 'k5'")
            .fetch_one(s.store.pool())
            .await
            .unwrap();
    assert_eq!(receipt, Some(2));
}

#[tokio::test]
async fn only_the_owner_settles_items() {
    let s = setup().await;
    for id in ["1", "99", "01", "x"] {
        let (code, body) = done(&s, id, SESSION, &format!("s{id}")).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{id}: {body}");
        assert_eq!(body["code"], "out_of_scope");
    }
    assert!(inbox_events(&s).await.is_empty());
}

#[tokio::test]
async fn a_session_is_refused_before_the_request_is_read() {
    let s = setup().await;
    s.whole_project_session().await;
    let large = json!({ "note": "x".repeat(3 << 20) });
    for (what, uri, key, sent, owner) in [
        (
            "unknown parameter",
            "/api/v1/inbox/1/done?x=1",
            Some("r1"),
            None,
            (422, "field_invalid"),
        ),
        (
            "query that does not decode",
            "/api/v1/inbox/1/done?%FF",
            Some("r2"),
            None,
            (422, "field_invalid"),
        ),
        (
            "body too large",
            "/api/v1/inbox/1/done",
            Some("r3"),
            Some(large),
            (413, "body_too_large"),
        ),
        (
            "no write id",
            "/api/v1/inbox/1/done",
            None,
            None,
            (400, "write_id_missing"),
        ),
    ] {
        for token in [SESSION, WHOLE] {
            let (code, body) = s.send("POST", uri, Some(token), key, sent.clone()).await;
            assert_eq!(code, StatusCode::FORBIDDEN, "{what}: {body}");
            assert_eq!(body["code"], "out_of_scope", "{what}");
        }
        // The owner still learns what is wrong with the request.
        let (code, body) = s.send("POST", uri, Some(&s.owner), key, sent).await;
        assert_eq!(
            (code.as_u16(), body["code"].as_str()),
            (owner.0, Some(owner.1)),
            "{what}: {body}"
        );
    }
    assert!(inbox_events(&s).await.is_empty());
}

#[tokio::test]
async fn an_unknown_item_is_not_found() {
    let s = setup().await;
    for id in ["99", "0", "-1", "+1", "01", "%201", "%31"] {
        let (code, body) = done(&s, id, &s.owner, &format!("n{id}")).await;
        assert_eq!(code, StatusCode::NOT_FOUND, "{id}: {body}");
        assert_eq!(body["code"], "not_found");
    }
    let (code, body) = done(&s, "x", &s.owner, "nx").await;
    assert_eq!(code, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn an_archived_plan_hides_its_items_and_refuses_to_settle_them() {
    let s = setup().await;
    // Settled before the plan was archived: the receipt still replays.
    let (_, before) = done(&s, "2", &s.owner, "a0").await;
    sqlx::query("UPDATE plan SET status = 'archived' WHERE id = 1")
        .execute(s.store.pool())
        .await
        .unwrap();
    let (_, inbox) = s.get("/api/v1/inbox", &s.owner).await;
    assert_eq!(ids(&inbox), [5, 3]);
    let (code, body) = done(&s, "1", &s.owner, "a1").await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "plan_archived");
    // A session is refused on scope first.
    let (code, _) = done(&s, "1", SESSION, "a2").await;
    assert_eq!(code, StatusCode::FORBIDDEN);
    let (code, replay) = done(&s, "2", &s.owner, "a0").await;
    assert_eq!((code, replay), (StatusCode::OK, before));
    // An item settled before is refused too, since the plan takes no writes.
    let (code, body) = done(&s, "4", &s.owner, "a3").await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    // A whole-project session does not see them either.
    s.whole_project_session().await;
    let (_, inbox) = s.get("/api/v1/inbox", WHOLE).await;
    assert_eq!(ids(&inbox), [3]);
    assert_eq!(inbox_events(&s).await.len(), 1);
}

#[tokio::test]
async fn done_needs_a_write_id_and_takes_no_body_or_query() {
    let s = setup().await;
    let (code, body) = s
        .send("POST", "/api/v1/inbox/1/done", Some(&s.owner), None, None)
        .await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "write_id_missing");
    let (code, body) = s
        .send(
            "POST",
            "/api/v1/inbox/1/done?x=1",
            Some(&s.owner),
            Some("q"),
            None,
        )
        .await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let (code, body) = s
        .send(
            "POST",
            "/api/v1/inbox/1/done",
            Some(&s.owner),
            Some("b"),
            Some(json!({"note": "x"})),
        )
        .await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "field_invalid");
    // An empty object is no body.
    let (code, body) = s
        .send(
            "POST",
            "/api/v1/inbox/1/done",
            Some(&s.owner),
            Some("e"),
            Some(json!({})),
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn items_from_a_status_write_reach_the_inbox() {
    let s = setup().await;
    let (code, body) = s
        .send(
            "POST",
            "/api/v1/cards/demo/B1/status",
            Some(&s.owner),
            Some("st"),
            Some(json!({"note": "n", "todo": ["flash it"], "ask": ["ok?"],
                        "ifVersion": {"workflow": 1}})),
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let (_, inbox) = s.get("/api/v1/inbox", &s.owner).await;
    let first = &inbox["items"][0];
    let second = &inbox["items"][1];
    // Newest write first; its items in the order the write gave them (todo, then ask).
    assert_eq!(
        (&first["text"], &first["kind"], &first["note"]),
        (&json!("flash it"), &json!("todo"), &json!("n")),
        "{inbox}"
    );
    assert_eq!(
        (&second["text"], &second["kind"]),
        (&json!("ok?"), &json!("ask")),
        "{inbox}"
    );
}
