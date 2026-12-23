//! Listing workflows and adding a project's own, over HTTP, and plans that use them.

mod common;

use axum::http::StatusCode;
use cardplan_core::module::{CardModule, Effect, InboxKind, Reject, WriteContext};
use cardplan_core::workflow::RuleDef;
use common::{SESSION, Server, moves, server, server_with};
use serde_json::{Value, json};

const DEMO: &str = "/api/v1/workflows/demo";

async fn post(s: &Server, path: &str, key: &str, body: Value) -> (u16, Value) {
    let answer = s.send("POST", path, Some(&s.owner), Some(key), Some(body));
    let (status, body) = answer.await;
    (status.as_u16(), body)
}

/// Three states, a rule on the way into `done`, which only the owner may take, from any
/// state.
fn own(name: &str) -> Value {
    json!({
        "name": name,
        "initial": "todo",
        "states": [
            {"key": "todo", "label": "還沒開", "class": "open"},
            {"key": "doing", "label": " 進行中 ", "class": "active"},
            {"key": "done", "label": "完成", "class": "done"},
        ],
        "transitions": [
            {"from": "todo", "to": "doing", "by": ["session"]},
            {"from": "*", "to": "done", "by": ["owner"],
             "rules": [{"rule": "require_field", "field": "extra.model"}]},
        ],
    })
}

