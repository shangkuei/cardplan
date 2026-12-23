//! The hierarchy plugin on every route that writes a card: which parents a card may have,
//! and when a parent can go.
#![cfg(feature = "plugin-hierarchy")]

mod common;

use axum::http::StatusCode;
use cardplan_server::app::plugins;
use common::{Server, server, server_with};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU32, Ordering};

const CARDS: &str = "/api/v1/plans/demo/p1/cards";
const APPLY: &str = "/api/v1/plans/demo/p1/apply";

struct World(Server);

/// Cards `A1` (plan `p1`) and `B1` (plan `p2`) of the type `code`, which lists the plugin;
/// `op` does not.
async fn world() -> World {
    let s = server_with(plugins::enabled()).await;
    let code = json!({"schemas": ["extra"], "modules": ["hierarchy"]});
    let types = json!({"types": {"code": code, "op": {"schemas": []}}});
    let body = json!({"definition": types, "ifVersion": 1});
    let uri = "/api/v1/schemas/demo/type";
    let (status, answer) = s.put(uri, &s.owner, "types", body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    World(s)
}

type Answer = (StatusCode, Value);

fn key() -> String {
    static KEY: AtomicU32 = AtomicU32::new(0);
    format!("k{}", KEY.fetch_add(1, Ordering::Relaxed))
}

impl World {
    async fn send(&self, method: &str, uri: &str, body: Value) -> Answer {
        let owner = Some(self.0.owner.as_str());
        self.0
            .send(method, uri, owner, Some(&key()), Some(body))
            .await
    }

    async fn card(&self, code: &str) -> Value {
        let uri = format!("/api/v1/cards/demo/{code}");
        self.0.get(&uri, &self.0.owner).await.1
    }

    async fn version(&self, code: &str, group: &str) -> Value {
        let card = self.card(code).await;
        card["versions"].get(group).cloned().unwrap_or(json!(0))
    }

    /// Adds a card of `ty` under `parent`.
    async fn add_as(&self, code: &str, ty: &str, parent: Option<&str>) -> Answer {
        let mut fields = json!({"type": {"name": ty}});
        if let Some(parent) = parent {
            fields["hierarchy"] = json!({"parent": parent});
        }
        let body = json!({"code": code, "title": code, "fields": fields});
        self.send("POST", CARDS, body).await
    }

    async fn add(&self, code: &str, parent: Option<&str>) -> Answer {
        self.add_as(code, "code", parent).await
    }

    /// Sets `fields` of `code`, at the versions it has.
    async fn edit(&self, code: &str, fields: Value) -> Answer {
        let mut versions = json!({});
        for name in fields.as_object().unwrap().keys() {
            versions[name] = self.version(code, name).await;
        }
        let body = json!({"fields": fields, "ifVersion": versions});
        self.send("PATCH", &format!("/api/v1/cards/demo/{code}"), body)
            .await
    }

    async fn under(&self, code: &str, parent: Value) -> Answer {
        self.edit(code, json!({"hierarchy": {"parent": parent}}))
            .await
    }

    async fn merge(&self, code: &str, into: Value) -> Answer {
        self.edit(code, json!({"lifecycle": {"merged_into": into}}))
            .await
    }

    /// Runs the route `archive` or `unarchive` on `code`.
    async fn file(&self, code: &str, route: &str) -> Answer {
        let version = self.version(code, "lifecycle").await;
        let version = if version == 0 { json!(1) } else { version };
        let body = json!({"ifVersion": {"lifecycle": version}});
        self.send("POST", &format!("/api/v1/cards/demo/{code}/{route}"), body)
            .await
    }

    async fn status(&self, code: &str, to: &str, force: bool) -> Answer {
        let version = self.version(code, "workflow").await;
        let mut body = json!({"to": to, "note": to, "ifVersion": {"workflow": version}});
        if force {
            body["force"] = json!(true);
        }
        self.send("POST", &format!("/api/v1/cards/demo/{code}/status"), body)
            .await
    }

    /// Finishes `code`: plan `p1` ends in `merged`, `p2` in `done`.
    async fn finish(&self, code: &str) {
        let done = if code == "B1" { "done" } else { "merged" };
        sqlx::query(
            "UPDATE card SET fields = json_set(fields, '$.workflow.state', ?) WHERE code = ?",
        )
        .bind(done)
        .bind(code)
        .execute(self.0.store.pool())
        .await
        .unwrap();
        assert_eq!(self.card(code).await["fields"]["workflow"]["state"], done);
    }

    async fn apply(&self, file: &str) -> Answer {
        let owner = &self.0.owner;
        self.0.post_text(APPLY, owner, Some(&key()), file).await
    }
}

fn ok(answer: Answer) {
    assert!(answer.0.is_success(), "{}", answer.1);
}

/// Checks a refusal and returns its detail.
fn refused(answer: Answer, code: &str) -> Value {
    assert_eq!(answer.0, StatusCode::UNPROCESSABLE_ENTITY, "{}", answer.1);
    assert_eq!(answer.1["code"], code, "{}", answer.1);
    answer.1["detail"].clone()
}

#[tokio::test]
async fn a_card_has_one_parent_in_any_plan_of_the_project() {
    let w = world().await;
    ok(w.add_as("O1", "op", None).await);
    ok(w.add("N1", Some("O1")).await);
    assert_eq!(w.card("N1").await["fields"]["hierarchy"]["parent"], "O1");
    ok(w.under("N1", json!("B1")).await);
    assert_eq!(w.card("N1").await["fields"]["hierarchy"]["parent"], "B1");
    ok(w.add("N2", Some("N1")).await);
    let uri = format!("{CARDS}?f.hierarchy.parent=N1");
    let (_, found) = w.0.get(&uri, &w.0.owner).await;
    assert_eq!(found["cards"].as_array().unwrap().len(), 1, "{found}");
    assert_eq!(found["cards"][0]["code"], "N2");

    let detail = refused(w.under("N1", json!("NO")).await, "field_invalid");
    assert_eq!(detail["path"], "/fields/hierarchy/parent");
    ok(w.under("N1", Value::Null).await);
    // A type that does not list the plugin has no such field.
    let detail = refused(w.add_as("O2", "op", Some("A1")).await, "field_invalid");
    assert!(detail.to_string().contains("hierarchy"), "{detail}");
}

#[tokio::test]
async fn parents_make_no_loop() {
    let w = world().await;
    let itself = refused(w.under("A1", json!("A1")).await, "hierarchy.parent_cycle");
    assert_eq!(itself["path"], json!(["demo/A1", "demo/A1"]));
    ok(w.add("N1", Some("A1")).await);
    ok(w.add("N2", Some("N1")).await);
    let round = refused(w.under("A1", json!("N2")).await, "hierarchy.parent_cycle");
    let path = json!(["demo/A1", "demo/N2", "demo/N1", "demo/A1"]);
    assert_eq!(round["path"], path);

    // A file is checked against what it leaves: turning the chain round is no loop.
    let file = "cards:
  - {code: A1, fields: {hierarchy: {parent: N2}}}
";
    let round = refused(w.apply(file).await, "hierarchy.parent_cycle");
    assert_eq!(round["path"], path);
    let file = "cards:
  - {code: A1, fields: {hierarchy: {parent: N2}}}
  - {code: N1, fields: {hierarchy: {parent: null}}}
";
    ok(w.apply(file).await);
}

#[tokio::test]
async fn a_card_with_open_children_is_neither_archived_nor_merged() {
    let w = world().await;
    ok(w.add_as("O1", "op", None).await);
    ok(w.under("B1", json!("O1")).await);
    for code in ["N1", "N2", "N3"] {
        ok(w.add(code, Some("O1")).await);
    }
    ok(w.file("N1", "archive").await);
    ok(w.merge("N2", json!("A1")).await);
    // The done parent, whose type does not list the plugin, is refused as any other.
    w.finish("O1").await;
    let open = json!([
        {"ref": "demo/B1", "state": "todo"},
        {"ref": "demo/N3", "state": "todo"},
    ]);
    let detail = refused(w.file("O1", "archive").await, "hierarchy.children_open");
    assert_eq!(detail["cards"], open);
    let detail = refused(w.merge("O1", json!("A1")).await, "hierarchy.children_open");
    assert_eq!(detail["cards"], open);
    let merge = "cards:\n  - {code: O1, fields: {lifecycle: {merged_into: A1}}}\n";
    let detail = refused(w.apply(merge).await, "hierarchy.children_open");
    assert_eq!(detail["cards"], open);

    // The owner's force, which takes an active card into another, does not skip it.
    ok(w.add("N5", None).await);
    ok(w.add("N6", Some("N5")).await);
    ok(w.status("N5", "doing", false).await);
    let version = w.version("N5", "lifecycle").await;
    let forced = json!({"fields": {"lifecycle": {"merged_into": "A1"}},
        "ifVersion": {"lifecycle": version}, "force": true});
    let answer = w.send("PATCH", "/api/v1/cards/demo/N5", forced).await;
    refused(answer, "hierarchy.children_open");
    // A write that changes the type as well as merging is no way round.
    let both = json!({"type": {"name": "code"}, "lifecycle": {"merged_into": "A1"}});
    ok(w.add_as("O2", "op", None).await);
    ok(w.add("N4", Some("O2")).await);
    let detail = refused(w.edit("O2", both).await, "hierarchy.children_open");
    assert_eq!(detail["cards"][0]["ref"], "demo/N4");

    w.finish("B1").await;
    w.finish("N3").await;
    ok(w.file("O1", "archive").await);
}

#[tokio::test]
async fn a_file_may_merge_a_parent_with_its_children() {
    let w = world().await;
    ok(w.add("N1", None).await);
    ok(w.add("N2", Some("N1")).await);
    let file = "cards:
  - {code: N1, fields: {lifecycle: {merged_into: A1}}}
  - {code: N2, fields: {lifecycle: {merged_into: A1}}}
";
    ok(w.apply(file).await);
    // And give a merged parent's child another one.
    ok(w.add("N3", None).await);
    ok(w.add("N4", Some("N3")).await);
    let file = "cards:
  - {code: N3, fields: {lifecycle: {merged_into: A1}}}
  - {code: N4, fields: {hierarchy: {parent: A1}}}
";
    ok(w.apply(file).await);
}

#[tokio::test]
async fn a_file_does_not_create_a_merged_card_with_a_child() {
    let w = world().await;
    // The cards are checked in the order of their codes.
    for (parent, child, code, named) in [
        ("N1", "N2", "hierarchy.children_open", "demo/N2"),
        ("N4", "N3", "hierarchy.parent_closed", "demo/N4"),
    ] {
        let file = format!(
            "cards:
  - {{code: {parent}, title: P, fields: {{type: {{name: code}}, lifecycle: {{merged_into: A1}}}}}}
  - {{code: {child}, title: C, fields: {{type: {{name: code}}, hierarchy: {{parent: {parent}}}}}}}
"
        );
        let detail = refused(w.apply(&file).await, code);
        assert_eq!(detail["cards"][0]["ref"], named, "{detail}");
    }
}

#[tokio::test]
async fn an_archived_or_merged_card_takes_no_child() {
    let w = world().await;
    ok(w.add("N1", None).await);
    ok(w.add("N2", None).await);
    ok(w.file("N1", "archive").await);
    ok(w.merge("N2", json!("A1")).await);
    for gone in ["N1", "N2"] {
        let named = json!([{"ref": format!("demo/{gone}"), "state": "todo"}]);
        for answer in [
            w.add("N3", Some(gone)).await,
            w.under("B1", json!(gone)).await,
        ] {
            let detail = refused(answer, "hierarchy.parent_closed");
            assert_eq!(detail["cards"], named);
        }
    }
}

#[tokio::test]
async fn a_child_does_not_open_again_under_a_closed_parent() {
    let w = world().await;
    for code in ["P1", "N1", "N2", "N3"] {
        ok(w.add(code, None).await);
    }
    for code in ["N1", "N2", "N3"] {
        ok(w.under(code, json!("P1")).await);
    }
    w.finish("N1").await;
    ok(w.file("N2", "archive").await);
    ok(w.merge("N3", json!("A1")).await);
    ok(w.file("P1", "archive").await);

    let closed = "hierarchy.parent_closed";
    refused(w.status("N1", "doing", true).await, closed);
    refused(w.file("N2", "unarchive").await, closed);
    refused(w.merge("N3", Value::Null).await, closed);
    // Any other write of a child goes through, and so does letting go of the parent.
    ok(w.edit("N1", json!({"plan": {"order": 4}})).await);
    let both = json!({"hierarchy": {"parent": null}, "lifecycle": {"merged_into": null}});
    ok(w.edit("N3", both).await);

    ok(w.file("P1", "unarchive").await);
    ok(w.file("N2", "unarchive").await);
    ok(w.status("N1", "doing", true).await);
}

#[tokio::test]
async fn prime_offers_no_way_back_from_done_under_a_closed_parent() {
    let w = world().await;
    let state = |key: &str, class: &str| json!({"key": key, "label": key, "class": class});
    let flow = json!({
        "name": "again", "initial": "todo",
        "states": [state("todo", "open"), state("done", "done"), state("shipped", "done")],
        "transitions": [{"from": "todo", "to": "done"}, {"from": "done", "to": "todo"},
                        {"from": "done", "to": "shipped"}],
    });
    ok(w.send("POST", "/api/v1/workflows/demo", flow).await);
    let plan =
        json!({"project": "demo", "slug": "r", "title": "R", "workflows": {"default": "again"}});
    ok(w.send("POST", "/api/v1/plans", plan).await);
    ok(w.add("P1", None).await);
    let fields = json!({"type": {"name": "code"}, "hierarchy": {"parent": "P1"}});
    let card = json!({"code": "R1", "title": "R1", "fields": fields});
    ok(w.send("POST", "/api/v1/plans/demo/r/cards", card).await);
    ok(w.status("R1", "done", true).await);

    let next = async || {
        let uri = "/api/v1/cards/demo/R1/prime";
        w.0.get(uri, &w.0.owner).await.1["allowed_next"].clone()
    };
    assert_eq!(next().await, json!(["todo", "shipped"]));
    ok(w.file("P1", "archive").await);
    assert_eq!(next().await, json!(["shipped"]));
    refused(
        w.status("R1", "todo", false).await,
        "hierarchy.parent_closed",
    );
    ok(w.file("P1", "unarchive").await);
    assert_eq!(next().await, json!(["todo", "shipped"]));
    ok(w.merge("P1", json!("A1")).await);
    assert_eq!(next().await, json!(["shipped"]));
    ok(w.status("R1", "shipped", false).await);
}

#[tokio::test]
async fn a_parent_is_no_dependency() {
    let w = world().await;
    ok(w.add("N1", Some("A1")).await);
    let (_, plan) = w.0.get("/api/v1/plans/demo/p1", &w.0.owner).await;
    assert_eq!(plan["stats"]["ready"], 2, "{plan}");
    ok(w.status("N1", "doing", false).await);
}

#[tokio::test]
async fn a_project_that_does_not_use_the_plugin_is_as_without_it() {
    let writes = async |s: Server| {
        let w = World(s);
        let mut out = vec![
            w.add("N1", None).await,
            w.merge("N1", json!("A1")).await,
            w.merge("N1", Value::Null).await,
            w.file("N1", "archive").await,
            w.file("N1", "unarchive").await,
            w.status("A1", "doing", false).await,
        ];
        for code in ["A1", "N1"] {
            out.push((StatusCode::OK, w.card(code).await));
        }
        // What differs from run to run: the times and the claim id.
        for (_, answer) in &mut out {
            answer.as_object_mut().unwrap().remove("claimId");
            for at in ["/fields/audit", "/fields/workflow/claimed_at"] {
                answer.pointer_mut(at).map(Value::take);
            }
            for event in answer["events"].as_array_mut().into_iter().flatten() {
                event["created_at"] = Value::Null;
            }
        }
        out
    };
    let with = writes(server_with(plugins::enabled()).await).await;
    assert_eq!(with, writes(server().await).await);
    assert!(with.iter().all(|(s, ..)| s.is_success()), "{with:?}");
}
