//! Card groups: `GET`, `POST /api/v1/groups` and `PATCH /api/v1/groups/{id}`.

mod common;

use axum::http::StatusCode;
use common::{SESSION, Server, server};
use serde_json::{Value, json};

const LIST: &str = "/api/v1/groups";

async fn exec(s: &Server, sql: &'static str) {
    sqlx::query(sql).execute(s.store.pool()).await.unwrap();
}

async fn post(s: &Server, key: &str, body: Value) -> (StatusCode, Value) {
    s.send("POST", LIST, Some(&s.owner), Some(key), Some(body))
        .await
}

async fn patch(s: &Server, id: &str, key: &str, body: Value) -> (StatusCode, Value) {
    let uri = format!("{LIST}/{id}");
    s.send("PATCH", &uri, Some(&s.owner), Some(key), Some(body))
        .await
}

async fn list(s: &Server) -> Value {
    let (status, out) = s.get(LIST, &s.owner).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    out["groups"].clone()
}

async fn version(s: &Server, id: i64) -> i64 {
    sqlx::query_scalar("SELECT version FROM card_group WHERE id = ?")
        .bind(id)
        .fetch_one(s.store.pool())
        .await
        .unwrap()
}

async fn event_count(s: &Server) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM event")
        .fetch_one(s.store.pool())
        .await
        .unwrap()
}

/// Group 21 (`cycle` `w51`, closed, open to `demo`) and 22 (`cycle` `w52`, no dates, open
/// to `demo` and `other`).
async fn seeded() -> Server {
    let s = server().await;
    exec(
        &s,
        "INSERT INTO card_group
           (id, dimension, key, title, body, ord, starts_on, ends_on, closed_at) VALUES
           (21, 'cycle', 'w51', 'Week 51', 'the first', 1, '2026-12-14', '2026-12-20',
            '2026-12-20T10:00:00.000Z'),
           (22, 'cycle', 'w52', 'Week 52', NULL, 2, NULL, NULL, NULL)",
    )
    .await;
    exec(
        &s,
        "INSERT INTO card_group_project (group_id, project_id) VALUES (21, 1), (22, 2), (22, 1)",
    )
    .await;
    s
}

fn w51() -> Value {
    json!({"id": 21, "dimension": "cycle", "key": "w51", "title": "Week 51",
           "body": "the first", "order": 1, "starts_on": "2026-12-14",
           "ends_on": "2026-12-20", "closed": true, "closed_at": "2026-12-20T10:00:00.000Z",
           "projects": ["demo"], "version": 1})
}

fn w52() -> Value {
    json!({"id": 22, "dimension": "cycle", "key": "w52", "title": "Week 52",
           "body": null, "order": 2, "starts_on": null, "ends_on": null, "closed": false,
           "closed_at": null, "projects": ["demo", "other"], "version": 1})
}

fn ids(groups: &Value) -> Vec<i64> {
    groups
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["id"].as_i64().unwrap())
        .collect()
}

