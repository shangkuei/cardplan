//! Changing a workflow that cards follow, and moving a plan's cards to other workflows,
//! over HTTP.

mod common;

use axum::http::StatusCode;
use common::{SESSION, Server, server};
use serde_json::{Value, json};

const FLOW: &str = "/api/v1/workflows/demo/flow";

async fn send(s: &Server, method: &str, path: &str, key: &str, body: Value) -> (u16, Value) {
    let answer = s.send(method, path, Some(&s.owner), Some(key), Some(body));
    let (status, body) = answer.await;
    (status.as_u16(), body)
}

fn state(key: &str, class: &str) -> Value {
    json!({"key": key, "label": key, "class": class})
}

/// `todo`, `doing` and `checking` (both active), `done`; any move is open.
fn states() -> Value {
    json!([
        state("todo", "open"),
        state("doing", "active"),
        state("checking", "active"),
        state("done", "done"),
    ])
}

fn between(keys: &[&str]) -> Value {
    let all = keys.iter().map(|to| json!({"from": "*", "to": to}));
    all.collect()
}

/// A project workflow `flow`, and the plan `demo/p` whose types follow it, with card `A`
/// in `checking` (archived), `B` in `checking` and `C` in `todo`.
async fn with_cards() -> Server {
    let s = server().await;
    let flow = json!({"name": "flow", "initial": "todo", "states": states(),
                      "transitions": between(&["todo", "doing", "checking", "done"])});
    let made = send(&s, "POST", "/api/v1/workflows/demo", "w", flow).await;
    assert_eq!(made.0, 201, "{}", made.1);
    let plan =
        json!({"project": "demo", "slug": "p", "title": "P", "workflows": {"default": "flow"}});
    assert_eq!(send(&s, "POST", "/api/v1/plans", "p", plan).await.0, 201);
    for (code, ty, to) in [
        ("A", "op", "checking"),
        ("B", "op", "checking"),
        ("C", "code", "todo"),
    ] {
        let card = json!({"code": code, "title": code, "fields": {"type": {"name": ty}}});
        let (status, answer) = send(&s, "POST", "/api/v1/plans/demo/p/cards", code, card).await;
        assert_eq!(status, 201, "{answer}");
        if to != "todo" {
            let path = format!("/api/v1/cards/demo/{code}/status");
            let body = json!({"to": to, "force": true, "ifVersion": {"workflow": 1}});
            let (status, answer) = send(&s, "POST", &path, &format!("s{code}"), body).await;
            assert_eq!(status, 200, "{answer}");
        }
    }
    sqlx::query(
        "UPDATE card SET fields = json_set(fields, '$.lifecycle',
             json('{\"_v\": 1, \"archived_at\": \"2026-01-01T00:00:00.000Z\"}'))
          WHERE code = 'A' AND project_id = 1",
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    s
}

/// The cards of plan `p`: code, state and `workflow` version.
async fn placed(s: &Server) -> Vec<(String, String, i64)> {
    sqlx::query_as(
        "SELECT c.code, c.state, json_extract(c.fields, '$.workflow._v')
           FROM card c JOIN plan p ON p.id = c.plan_id WHERE p.slug = 'p' ORDER BY c.code",
    )
    .fetch_all(s.store.pool())
    .await
    .unwrap()
}

fn cards(rows: [(&str, &str, i64); 3]) -> Vec<(String, String, i64)> {
    rows.map(|(c, s, v)| (c.to_owned(), s.to_owned(), v)).into()
}

/// The events of the latest write: kind, card code, from and to.
async fn last_events(s: &Server) -> Vec<(String, Option<String>, Option<String>, Option<String>)> {
    sqlx::query_as(
        "SELECT e.kind, c.code, e.from_state, e.to_state
           FROM event e LEFT JOIN card c ON c.id = e.card_id
          WHERE e.write_id = (SELECT write_id FROM event ORDER BY id DESC LIMIT 1)
          ORDER BY e.seq",
    )
    .fetch_all(s.store.pool())
    .await
    .unwrap()
}