async fn names(s: &Server, project: &str) -> Vec<String> {
    let path = format!("/api/v1/workflows/{project}");
    let (status, list) = s.get(&path, &s.owner).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let list = list["workflows"].as_array().unwrap().iter();
    list.map(|w| w["name"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn a_project_adds_a_workflow_and_reads_it_back() {
    let s = server().await;
    let (status, added) = post(&s, DEMO, "w1", own("small")).await;
    assert_eq!(status, 201, "{added}");
    assert_eq!(
        (&added["name"], &added["builtin"], &added["version"]),
        (&json!("small"), &json!(false), &json!(1))
    );
    assert_eq!(added["transitions"][0]["from"], "*");
    assert_eq!(added["states"][1]["label"], "進行中");
    let (_, list) = s.get(DEMO, SESSION).await;
    let list = list["workflows"].as_array().unwrap();
    assert_eq!(list.len(), 6);
    assert_eq!(list[5], added);
    assert_eq!(list[0]["name"], "merge");
    assert_eq!(list[0]["builtin"], true);
    // The write again answers the same; the name again is taken, but not in another
    // project.
    assert_eq!(post(&s, DEMO, "w1", own("small")).await, (201, added));
    let (status, err) = post(&s, DEMO, "w2", own("small")).await;
    assert_eq!((status, &err["code"]), (409, &json!("conflict")));
    assert_eq!(err["detail"]["constraint"], "workflow_name_taken");
    let mut other = own("small");
    other["transitions"][1]["rules"] = json!([]);
    let (status, err) = post(&s, "/api/v1/workflows/other", "w3", other).await;
    assert_eq!(status, 201, "{err}");
    assert_eq!(names(&s, "other").await[5..], ["small"]);
    let events: Vec<(String, String)> =
        sqlx::query_as("SELECT kind, payload FROM event WHERE project_id = 1 ORDER BY id")
            .fetch_all(s.store.pool())
            .await
            .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, "workflow");
    let payload: Value = serde_json::from_str(&events[0].1).unwrap();
    assert_eq!(payload, json!({"op": "add", "name": "small"}));
}

#[tokio::test]
async fn a_copy_takes_the_states_transitions_and_rules_of_its_source() {
    let s = server().await;
    let copy = json!({"name": "mine", "copy_of": "merge-pr"});
    let (status, mine) = post(&s, DEMO, "w1", copy).await;
    assert_eq!(status, 201, "{mine}");
    let (_, list) = s.get(DEMO, &s.owner).await;
    let source = &list["workflows"][2];
    assert_eq!(source["name"], "merge-pr");
    assert_eq!(mine["states"], source["states"]);
    let sorted = |w: &Value| {
        let mut list = w["transitions"].as_array().unwrap().clone();
        list.sort_by_key(|t| t.to_string());
        list
    };
    assert_eq!(sorted(&mine), sorted(source));
    assert_eq!(list["workflows"][5], mine);
    let again = json!({"name": "again", "copy_of": "mine"});
    let (status, again) = post(&s, DEMO, "w2", again).await;
    assert_eq!(status, 201, "{again}");
    assert_eq!(again["transitions"], mine["transitions"]);
    for (key, body, path) in [
        ("w3", json!({"name": "x", "copy_of": "gone"}), "/copy_of"),
        (
            "w4",
            json!({"name": "x", "copy_of": "merge", "initial": "todo"}),
            "/initial",
        ),
        ("w5", json!({"name": "x", "copy_of": null}), "/copy_of"),
    ] {
        let (status, err) = post(&s, DEMO, key, body).await;
        assert_eq!(
            (status, &err["detail"]["path"]),
            (422, &json!(path)),
            "{err}"
        );
    }
}

#[tokio::test]
async fn a_bad_workflow_is_refused_where_it_is_wrong() {
    let s = server().await;
    let with = |pointer: &str, value: Value| {
        let mut body = own("small");
        *body.pointer_mut(pointer).unwrap() = value;
        body
    };
    let field = "/transitions/1/rules/0/field";
    for (body, path) in [
        (own("Small"), "/name"),
        (own("merge"), "/name"),
        (with("/states/0/label", json!(" ")), "/states/0/label"),
        (with("/states/0/class", json!("later")), "/states/0/class"),
        (with("/transitions/0/to", json!("gone")), "/transitions"),
        (
            with(
                "/states/1",
                json!({"key": "doing", "label": "進行中", "class": "active",
                       "rules": [{"rule": "require_field", "field": "extra.nope"}]}),
            ),
            "/states/1/rules/0/field",
        ),
        (
            with("/transitions/1/rules/0/rule", json!("fly")),
            "/transitions/1/rules/0/rule",
        ),
        (
            with(field, json!("extra.nope")),
            "/transitions/1/rules/0/field",
        ),
        (
            with(field, json!("nope.model")),
            "/transitions/1/rules/0/field",
        ),
        (
            with(
                "/transitions/1/rules",
                json!([{"rule": "require_field", "field": "workflow.pr"},
                       {"rule": "require_field", "field": "extra.model"},
                       {"rule": "require_field", "field": "workflow.pr"}]),
            ),
            "/transitions/1/rules/2",
        ),
        (with("/states", json!(vec![json!({}); 51])), "/states"),
        (
            with("/transitions", json!(vec![json!({}); 201])),
            "/transitions",
        ),
        (
            with("/transitions/1/rules", json!(vec![json!({}); 11])),
            "/transitions/1/rules",
        ),
        (
            with(
                "/transitions/1/rules/0",
                json!({"rule": "require_field", "field": "workflow.pr", "x": 1}),
            ),
            "/transitions/1/rules/0/x",
        ),
    ] {
        let (status, err) = post(&s, DEMO, "w1", body).await;
        assert_eq!(
            (status, &err["code"], &err["detail"]["path"]),
            (422, &json!("field_invalid"), &json!(path)),
            "{err}"
        );
    }
    assert_eq!(names(&s, "demo").await.len(), 5);
}

#[tokio::test]
async fn only_owners_add_and_only_readers_list() {
    let s = server().await;
    let sent = s.send("POST", DEMO, Some(SESSION), Some("w1"), Some(own("small")));
    let (status, err) = sent.await;
    assert_eq!(
        (status, &err["code"]),
        (StatusCode::FORBIDDEN, &json!("out_of_scope"))
    );
    let (status, _) = s.get("/api/v1/workflows/other", SESSION).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = s.get("/api/v1/workflows/none", SESSION).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = s.get("/api/v1/workflows/none", &s.owner).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        post(&s, "/api/v1/workflows/none", "w2", own("small"))
            .await
            .0,
        404
    );
}

#[tokio::test]
async fn plans_follow_the_projects_own_workflows() {
    let s = server().await;
    assert_eq!(post(&s, DEMO, "w1", own("small")).await.0, 201);
    let mut other = own("theirs");
    other["transitions"][1]["rules"] = json!([]);
    assert_eq!(
        post(&s, "/api/v1/workflows/other", "w2", other).await.0,
        201
    );
    // Another project's workflow is not known here.
    let plan = |workflows: Value| json!({"project": "demo", "slug": "p", "title": "P", "workflows": workflows});
    let (status, err) = post(
        &s,
        "/api/v1/plans",
        "w3",
        plan(json!({"default": "theirs"})),
    )
    .await;
    assert_eq!(
        (status, &err["detail"]["path"]),
        (422, &json!("/workflows/default"))
    );
    let workflows = json!({"default": "small", "op": "merge", "code": "small"});
    let (status, answer) = post(&s, "/api/v1/plans", "w4", plan(workflows.clone())).await;
    assert_eq!(status, 201, "{answer}");
    let (_, read) = s.get("/api/v1/plans/demo/p", &s.owner).await;
    assert_eq!(read["plan"]["workflows"], workflows);

    let card = json!({"code": "S1", "title": "S", "fields": {"type": {"name": "code"}}});
    let (status, answer) = post(&s, "/api/v1/plans/demo/p/cards", "c1", card).await;
    assert_eq!(status, 201, "{answer}");
    let (_, prime) = s.get("/api/v1/cards/demo/S1/prime", &s.owner).await;
    assert_eq!(prime["plan"]["workflow"], "small");
    // The move to `doing` is a session's alone.
    assert_eq!(moves(&prime), json!(["done"]));
    assert_eq!(prime["allowed_next"][0]["missing"], json!(["extra.model"]));
    // The stored transition from any state takes its rule along.
    let done = json!({"to": "done", "ifVersion": {"workflow": 1}});
    let (status, err) = post(&s, "/api/v1/cards/demo/S1/status", "c2", done.clone()).await;
    assert_eq!(
        (status, &err["code"]),
        (422, &json!("field_required")),
        "{err}"
    );
    let edit = json!({"fields": {"extra": {"model": "m"}}, "ifVersion": {"extra": 0}});
    let sent = s.send(
        "PATCH",
        "/api/v1/cards/demo/S1",
        Some(&s.owner),
        Some("c3"),
        Some(edit),
    );
    let (status, answer) = sent.await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (status, answer) = post(&s, "/api/v1/cards/demo/S1/status", "c4", done).await;
    assert_eq!(status, 200, "{answer}");

    // A stored plan may take one up, unless its cards do not fit it.
    let edit = |version: u64, workflows: Value| json!({"ifVersion": {"plan": version}, "workflows": workflows});
    let patch = async |key: &str, body: Value| {
        let path = "/api/v1/plans/demo/p";
        s.send("PATCH", path, Some(&s.owner), Some(key), Some(body))
            .await
    };
    let (status, err) = patch("p1", edit(1, json!({"default": "merge"}))).await;
    assert_eq!(
        (status.as_u16(), &err["code"]),
        (422, &json!("workflow_locked"))
    );
    let next = json!({"default": "merge", "code": "small", "op": "small"});
    let (status, answer) = patch("p2", edit(1, next.clone())).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (_, read) = s.get("/api/v1/plans/demo/p", &s.owner).await;
    assert_eq!(read["plan"]["workflows"], next);
    let file = "plan: {workflows: {op: theirs}}";
    let apply = "/api/v1/plans/demo/p/apply";
    let (status, err) = s.post_text(apply, &s.owner, Some("a1"), file).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(err["detail"]["path"], "/plan/workflows/op", "{err}");
    let file = "plan: {workflows: {task: small}}";
    let (status, answer) = s.post_text(apply, &s.owner, Some("a2"), file).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
}

#[tokio::test]
async fn projects_with_one_name_follow_their_own_workflow() {
    let s = server().await;
    let mut theirs = own("small");
    theirs["states"][0]["key"] = json!("new");
    theirs["initial"] = json!("new");
    theirs["transitions"] = json!([{"from": "new", "to": "doing"}, {"from": "*", "to": "done"}]);
    for (project, workflow, first) in [("demo", own("small"), "todo"), ("other", theirs, "new")] {
        let path = format!("/api/v1/workflows/{project}");
        let (status, answer) = post(&s, &path, &format!("w-{project}"), workflow).await;
        assert_eq!(status, 201, "{answer}");
        let plan = json!({"project": project, "slug": "p", "title": "P",
                          "workflows": {"default": "small", "code": "small"}});
        let (status, answer) = post(&s, "/api/v1/plans", &format!("p-{project}"), plan).await;
        assert_eq!(status, 201, "{answer}");
        let path = format!("/api/v1/plans/{project}/p");
        let edit =
            json!({"ifVersion": {"plan": 1}, "workflows": {"default": "small", "op": "small"}});
        let key = format!("e-{project}");
        let sent = s.send("PATCH", &path, Some(&s.owner), Some(&key), Some(edit));
        let (status, answer) = sent.await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let initial: Vec<String> = sqlx::query_scalar(
            "SELECT s.key FROM plan p JOIN project r ON r.id = p.project_id
               JOIN workflow_state s ON s.is_initial = 1 AND (s.workflow_id = p.workflow_id
                 OR s.workflow_id IN (SELECT workflow_id FROM plan_workflow WHERE plan_id = p.id))
              WHERE r.slug = ?1 AND p.slug = 'p'",
        )
        .bind(project)
        .fetch_all(s.store.pool())
        .await
        .unwrap();
        assert_eq!(initial, [first]);
    }
}

#[tokio::test]
async fn a_name_that_a_workflow_of_no_project_has_is_taken() {
    let s = server().await;
    sqlx::query("INSERT INTO workflow (name) VALUES ('small')")
        .execute(s.store.pool())
        .await
        .unwrap();
    let (status, err) = post(&s, DEMO, "w1", own("small")).await;
    assert_eq!(status, 409, "{err}");
    assert_eq!(err["detail"]["constraint"], "workflow_name_taken");
}

#[tokio::test]
async fn a_project_has_at_most_200_workflows() {
    let s = server().await;
    for sql in [
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 200)
         INSERT INTO workflow (name, project_id) SELECT '1/w' || i, 1 FROM n",
        "INSERT INTO workflow_state (workflow_id, key, label, class, ord, is_initial, rules)
         SELECT w.id, s.key, s.label, s.class, s.ord, s.is_initial, s.rules
           FROM workflow w JOIN workflow_state s ON s.workflow_id = 1
          WHERE w.project_id = 1",
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    let (status, err) = post(&s, DEMO, "w1", own("small")).await;
    assert_eq!(
        (status, &err["detail"]["path"]),
        (422, &json!("/name")),
        "{err}"
    );
}

#[tokio::test]
async fn a_field_only_a_plan_adds_cannot_be_required() {
    let s = server().await;
    let layer = r#"{"properties": {"only_here": {"type": "string"}}}"#;
    sqlx::query(
        "INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at)
         VALUES (1, 1, 'extra', ?1, 1, '2026-01-01T00:00:00Z')",
    )
    .bind(layer)
    .execute(s.store.pool())
    .await
    .unwrap();
    let mut body = own("small");
    body["transitions"][1]["rules"][0]["field"] = json!("extra.only_here");
    let (status, err) = post(&s, DEMO, "w1", body).await;
    assert_eq!(
        (status, &err["detail"]["path"]),
        (422, &json!("/transitions/1/rules/0/field")),
        "{err}"
    );
}

/// A plugin with a rule that asks the owner, whatever the card's type lists.
struct Nudge;

impl CardModule for Nudge {
    fn name(&self) -> &'static str {
        "nudge"
    }
    fn rules(&self) -> &'static [&'static str] {
        &["nudge.owner"]
    }
    fn on_change(&self, ctx: &WriteContext<'_>) -> Result<Vec<Effect>, Reject> {
        let ask = |_: &&RuleDef| Effect::AddInbox {
            kind: InboxKind::Ask,
            text: "From the plugin".into(),
        };
        Ok(ctx.rules.iter().map(ask).collect())
    }
}