#[tokio::test]
async fn the_listing_shows_groups_by_dimension_order_and_id() {
    let s = seeded().await;
    exec(
        &s,
        "INSERT INTO card_group (id, dimension, key, title, ord) VALUES
           (23, 'area', 'z', 'Z', 1), (24, 'cycle', 'w50', 'Week 50', 1),
           (25, 'cycle', 'w49', 'Week 49', 0)",
    )
    .await;
    exec(
        &s,
        "INSERT INTO card_group_project (group_id, project_id) VALUES (23, 2)",
    )
    .await;
    // An owner sees every group, one open to no project too.
    let all = list(&s).await;
    assert_eq!(ids(&all), [23, 25, 21, 24, 22]);
    assert_eq!((&all[2], &all[4]), (&w51(), &w52()));
    for (query, want) in [
        ("dimension=area", vec![23]),
        ("dimension=none", vec![]),
        ("project=demo", vec![21, 22]),
        ("project=other", vec![23, 22]),
        ("dimension=cycle&project=other", vec![22]),
    ] {
        let (status, out) = s.get(&format!("{LIST}?{query}"), &s.owner).await;
        assert_eq!(status, StatusCode::OK, "{query}: {out}");
        assert_eq!(ids(&out["groups"]), want, "{query}");
    }
    for (query, path) in [("dimension=Cycle", "?dimension"), ("x=1", "?x")] {
        let (status, err) = s.get(&format!("{LIST}?{query}"), &s.owner).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{query}: {err}");
        assert_eq!(err["detail"]["path"], path, "{query}");
    }
    let (status, _) = s.get(&format!("{LIST}?project=nope"), &s.owner).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_session_sees_only_the_groups_and_projects_it_reads() {
    let s = seeded().await;
    exec(
        &s,
        "INSERT INTO card_group (id, dimension, key, title, ord) VALUES
           (23, 'cycle', 'w53', 'Elsewhere', 3), (24, 'cycle', 'w54', 'Nowhere', 4)",
    )
    .await;
    exec(
        &s,
        "INSERT INTO card_group_project (group_id, project_id) VALUES (23, 2)",
    )
    .await;
    // The session is bound to demo/p1 only.
    let (status, out) = s.get(LIST, SESSION).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let mut shared = w52();
    shared["projects"] = json!(["demo"]);
    assert_eq!(out["groups"], json!([w51(), shared]));
    for project in ["other", "nope"] {
        let (status, err) = s.get(&format!("{LIST}?project={project}"), SESSION).await;
        assert_eq!(
            (status, err["code"].clone()),
            (StatusCode::FORBIDDEN, json!("out_of_scope")),
            "{project}"
        );
    }
}

#[tokio::test]
async fn adding_a_group_shares_it_between_projects() {
    let s = seeded().await;
    let body = json!({"dimension": "cycle", "key": "2027-w01", "title": " Week 1 ",
                      "body": "new year", "starts_on": "2026-12-28", "ends_on": "2026-12-28",
                      "projects": ["other", "demo"]});
    let (status, out) = post(&s, "w1", body.clone()).await;
    assert_eq!(
        (status, out.clone()),
        (StatusCode::CREATED, json!({"id": 23, "version": 1}))
    );
    // Without an order it goes last in its dimension.
    assert_eq!(
        list(&s).await[2],
        json!({"id": 23, "dimension": "cycle", "key": "2027-w01", "title": "Week 1",
               "body": "new year", "order": 3, "starts_on": "2026-12-28",
               "ends_on": "2026-12-28", "closed": false, "closed_at": null,
               "projects": ["demo", "other"], "version": 1})
    );
    // The event belongs to no project.
    assert_eq!(
        s.events().await.last().unwrap(),
        &("group".to_owned(), None, None)
    );
    assert_eq!(
        s.payloads().await.last().unwrap(),
        &json!({"op": "add", "id": 23, "dimension": "cycle", "key": "2027-w01"})
    );
    let (status, again) = post(&s, "w1", body).await;
    assert_eq!((status, again), (StatusCode::CREATED, out));
    assert_eq!(event_count(&s).await, 1);
    // A key is taken in its dimension, whatever the projects.
    let (status, err) = post(
        &s,
        "w2",
        json!({"dimension": "cycle", "key": "w51", "title": "T", "projects": ["other"]}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{err}");
    assert_eq!(err["code"], "conflict");
    assert_eq!(err["detail"], json!({"constraint": "group_key_taken"}));
    let (status, _) = post(
        &s,
        "w3",
        json!({"dimension": "epic", "key": "w51", "title": "T", "order": 7, "closed": true,
               "projects": ["demo"]}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let epic = &list(&s).await[3];
    assert_eq!((&epic["order"], &epic["closed"]), (&json!(7), &json!(true)));
    assert!(epic["closed_at"].is_string(), "{epic}");
    // No plan's version moves.
    let raised: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM plan WHERE version > 1")
        .fetch_one(s.store.pool())
        .await
        .unwrap();
    assert_eq!(raised, 0);
}

#[tokio::test]
async fn the_first_and_the_last_order() {
    let s = seeded().await;
    let add = |dimension: &str, key: &str| json!({"dimension": dimension, "key": key, "title": "T", "projects": ["demo"]});
    let (status, out) = post(&s, "w1", add("epic", "x")).await;
    assert_eq!(status, StatusCode::CREATED, "{out}");
    assert_eq!(list(&s).await[2]["order"], 1);
    exec(&s, "UPDATE card_group SET ord = 1000000000 WHERE id = 22").await;
    let (status, out) = post(&s, "w2", add("cycle", "x")).await;
    assert_eq!(status, StatusCode::CREATED, "{out}");
    let last = &list(&s).await[2];
    assert_eq!(
        (&last["key"], &last["order"]),
        (&json!("x"), &json!(1_000_000_000))
    );
}

#[tokio::test]
async fn bad_bodies_are_refused() {
    let s = seeded().await;
    let good = json!({"dimension": "cycle", "key": "k", "title": "T", "projects": ["demo"]});
    for (i, (key, value, path)) in [
        ("dimension", Value::Null, "/dimension"),
        ("dimension", json!("Cycle"), "/dimension"),
        ("dimension", json!("1st"), "/dimension"),
        ("dimension", json!("a".repeat(33)), "/dimension"),
        ("key", Value::Null, "/key"),
        ("key", json!("a b"), "/key"),
        ("key", json!("k".repeat(65)), "/key"),
        ("title", Value::Null, "/title"),
        ("body", json!("b".repeat(2_001)), "/body"),
        ("order", json!(0), "/order"),
        ("order", json!(1.5), "/order"),
        ("order", json!(1_000_000_001), "/order"),
        ("order", Value::Null, "/order"),
        ("starts_on", json!("2026-02-29"), "/starts_on"),
        ("starts_on", json!("2026-12-1"), "/starts_on"),
        ("ends_on", json!("2026-12-01T00:00:00Z"), "/ends_on"),
        ("ends_on", json!(20261201), "/ends_on"),
        ("closed", Value::Null, "/closed"),
        ("closed", json!("yes"), "/closed"),
        ("projects", Value::Null, "/projects"),
        ("projects", json!("demo"), "/projects"),
        ("projects", json!([]), "/projects"),
        ("projects", json!(vec!["demo"; 201]), "/projects"),
        ("projects", json!(["demo", "nope"]), "/projects/1"),
        ("projects", json!(["demo", "demo"]), "/projects/1"),
        ("projects", json!([1]), "/projects/0"),
        ("closed_at", json!("2026-12-20T10:00:00.000Z"), "/closed_at"),
        ("ifVersion", json!({"group": 1}), "/ifVersion"),
        ("x", json!(1), "/x"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut body = good.clone();
        body[key] = value;
        let (status, err) = post(&s, &format!("b{i}"), body.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {err}");
        assert_eq!(err["code"], "field_invalid", "{body}");
        assert_eq!(err["detail"]["path"], path, "{body}");
    }
    let mut body = good;
    body["starts_on"] = json!("2026-12-28");
    body["ends_on"] = json!("2026-12-27");
    let (status, err) = post(&s, "dates", body).await;
    assert_eq!(
        (status, err["detail"]["path"].clone()),
        (StatusCode::UNPROCESSABLE_ENTITY, json!("/ends_on"))
    );
    assert_eq!(event_count(&s).await, 0);
}

#[tokio::test]
async fn an_edit_changes_what_it_names() {
    let s = seeded().await;
    // Sending the listed values back, projects in any order, changes nothing.
    let mut same = w52();
    for key in ["id", "closed_at", "version"] {
        same.as_object_mut().unwrap().remove(key);
    }
    same["projects"] = json!(["other", "demo"]);
    same["ifVersion"] = json!({"group": 1});
    let (status, out) = patch(&s, "22", "w0", same).await;
    assert_eq!((status, out), (StatusCode::OK, json!({"version": 1})));
    assert_eq!(event_count(&s).await, 0);
    let (status, out) = patch(
        &s,
        "22",
        "w1",
        json!({"title": "Last week", "body": "b", "order": 5, "starts_on": "2026-12-21",
               "ends_on": "2026-12-27", "ifVersion": {"group": 1}}),
    )
    .await;
    assert_eq!((status, out), (StatusCode::OK, json!({"version": 2})));
    assert_eq!(
        list(&s).await,
        json!([w51(), {
            "id": 22, "dimension": "cycle", "key": "w52", "title": "Last week", "body": "b",
            "order": 5, "starts_on": "2026-12-21", "ends_on": "2026-12-27", "closed": false,
            "closed_at": null, "projects": ["demo", "other"], "version": 2}])
    );
    assert_eq!(
        s.payloads().await.last().unwrap(),
        &json!({"op": "edit", "id": 22, "dimension": "cycle", "key": "w52",
                "changed": ["body", "ends_on", "order", "starts_on", "title"]})
    );
    // An end before the stored start is refused; clearing the start allows it.
    let mut edit = json!({"ends_on": "2026-12-01", "ifVersion": {"group": 2}});
    let (status, err) = patch(&s, "22", "w2", edit.clone()).await;
    assert_eq!(
        (status, err["detail"]["path"].clone()),
        (StatusCode::UNPROCESSABLE_ENTITY, json!("/ends_on"))
    );
    // A stale edit is told so first: its end may fit the start it read.
    edit["ifVersion"] = json!({"group": 1});
    let (status, err) = patch(&s, "22", "w2b", edit.clone()).await;
    assert_eq!(
        (status, err["code"].clone()),
        (StatusCode::CONFLICT, json!("version_conflict"))
    );
    edit["ifVersion"] = json!({"group": 2});
    edit["starts_on"] = Value::Null;
    let (status, out) = patch(&s, "22", "w3", edit).await;
    assert_eq!((status, out), (StatusCode::OK, json!({"version": 3})));
    assert_eq!(event_count(&s).await, 2);
}

#[tokio::test]
async fn an_edit_replaces_the_projects() {
    let s = seeded().await;
    let to = |projects: Value, n: i64| json!({"projects": projects, "ifVersion": {"group": n}});
    let (status, out) = patch(&s, "21", "w1", to(json!(["other", "demo"]), 1)).await;
    assert_eq!((status, out), (StatusCode::OK, json!({"version": 2})));
    assert_eq!(list(&s).await[0]["projects"], json!(["demo", "other"]));
    let (status, _) = patch(&s, "21", "w2", to(json!(["other"]), 2)).await;
    assert_eq!(status, StatusCode::OK);
    let groups = list(&s).await;
    assert_eq!(groups[0]["projects"], json!(["other"]));
    assert_eq!(groups[1], w52());
    assert_eq!(
        s.payloads().await.last().unwrap()["changed"],
        json!(["projects"])
    );
    let (_, seen) = s.get(LIST, SESSION).await;
    assert_eq!(ids(&seen["groups"]), [22]);
}

#[tokio::test]
async fn a_group_closes_and_opens_again() {
    let s = seeded().await;
    let (status, _) = patch(
        &s,
        "22",
        "w1",
        json!({"closed": true, "ifVersion": {"group": 1}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let closed = list(&s).await[1].clone();
    assert_eq!(closed["closed"], true);
    let written: String = sqlx::query_scalar("SELECT MAX(created_at) FROM event")
        .fetch_one(s.store.pool())
        .await
        .unwrap();
    assert_eq!(closed["closed_at"], written);
    // Closing a closed group keeps when it was closed.
    let (status, out) = patch(
        &s,
        "21",
        "w2",
        json!({"closed": true, "title": "New", "ifVersion": {"group": 1}}),
    )
    .await;
    assert_eq!((status, out), (StatusCode::OK, json!({"version": 2})));
    assert_eq!(list(&s).await[0]["closed_at"], w51()["closed_at"]);
    let (status, _) = patch(
        &s,
        "21",
        "w3",
        json!({"closed": false, "ifVersion": {"group": 2}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let opened = &list(&s).await[0];
    assert_eq!(
        (&opened["closed"], &opened["closed_at"]),
        (&json!(false), &Value::Null)
    );
    assert_eq!(
        s.payloads().await.last().unwrap()["changed"],
        json!(["closed"])
    );
}

#[tokio::test]
async fn bad_edits_are_refused() {
    let s = seeded().await;
    for (i, (body, path)) in [
        (json!({"key": "w53"}), "/key"),
        (json!({"dimension": "epic"}), "/dimension"),
        (json!({"key": null}), "/key"),
        (json!({"title": null}), "/title"),
        (json!({"order": null}), "/order"),
        (json!({"closed": null}), "/closed"),
        (json!({"projects": null}), "/projects"),
        (json!({"projects": []}), "/projects"),
        (json!({"projects": ["nope"]}), "/projects/0"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut body = body;
        body["ifVersion"] = json!({"group": 1});
        let (status, err) = patch(&s, "21", &format!("e{i}"), body.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {err}");
        assert_eq!(err["code"], "field_invalid", "{body}");
        assert_eq!(err["detail"]["path"], path, "{body}");
    }
    for (i, (sent, status, code)) in [
        (Value::Null, StatusCode::BAD_REQUEST, "if_version_missing"),
        (
            json!({"plan": 1}),
            StatusCode::BAD_REQUEST,
            "if_version_unknown",
        ),
        (
            json!({"group": 9}),
            StatusCode::CONFLICT,
            "version_conflict",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let body = json!({"title": "T", "ifVersion": sent});
        let (got, err) = patch(&s, "21", &format!("v{i}"), body).await;
        assert_eq!((got, &err["code"]), (status, &json!(code)), "{err}");
        if code == "version_conflict" {
            assert_eq!(err["detail"]["versions"], json!({"group": 1}));
        }
    }
    for (i, id) in ["99", "021", "x"].into_iter().enumerate() {
        let body = json!({"title": "T", "ifVersion": {"group": 1}});
        let (status, err) = patch(&s, id, &format!("n{i}"), body).await;
        assert_eq!(
            (status, err["code"].clone()),
            (StatusCode::NOT_FOUND, json!("not_found")),
            "{id}"
        );
    }
    assert_eq!(event_count(&s).await, 0);
    assert_eq!(version(&s, 21).await, 1);
}

#[tokio::test]
async fn only_the_owner_writes() {
    let s = seeded().await;
    // Refused whatever the body or the id.
    for (i, (method, uri)) in [
        ("POST", LIST.to_owned()),
        ("PATCH", format!("{LIST}/21")),
        ("PATCH", format!("{LIST}/99")),
    ]
    .into_iter()
    .enumerate()
    {
        let (status, err) = s
            .send(
                method,
                &uri,
                Some(SESSION),
                Some(&format!("w{i}")),
                Some(json!({"key": 1})),
            )
            .await;
        assert_eq!(
            (status, err["code"].clone()),
            (StatusCode::FORBIDDEN, json!("out_of_scope")),
            "{method} {uri}"
        );
    }
    assert_eq!(event_count(&s).await, 0);
}