fn moved(first: &str, codes: &[&str], from: &str, to: &str) -> Vec<[Option<String>; 4]> {
    let some = |t: &str| Some(t.to_owned());
    let mut out = vec![[some(first), None, None, None]];
    out.extend((codes.iter()).map(|c| [some("status"), some(c), some(from), some(to)]));
    out
}

async fn events(s: &Server) -> Vec<[Option<String>; 4]> {
    let rows = last_events(s).await.into_iter();
    rows.map(|(kind, code, from, to)| [Some(kind), code, from, to])
        .collect()
}

#[tokio::test]
async fn additions_labels_and_field_rules_hold_at_once() {
    let s = with_cards().await;
    let before = placed(&s).await;
    let mut list = states();
    list[1]["label"] = json!("進行中");
    list[3]["rules"] = json!([{"rule": "require_field", "field": "extra.model"}]);
    list.as_array_mut().unwrap().push(state("later", "parked"));
    let body = json!({"ifVersion": {"workflow": 1}, "states": list,
                      "transitions": between(&["todo", "doing", "checking", "done", "later"])});
    let (status, answer) = send(&s, "PATCH", FLOW, "e1", body.clone()).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["version"], 2);
    let (_, all) = s.get("/api/v1/workflows/demo", SESSION).await;
    assert_eq!(all["workflows"][5], answer);
    assert_eq!(placed(&s).await, before);
    assert_eq!(events(&s).await, moved("workflow", &[], "", ""));
    let to = |to: &str| json!({"to": to, "ifVersion": {"workflow": 1}});
    let path = "/api/v1/cards/demo/C/status";
    let (status, err) = send(&s, "POST", path, "c1", to("done")).await;
    assert_eq!((status, &err["code"]), (422, &json!("field_required")));
    assert_eq!(send(&s, "POST", path, "c2", to("later")).await.0, 200);

    // The same again changes nothing; an old version is a conflict, none is refused.
    let mut again = body.clone();
    again["ifVersion"] = json!({"workflow": 2});
    let (status, same) = send(&s, "PATCH", FLOW, "e2", again).await;
    assert_eq!((status, same), (200, answer));
    let (status, err) = send(&s, "PATCH", FLOW, "e3", body).await;
    assert_eq!((status, &err["code"]), (409, &json!("version_conflict")));
    // Also when what is sent does not fit what is stored by now.
    let stale = json!({"ifVersion": {"workflow": 1}, "states": states()});
    let (status, err) = send(&s, "PATCH", FLOW, "e5", stale).await;
    assert_eq!((status, &err["code"]), (409, &json!("version_conflict")));
    let (status, err) = send(&s, "PATCH", FLOW, "e4", json!({"initial": "todo"})).await;
    assert_eq!((status, &err["code"]), (400, &json!("if_version_missing")));
}