#[tokio::test]
async fn a_move_adds_the_inbox_items_of_its_rules_and_of_a_plugins() {
    let s = server_with(vec![Box::new(Nudge)]).await;
    let mut flow = own("small");
    flow["transitions"][1]["rules"] = json!([
        {"rule": "add_inbox", "kind": "todo", "text": "Announce it"},
        {"rule": "nudge.owner"},
    ]);
    let mut bad = flow.clone();
    bad["transitions"][1]["rules"][0]["kind"] = json!("mail");
    let (status, err) = post(&s, DEMO, "w0", bad).await;
    let at = json!("/transitions/1/rules/0/kind");
    assert_eq!((status, &err["detail"]["path"]), (422, &at), "{err}");
    let (status, added) = post(&s, DEMO, "w1", flow).await;
    assert_eq!(status, 201, "{added}");

    let plan =
        json!({"project": "demo", "slug": "p", "title": "P", "workflows": {"default": "small"}});
    assert_eq!(post(&s, "/api/v1/plans", "w2", plan).await.0, 201);
    let card = json!({"code": "S1", "title": "S", "fields": {"type": {"name": "code"}}});
    let (status, answer) = post(&s, "/api/v1/plans/demo/p/cards", "c1", card).await;
    assert_eq!(status, 201, "{answer}");
    let done = json!({"to": "done", "ifVersion": {"workflow": 1}});
    // Sent again, the write answers from its receipt and adds nothing.
    for _ in 0..2 {
        let (status, answer) = post(&s, "/api/v1/cards/demo/S1/status", "c2", done.clone()).await;
        assert_eq!(status, 200, "{answer}");
    }
    let (_, inbox) = s.get("/api/v1/inbox", &s.owner).await;
    let items: Vec<(&Value, &Value)> = (inbox["items"].as_array().unwrap().iter())
        .filter(|i| i["card"]["ref"] == "demo/S1")
        .map(|i| (&i["kind"], &i["text"]))
        .collect();
    assert_eq!(items.len(), 2, "{inbox}");
    for item in [("todo", "Announce it"), ("ask", "From the plugin")] {
        assert!(items.contains(&(&json!(item.0), &json!(item.1))), "{inbox}");
    }
}
