//! Plans whose card types follow workflows of their own, over HTTP.

mod common;

use axum::http::StatusCode;
use common::{Server, server};
use serde_json::{Value, json};

/// Plan `p` of `demo`: `code` cards follow `merge-pr`, `op` cards `deferrable-decide`, the
/// rest `deferrable`; `note` is a third type.
async fn setup() -> Server {
    let s = server().await;
    s.sql(
        r#"UPDATE schema_def SET body = '{"types": {"code": {}, "op": {}, "note": {}}}'
           WHERE name = 'type'"#,
    )
    .await;
    let plan = json!({"project": "demo", "slug": "p", "title": "P", "workflows":
        {"default": "deferrable", "code": "merge-pr", "op": "deferrable-decide"}});
    let (status, answer) = post(&s, "plans", "plan", plan.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    assert_eq!(answer["workflows"], plan["workflows"]);
    s
}

async fn post(s: &Server, path: &str, key: &str, body: Value) -> (StatusCode, Value) {
    let path = format!("/api/v1/{path}");
    s.send("POST", &path, Some(&s.owner), Some(key), Some(body))
        .await
}

/// Adds a card of `ty` with `links`.
async fn add(s: &Server, code: &str, ty: &str, links: Value) {
    let new = json!({"code": code, "title": code,
        "fields": {"type": {"name": ty}, "links": {"items": links}}});
    let (status, answer) = post(s, "plans/demo/p/cards", code, new).await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
}

/// Moves `code` to `to` at its current version; the refusal's code when it is refused.
async fn move_to(s: &Server, code: &str, to: &str, note: &str) -> Result<(), String> {
    let version = card(s, code).await["versions"]["workflow"].clone();
    let body = json!({"to": to, "note": note, "ifVersion": {"workflow": version}});
    let key = format!("{code}-{to}-{version}-{}", note.len());
    let (status, answer) = post(s, &format!("cards/demo/{code}/status"), &key, body).await;
    match status {
        StatusCode::OK => Ok(()),
        _ => Err(answer["code"].as_str().unwrap().to_owned()),
    }
}

async fn read(s: &Server, path: &str) -> Value {
    let (status, answer) = s.get(&format!("/api/v1/{path}"), &s.owner).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    answer
}

async fn card(s: &Server, code: &str) -> Value {
    read(s, &format!("cards/demo/{code}")).await
}

fn refused(code: &str) -> Result<(), String> {
    Err(code.to_owned())
}

#[tokio::test]
async fn each_type_moves_by_its_own_workflow() {
    let s = setup().await;
    for (code, ty, workflow, done) in [
        ("C1", "code", "merge-pr", "merged"),
        ("O1", "op", "deferrable-decide", "done"),
        ("N1", "note", "deferrable", "done"),
    ] {
        add(&s, code, ty, json!([])).await;
        let prime = read(&s, &format!("cards/demo/{code}/prime")).await;
        assert_eq!(prime["plan"]["workflow"], workflow);
        assert_eq!(prime["plan"]["done_state"], done);
        move_to(&s, code, "doing", "").await.unwrap();
    }
    assert_eq!(
        move_to(&s, "C1", "review", "").await,
        refused("field_required")
    );
    move_to(&s, "N1", "review", "").await.unwrap();
    move_to(&s, "O1", "review", "").await.unwrap();
    assert_eq!(
        move_to(&s, "O1", "done", "").await,
        refused("decision_empty")
    );
    move_to(&s, "O1", "done", "We take A.").await.unwrap();
    // `done` is a state of the default workflow only.
    assert_eq!(
        move_to(&s, "C1", "done", "").await,
        refused("field_invalid")
    );
    let plan = read(&s, "plans/demo/p").await;
    assert_eq!(plan["decisions"][0]["card"], "O1");
    assert_eq!(plan["decisions"][0]["body"], "We take A.");
    assert_eq!(plan["stats"]["done"], 1);
}

#[tokio::test]
async fn a_card_of_a_deciding_workflow_counts_and_gates_as_a_decision() {
    let s = setup().await;
    add(&s, "O1", "op", json!([])).await;
    add(&s, "N1", "note", json!([{"to": "O1", "kind": "finish"}])).await;
    let stats = read(&s, "plans/demo/p").await["stats"].clone();
    assert_eq!(
        (&stats["to_decide"], &stats["ready"]),
        (&json!(1), &json!(1))
    );
    let next = read(&s, "next").await;
    let decide = |code: &str| {
        let cards = next["cards"].as_array().unwrap();
        cards.iter().find(|c| c["code"] == code).unwrap()["decide"].clone()
    };
    assert_eq!((decide("O1"), decide("N1")), (json!(true), json!(false)));

    // The workflow decides, even for a type the settings lack.
    s.sql(r#"UPDATE schema_def SET body = '{"types": {"note": {}}}' WHERE name = 'type'"#)
        .await;
    let next = read(&s, "next").await;
    let cards = next["cards"].as_array().unwrap();
    let o1 = cards.iter().find(|c| c["code"] == "O1").unwrap();
    assert_eq!(o1["decide"], true);
    s.sql(
        r#"UPDATE schema_def SET body = '{"types": {"op": {}, "note": {}}}' WHERE name = 'type'"#,
    )
    .await;

    for (code, state) in [
        ("O1", "doing"),
        ("O1", "review"),
        ("N1", "doing"),
        ("N1", "review"),
    ] {
        move_to(&s, code, state, "").await.unwrap();
    }
    move_to(&s, "O1", "done", "We take A.").await.unwrap();
    let open = async || read(&s, "cards/demo/N1/prime").await["gates_open"].clone();
    assert_eq!(open().await, json!([]));
    // A decision superseded or reopened no longer opens the gate.
    s.sql("UPDATE decision SET reopened_at = 't'").await;
    assert_ne!(open().await, json!([]));
    assert_eq!(move_to(&s, "N1", "done", "").await, refused("gate_open"));
}

#[tokio::test]
async fn a_new_type_starts_the_card_again_when_its_workflow_lacks_the_state() {
    let s = setup().await;
    // `deferrable` starts in `backlog` here.
    for sql in [
        "INSERT INTO workflow (id, name) VALUES (99, 'own')",
        "INSERT INTO workflow_state (workflow_id, key, label, class, ord, is_initial) VALUES
           (99, 'backlog', 'B', 'open', 1, 1), (99, 'todo', 'T', 'active', 2, 0),
           (99, 'done', 'D', 'done', 3, 0)",
        "UPDATE plan_workflow SET workflow_id = 99 WHERE type = 'op'",
    ] {
        s.sql(sql).await;
    }
    for code in ["C1", "C2", "C3"] {
        add(&s, code, "code", json!([])).await;
    }
    let patch = async |code: &str, ty: &str| {
        let path = format!("/api/v1/cards/demo/{code}");
        let body = json!({"fields": {"type": {"name": ty}}, "ifVersion": {"type": 1}});
        let (status, answer) = s
            .send("PATCH", &path, Some(&s.owner), Some(ty), Some(body))
            .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        card(&s, code).await["fields"]["workflow"]["state"].clone()
    };
    let last = async || {
        sqlx::query_as::<_, (Option<String>, Option<String>)>(
            "SELECT from_state, to_state FROM event ORDER BY id DESC LIMIT 1",
        )
        .fetch_one(s.store.pool())
        .await
        .unwrap()
    };
    let moved = (Some("todo".to_owned()), Some("backlog".to_owned()));
    assert_eq!(patch("C1", "note").await, "todo");
    assert_eq!(last().await, (None, None));
    assert_eq!(patch("C2", "op").await, "backlog");
    assert_eq!(last().await, moved);

    // An apply does not touch status, so it leaves that to the card's own edit.
    let file = "cards: [{code: C3, fields: {type: {name: op}}}]";
    let (status, answer) = s
        .post_text("/api/v1/plans/demo/p/apply", &s.owner, Some("f"), file)
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["code"], "card_active");
    assert_eq!(answer["detail"]["path"], "/cards/0/fields/type/name");
    assert_eq!(answer["detail"]["card"], "C3", "{answer}");
    let file = "cards: [{code: C3, fields: {type: {name: note}}}]";
    let (status, answer) = s
        .post_text("/api/v1/plans/demo/p/apply", &s.owner, Some("g"), file)
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let c3 = card(&s, "C3").await;
    assert_eq!(c3["fields"]["type"]["name"], "note");
    assert_eq!(c3["fields"]["workflow"]["state"], "todo");
    assert_eq!(c3["versions"]["workflow"], 1);
}

#[tokio::test]
async fn an_apply_changes_only_the_workflows_it_names() {
    let s = setup().await;
    add(&s, "C1", "code", json!([])).await;
    let apply = async |key: &str, file: &str| {
        s.post_text("/api/v1/plans/demo/p/apply", &s.owner, Some(key), file)
            .await
    };
    let workflows = async || read(&s, "plans/demo/p").await["plan"]["workflows"].clone();
    let stored = workflows().await;
    let (status, answer) = apply("a1", "plan: {workflows: {default: deferrable}}").await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(workflows().await, stored);
    let (status, answer) = apply("a2", "plan: {workflows: {note: merge}}").await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let mut want = stored;
    want["note"] = json!("merge");
    assert_eq!(workflows().await, want);
}