#[tokio::test]
async fn a_removed_state_sends_its_cards_along() {
    let s = with_cards().await;
    let edit = |map: Option<Value>| {
        let mut body = json!({
            "ifVersion": {"workflow": 1},
            "states": [state("todo", "open"), state("doing", "active"), state("done", "done")],
            "transitions": between(&["todo", "doing", "done"]),
        });
        if let Some(map) = map {
            body["state_map"] = map;
        }
        body
    };
    let before = placed(&s).await;
    for (i, (map, code, detail)) in [
        (
            None,
            "workflow_locked",
            json!({"removed": ["checking"], "reclassed": [], "record_decision": false}),
        ),
        (
            Some(json!({"checking": "todo"})),
            "field_invalid",
            json!({"path": "/state_map/checking", "reason": "expected a state of the same class"}),
        ),
        (
            Some(json!({"checking": "gone"})),
            "field_invalid",
            json!({"path": "/state_map/checking", "reason": "expected a state of the same class"}),
        ),
        (
            Some(json!({"checking": "doing", "todo": "doing"})),
            "field_invalid",
            json!({"path": "/state_map/todo", "reason": "expected a state this change removes"}),
        ),
        (
            Some(json!({"checking": 1})),
            "field_invalid",
            json!({"path": "/state_map/checking", "reason": "expected a state"}),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let (status, err) = send(&s, "PATCH", FLOW, &format!("r{i}"), edit(map)).await;
        assert_eq!((status, &err["code"]), (422, &json!(code)), "{err}");
        for (key, value) in detail.as_object().unwrap() {
            assert_eq!(&err["detail"][key], value, "{err}");
        }
    }
    assert_eq!(placed(&s).await, before);
    // The move runs no rule, and takes archived cards along, those of an archived plan too.
    sqlx::query("UPDATE plan SET status = 'archived' WHERE slug = 'p'")
        .execute(s.store.pool())
        .await
        .unwrap();
    let mut body = edit(Some(json!({"checking": "doing"})));
    body["states"][1]["rules"] = json!([{"rule": "require_field", "field": "extra.model"}]);
    let (status, answer) = send(&s, "PATCH", FLOW, "ok", body).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(
        placed(&s).await,
        cards([("A", "doing", 3), ("B", "doing", 3), ("C", "todo", 1)])
    );
    assert_eq!(
        events(&s).await,
        moved("workflow", &["A", "B"], "checking", "doing")
    );
    // A status-only import knows such an event by this payload.
    let ops: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT payload ->> '$.op' FROM event WHERE kind = 'status' ORDER BY id DESC LIMIT 2",
    )
    .fetch_all(s.store.pool())
    .await
    .unwrap();
    assert_eq!(
        ops,
        [Some("state_map".to_owned()), Some("state_map".to_owned())]
    );
    let (status, card) = s.get("/api/v1/cards/demo/B", &s.owner).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(card["versions"]["workflow"], 3, "{card}");
}

#[tokio::test]
async fn a_map_may_name_a_removed_state_no_card_is_in() {
    let s = with_cards().await;
    let before = placed(&s).await;
    let body = json!({
        "ifVersion": {"workflow": 1},
        "states": [state("todo", "open"), state("checking", "active"), state("done", "done")],
        "transitions": between(&["todo", "checking", "done"]),
        "state_map": {"doing": "checking"},
    });
    let (status, answer) = send(&s, "PATCH", FLOW, "e1", body).await;
    assert_eq!((status, &answer["version"]), (200, &json!(2)), "{answer}");
    assert_eq!(placed(&s).await, before);
    assert_eq!(events(&s).await, moved("workflow", &[], "", ""));
}

#[tokio::test]
async fn a_state_with_cards_keeps_its_class_and_its_decisions() {
    let s = with_cards().await;
    let edit = |list: Value| json!({"ifVersion": {"workflow": 1}, "states": list});
    // `checking` keeps its key but would become parked.
    let mut parked = states();
    parked[2]["class"] = json!("parked");
    let mut recording = states();
    recording[3]["rules"] = json!([{"rule": "record_decision"}]);
    for (key, list, detail) in [
        (
            "c1",
            &parked,
            json!({"removed": [], "reclassed": ["checking"], "record_decision": false}),
        ),
        (
            "c2",
            &recording,
            json!({"removed": [], "reclassed": [], "record_decision": true}),
        ),
    ] {
        let (status, err) = send(&s, "PATCH", FLOW, key, edit(list.clone())).await;
        assert_eq!((status, &err["code"]), (422, &json!("workflow_locked")));
        assert_eq!(err["detail"], detail);
    }
    // Both hold for a workflow no card follows, whatever other workflows' cards do.
    let copy = json!({"name": "free", "copy_of": "flow"});
    let made = send(&s, "POST", "/api/v1/workflows/demo", "w2", copy).await;
    assert_eq!(made.0, 201);
    parked[3] = recording[3].clone();
    let free = "/api/v1/workflows/demo/free";
    let (status, answer) = send(&s, "PATCH", free, "c3", edit(parked.clone())).await;
    assert_eq!(status, 200, "{answer}");
    // Once a card follows it, the decisions stay too.
    let plan = json!({"project": "demo", "slug": "d", "title": "D",
                      "workflows": {"default": "free"}});
    assert_eq!(send(&s, "POST", "/api/v1/plans", "d", plan).await.0, 201);
    let card = json!({"code": "D1", "title": "D1", "fields": {"type": {"name": "op"}}});
    let made = send(&s, "POST", "/api/v1/plans/demo/d/cards", "d1", card).await;
    assert_eq!(made.0, 201, "{}", made.1);
    parked[3]["rules"] = json!([]);
    let body = json!({"ifVersion": {"workflow": 2}, "states": parked});
    let (status, err) = send(&s, "PATCH", free, "c4", body).await;
    assert_eq!((status, &err["code"]), (422, &json!("workflow_locked")));
    assert_eq!(err["detail"]["record_decision"], true);
}

#[tokio::test]
async fn only_an_owner_changes_only_the_projects_own() {
    let s = with_cards().await;
    let body = json!({"ifVersion": {"workflow": 1}, "initial": "todo"});
    for (key, path, status, code) in [
        ("o1", "/api/v1/workflows/demo/merge", 422, "workflow_locked"),
        ("o2", "/api/v1/workflows/demo/none", 404, "not_found"),
        ("o3", "/api/v1/workflows/other/flow", 404, "not_found"),
    ] {
        let (got, err) = send(&s, "PATCH", path, key, body.clone()).await;
        assert_eq!((got, &err["code"]), (status, &json!(code)), "{path}");
    }
    let sent = s.send("PATCH", FLOW, Some(SESSION), Some("x"), Some(body));
    let (status, err) = sent.await;
    assert_eq!(
        (status, &err["code"]),
        (StatusCode::FORBIDDEN, &json!("out_of_scope"))
    );
    let mut bad = states();
    bad[0]["rules"] = json!([{"rule": "require_field", "field": "extra.nope"}]);
    let body = json!({"ifVersion": {"workflow": 1}, "states": bad});
    let (status, err) = send(&s, "PATCH", FLOW, "b", body).await;
    assert_eq!(
        (status, &err["detail"]["path"]),
        (422, &json!("/states/0/rules/0/field"))
    );
}

#[tokio::test]
async fn a_plan_takes_its_cards_to_other_workflows() {
    let s = with_cards().await;
    let patch = async |key: &str, body: Value| {
        let mut body = body;
        body["ifVersion"] = json!({"plan": 1});
        send(&s, "PATCH", "/api/v1/plans/demo/p", key, body).await
    };
    let merge = |map: Value| json!({"workflows": {"default": "merge"}, "state_map": map});
    let before = placed(&s).await;
    let (status, err) = patch("p0", json!({"workflows": {"default": "merge"}})).await;
    assert_eq!((status, &err["code"]), (422, &json!("workflow_locked")));
    assert_eq!(err["detail"], json!({"types": ["op"]}));
    for (key, body, path) in [
        (
            "p1",
            merge(json!({"checking": "todo"})),
            "/state_map/checking",
        ),
        (
            "p2",
            merge(json!({"checking": "doing", "nope": "todo"})),
            "/state_map/nope",
        ),
        (
            "p6",
            merge(json!({"checking": "doing", "todo": "todo"})),
            "/state_map/todo",
        ),
        (
            "p3",
            json!({"state_map": {"checking": "doing"}}),
            "/state_map",
        ),
        ("p4", merge(json!([])), "/state_map"),
    ] {
        let (status, err) = patch(key, body).await;
        assert_eq!(
            (status, &err["detail"]["path"]),
            (422, &json!(path)),
            "{err}"
        );
    }
    // A workflow that records decisions takes none of these cards, mapped or not.
    let decide = json!({"workflows": {"default": "flow", "op": "deferrable-decide"},
                        "state_map": {"checking": "doing"}});
    let (status, err) = patch("p5", decide).await;
    assert_eq!((status, &err["code"]), (422, &json!("workflow_locked")));
    assert_eq!(placed(&s).await, before);

    let (status, answer) = patch("ok", merge(json!({"checking": "doing"}))).await;
    assert_eq!((status, answer), (200, json!({"version": 2})));
    assert_eq!(
        placed(&s).await,
        cards([("A", "doing", 3), ("B", "doing", 3), ("C", "todo", 1)])
    );
    assert_eq!(
        events(&s).await,
        moved("plan", &["A", "B"], "checking", "doing")
    );
    let (_, plan) = s.get("/api/v1/plans/demo/p", &s.owner).await;
    assert_eq!(plan["plan"]["workflows"], json!({"default": "merge"}));
}

#[tokio::test]
async fn only_cards_that_follow_the_workflow_move_and_keep_their_claim() {
    let s = with_cards().await;
    // Of plan `p`, `op` keeps following `flow` by its own entry and `code` by the default;
    // plan `q` follows it by default, but not for `op`.
    let copy = json!({"name": "same", "copy_of": "flow"});
    let made = send(&s, "POST", "/api/v1/workflows/demo", "w2", copy).await;
    assert_eq!(made.0, 201);
    let to = json!({"ifVersion": {"plan": 1}, "workflows": {"default": "same", "op": "flow"}});
    let (status, answer) = send(&s, "PATCH", "/api/v1/plans/demo/p", "p1", to).await;
    assert_eq!(status, 200, "{answer}");
    let plan = json!({"project": "demo", "slug": "q", "title": "Q",
                      "workflows": {"default": "flow", "op": "same"}});
    assert_eq!(send(&s, "POST", "/api/v1/plans", "q", plan).await.0, 201);
    let card = json!({"code": "Q1", "title": "Q1", "fields": {"type": {"name": "op"}}});
    let made = send(&s, "POST", "/api/v1/plans/demo/q/cards", "q1", card).await;
    assert_eq!(made.0, 201);
    for code in ["Q1", "C"] {
        let path = format!("/api/v1/cards/demo/{code}/status");
        let body = json!({"to": "checking", "force": true, "ifVersion": {"workflow": 1}});
        let (status, answer) = send(&s, "POST", &path, &format!("m{code}"), body).await;
        assert_eq!(status, 200, "{answer}");
    }
    sqlx::query(
        "UPDATE card SET fields = json_set(fields, '$.workflow.claim_hash', 'h',
             '$.workflow.claimed_at', 't', '$.workflow.note', 'n', '$.workflow.pr', 7,
             '$.audit', json('{\"updated_at\": \"2026-01-01T00:00:00.000Z\", \"updated_by\": \"x\"}'))
          WHERE code = 'B' AND project_id = 1",
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let body = json!({
        "ifVersion": {"workflow": 1}, "state_map": {"checking": "doing"},
        "states": [state("todo", "open"), state("doing", "active"), state("done", "done")],
        "transitions": between(&["todo", "doing", "done"]),
    });
    let first = send(&s, "PATCH", FLOW, "e", body.clone()).await;
    assert_eq!(first.0, 200, "{}", first.1);
    // The same write again answers from its receipt and moves nothing twice.
    assert_eq!(send(&s, "PATCH", FLOW, "e", body).await, first);
    let states: Vec<(String, String)> = sqlx::query_as(
        "SELECT code, state FROM card WHERE code IN ('A', 'B', 'C', 'Q1') AND project_id = 1
          ORDER BY code",
    )
    .fetch_all(s.store.pool())
    .await
    .unwrap();
    let states: Vec<(&str, &str)> = states.iter().map(|(c, s)| (&c[..], &s[..])).collect();
    assert_eq!(
        states,
        [
            ("A", "doing"),
            ("B", "doing"),
            ("C", "checking"),
            ("Q1", "checking")
        ]
    );
    let fields: String =
        sqlx::query_scalar("SELECT fields FROM card WHERE code = 'B' AND project_id = 1")
            .fetch_one(s.store.pool())
            .await
            .unwrap();
    let fields: Value = serde_json::from_str(&fields).unwrap();
    assert_eq!(
        fields["workflow"],
        json!({"_v": 3, "state": "doing", "claim_hash": "h", "claimed_at": "t",
               "note": "n", "pr": 7})
    );
    let audit = &fields["audit"];
    assert_eq!(audit["created_at"], "2026-01-01T00:00:00.000Z");
    assert_eq!(audit["created_by"], "x");
    assert_ne!(audit["updated_at"], audit["created_at"]);
}
