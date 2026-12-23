//! A plugin field that holds another card: a code for clients, an id in the store, and
//! the cards a plugin's checks follow it to, on every route.

mod common;

use axum::http::StatusCode;
use cardplan_core::module::{
    CardModule, ModuleField, ModuleSchema, ModuleType, Operation, ReadSpec, RefCard, Reject,
    WriteContext,
};
use common::{SESSION, Server, server_with};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

static TREE: ModuleSchema = ModuleSchema {
    name: "tree",
    versioned: true,
    fields: &[ModuleField {
        name: "up",
        ty: ModuleType::CardRef,
        nullable: true,
        server_managed: false,
        max_length: None,
    }],
};

/// What a check saw: the operation, the cards above the written one, and the cards that
/// name it, each as its id, state class and marks.
type Seen = (Operation, Vec<String>, Vec<String>);

/// A plugin whose `up` names another card. It notes what every check sees and refuses a
/// loop.
struct Tree(Arc<Mutex<Vec<Seen>>>);

impl CardModule for Tree {
    fn name(&self) -> &'static str {
        "tree"
    }
    fn schema(&self) -> Option<&ModuleSchema> {
        Some(&TREE)
    }
    fn every_type(&self) -> bool {
        true
    }
    fn index_paths(&self) -> &'static [&'static str] {
        &["tree.up"]
    }
    fn reads(&self, _op: Operation) -> Vec<ReadSpec> {
        vec![
            ReadSpec::AncestorsByPath { path: "tree.up" },
            ReadSpec::ReferrersByPath { path: "tree.up" },
        ]
    }
    fn check(&self, ctx: &WriteContext<'_>) -> Result<(), Reject> {
        let show = |cards: &[RefCard]| {
            let one = |c: &RefCard| {
                let class = c.class.map_or("unknown", |c| c.as_str());
                let mut text = format!("{} {class}", c.id);
                for (on, mark) in [(c.archived, " archived"), (c.merged, " merged")] {
                    text.push_str(if on { mark } else { "" });
                }
                text
            };
            cards.iter().map(one).collect()
        };
        let above = ctx.refs.ancestors("tree.up").unwrap();
        let below = ctx.refs.referrers("tree.up").unwrap();
        let seen = (ctx.op, show(&above.cards), show(&below.cards));
        self.0.lock().unwrap().push(seen);
        match above.cycle(ctx.card.id) {
            Some(path) => Err(Reject::new("tree", "tree.loop").with_path(path)),
            None => Ok(()),
        }
    }
}

struct World {
    s: Server,
    seen: Arc<Mutex<Vec<Seen>>>,
}

const CARDS: &str = "/api/v1/plans/demo/p1/cards";
const APPLY: &str = "/api/v1/plans/demo/p1/apply";

/// Cards 1 (`A1`, plan `p1`) and 2 (`B1`, plan `p2`), whose type lists the plugin.
async fn world() -> World {
    let seen = Arc::new(Mutex::new(vec![]));
    world_of(Box::new(Tree(seen.clone())), seen).await
}

async fn world_of(plugin: Box<dyn CardModule>, seen: Arc<Mutex<Vec<Seen>>>) -> World {
    let s = server_with(vec![plugin]).await;
    let types = json!({"types": {
        "code": {"schemas": ["extra"], "modules": ["tree"]}, "op": {"schemas": []}}});
    let body = json!({"definition": types, "ifVersion": 1});
    let uri = "/api/v1/schemas/demo/type";
    let (status, answer) = s.put(uri, &s.owner, "types", body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    World { s, seen }
}

impl World {
    async fn send(&self, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
        static KEY: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let key = KEY.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let key = format!("k{key}");
        let owner = Some(self.s.owner.as_str());
        self.s
            .send(method, uri, owner, Some(&key), Some(body))
            .await
    }

    async fn ok(&self, method: &str, uri: &str, body: Value) {
        let (status, answer) = self.send(method, uri, body).await;
        assert!(status.is_success(), "{method} {uri}: {answer}");
    }

    async fn add(&self, code: &str, up: Value) -> (StatusCode, Value) {
        let fields = json!({"type": {"name": "code"}, "tree": {"up": up}});
        let body = json!({"code": code, "title": code, "fields": fields});
        self.send("POST", CARDS, body).await
    }

    /// Sets `fields` of `code`, at the versions it has.
    async fn edit(&self, code: &str, fields: Value) -> (StatusCode, Value) {
        let uri = format!("/api/v1/cards/demo/{code}");
        let (_, card) = self.s.get(&uri, &self.s.owner).await;
        let mut versions = json!({});
        for name in fields.as_object().unwrap().keys() {
            versions[name] = card["versions"].get(name).cloned().unwrap_or(json!(0));
        }
        let body = json!({"fields": fields, "ifVersion": versions});
        self.send("PATCH", &uri, body).await
    }

    async fn up(&self, code: &str, up: Value) -> (StatusCode, Value) {
        self.edit(code, json!({"tree": {"up": up}})).await
    }

    async fn apply(&self, file: &str) -> (StatusCode, Value) {
        let owner = &self.s.owner;
        let key = format!("a{}", self.seen.lock().unwrap().len());
        self.s.post_text(APPLY, owner, Some(&key), file).await
    }

    async fn shown(&self, code: &str, token: &str) -> Value {
        let uri = format!("/api/v1/cards/demo/{code}");
        let (_, card) = self.s.get(&uri, token).await;
        card["fields"]["tree"].clone()
    }

    fn last(&self) -> Seen {
        self.seen.lock().unwrap().last().unwrap().clone()
    }
}

fn seen(op: Operation, above: &[&str], below: &[&str]) -> Seen {
    let own = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect();
    (op, own(above), own(below))
}

fn refused(answer: &(StatusCode, Value), code: &str) {
    assert_eq!(answer.0, StatusCode::UNPROCESSABLE_ENTITY, "{}", answer.1);
    assert_eq!(answer.1["code"], code, "{}", answer.1);
}

#[tokio::test]
async fn a_reference_is_a_code_for_clients_and_an_id_in_the_store() {
    let w = world().await;
    let (status, answer) = w.add("N1", json!("A1")).await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    let index = w.s.index(3).await;
    assert_eq!(index, [("tree.up".to_owned(), "1".to_owned())]);
    assert_eq!(w.shown("N1", &w.s.owner).await, json!({"up": "A1"}));

    // An edit names a card of another plan; the event holds ids, as for links.
    let (status, answer) = w.up("N1", json!("B1")).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(w.shown("N1", &w.s.owner).await, json!({"up": "B1"}));
    let payloads = w.s.payloads().await;
    assert_eq!(
        payloads.last().unwrap()["changes"],
        json!([{"path": "tree.up", "from": 1, "to": 2}])
    );
    // A session of plan `p1` sees that it is there, not which card it is.
    let hidden = json!({"up": {"hidden": true}});
    assert_eq!(w.shown("N1", SESSION).await, hidden);

    let list = |filter: &str, token: &str| {
        let (uri, token) = (format!("{CARDS}?{filter}"), token.to_owned());
        let s = &w.s;
        async move { s.get(&uri, &token).await.1 }
    };
    let owner = w.s.owner.as_str();
    let found = list("f.tree.up=B1", owner).await;
    assert_eq!(found["cards"][0]["code"], "N1", "{found}");
    assert_eq!(found["cards"][0]["fields"]["tree"], json!({"up": "B1"}));
    for (filter, token) in [
        ("f.tree.up=A1", owner),
        ("f.tree.up=NO", owner),
        ("f.tree.up=2", owner),
        ("f.tree.up=B1", SESSION),
    ] {
        assert_eq!(list(filter, token).await, json!({"cards": []}), "{filter}");
    }
    let (_, prime) = w.s.get("/api/v1/cards/demo/N1/prime", owner).await;
    assert_eq!(prime["card"]["fields"]["tree"]["up"], "B1", "{prime}");

    let (status, answer) = w.up("N1", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(w.s.index(3).await, []);
}

#[tokio::test]
async fn a_reference_names_a_card_of_the_project() {
    let w = world().await;
    let at = "/fields/tree/up";
    for bad in [json!("NO"), json!(2), json!("2"), json!(["B1"])] {
        for answer in [
            w.add("N1", bad.clone()).await,
            w.up("A1", bad.clone()).await,
        ] {
            refused(&answer, "field_invalid");
            assert_eq!(answer.1["detail"]["path"], at, "{bad}: {}", answer.1);
        }
        let answer = w
            .apply(&format!(
                "cards:\n  - {{code: A1, fields: {{tree: {{up: {bad}}}}}}}\n"
            ))
            .await;
        refused(&answer, "field_invalid");
        let path = format!("/cards/0{at}");
        assert_eq!(answer.1["detail"]["path"], path, "{bad}: {}", answer.1);
    }
}

#[tokio::test]
async fn an_edit_sees_the_cards_above_it_and_names_a_loop() {
    let w = world().await;
    w.add("N1", json!("B1")).await;
    assert_eq!(w.last(), seen(Operation::Create, &["2 open"], &[]));
    w.up("A1", json!("N1")).await;
    let above = ["3 open", "2 open"];
    assert_eq!(w.last(), seen(Operation::Content, &above, &[]));
    // An edit that leaves the field alone, a link write and a status write see them too.
    w.edit("A1", json!({"plan": {"order": 2}})).await;
    assert_eq!(w.last(), seen(Operation::Content, &above, &[]));
    let link = json!({"to": "B1", "kind": "start", "ifVersion": {"links": 1}});
    w.ok("POST", "/api/v1/cards/demo/A1/links", link).await;
    assert_eq!(w.last(), seen(Operation::Content, &above, &[]));
    let note = json!({"note": "n", "ifVersion": {"workflow": 1}});
    w.ok("POST", "/api/v1/cards/demo/A1/status", note).await;
    assert_eq!(w.last(), seen(Operation::Status, &above, &[]));

    let answer = w.up("B1", json!("A1")).await;
    refused(&answer, "tree.loop");
    let round = json!(["demo/B1", "demo/A1", "demo/N1", "demo/B1"]);
    assert_eq!(answer.1["detail"]["path"], round);
    // The way up ends at the written card, not at what it named before.
    w.add("Z1", Value::Null).await;
    w.up("B1", json!("Z1")).await;
    refused(&w.up("B1", json!("A1")).await, "tree.loop");
    let above = ["1 open", "3 open", "2 open"];
    assert_eq!(w.last(), seen(Operation::Content, &above, &["3 open"]));
    w.up("B1", Value::Null).await;
    let answer = w.up("B1", json!("B1")).await;
    refused(&answer, "tree.loop");
    assert_eq!(answer.1["detail"]["path"], json!(["demo/B1", "demo/B1"]));
    assert_eq!(w.shown("B1", &w.s.owner).await, Value::Null);
}

#[tokio::test]
async fn archiving_and_merging_see_the_visible_cards_that_name_the_card() {
    let w = world().await;
    for code in ["N1", "N2", "N3"] {
        w.add(code, json!("A1")).await;
    }
    w.up("B1", json!("A1")).await;
    // Neither an archived nor a merged card is visible; one that is done is.
    let body = json!({"ifVersion": {"lifecycle": 1}});
    w.ok("POST", "/api/v1/cards/demo/N1/archive", body.clone())
        .await;
    let (status, answer) = w
        .edit("N2", json!({"lifecycle": {"merged_into": "N3"}}))
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    sqlx::query(
        "UPDATE card SET fields = json_set(fields, '$.workflow.state', 'merged') WHERE id = 5",
    )
    .execute(w.s.store.pool())
    .await
    .unwrap();
    w.ok("POST", "/api/v1/cards/demo/A1/archive", body).await;
    let below = ["2 open", "5 done"];
    assert_eq!(w.last(), seen(Operation::Archive, &[], &below));

    // The cards below see the mark, whatever the write.
    let body = json!({"ifVersion": {"lifecycle": 2}});
    w.ok("POST", "/api/v1/cards/demo/N1/unarchive", body.clone())
        .await;
    let above = ["1 open archived"];
    assert_eq!(w.last(), seen(Operation::Unarchive, &above, &[]));
    w.ok("POST", "/api/v1/cards/demo/A1/unarchive", body).await;
    let (status, answer) = w
        .edit("A1", json!({"lifecycle": {"merged_into": "N1"}}))
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let below = ["2 open", "3 open", "5 done"];
    assert_eq!(w.last(), seen(Operation::Merge, &[], &below));
    w.edit("B1", json!({"plan": {"order": 1}})).await;
    assert_eq!(w.last(), seen(Operation::Content, &["1 open merged"], &[]));
    w.edit("A1", json!({"lifecycle": {"merged_into": null}}))
        .await;
    let below = ["2 open", "3 open", "5 done"];
    assert_eq!(w.last(), seen(Operation::Unmerge, &[], &below));
}

#[tokio::test]
async fn a_plan_file_is_checked_against_the_state_it_leaves() {
    let w = world().await;
    let card = |code: &str, up: &str| {
        format!(
            "  - {{code: {code}, title: {code}, fields: {{type: {{name: code}}, tree: {{up: {up}}}}}}}\n"
        )
    };
    // N2 comes after the card that names it, and A1 is not in the file.
    let file = format!("cards:\n{}{}", card("N1", "N2"), card("N2", "A1"));
    let (status, answer) = w.apply(&file).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let owner = w.s.owner.clone();
    assert_eq!(w.shown("N1", &owner).await, json!({"up": "N2"}));
    let checks = w.seen.lock().unwrap().clone();
    assert_eq!(
        checks[checks.len() - 2..],
        [
            seen(Operation::Create, &["4 open", "1 open"], &[]),
            seen(Operation::Create, &["1 open"], &["3 open"]),
        ]
    );

    // Turning a chain round makes no loop, though half of it would.
    let file = format!("cards:\n{}{}", card("N1", "A1"), card("N2", "N1"));
    let (status, answer) = w.apply(&file).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let file = format!("cards:\n{}", card("A1", "N2"));
    let answer = w.apply(&file.replace("title: A1, ", "")).await;
    refused(&answer, "tree.loop");
    let round = json!(["demo/A1", "demo/N2", "demo/N1", "demo/A1"]);
    assert_eq!(answer.1["detail"]["path"], round);
    assert_eq!(answer.1["detail"]["card"], "A1");

    // A card the same file merges no longer counts below the one it names.
    let add = card("N3", "N2");
    let (status, answer) = w.apply(&format!("cards:\n{add}")).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let file = "cards:
  - {code: N2, fields: {plan: {order: 3}}}
  - {code: N3, fields: {lifecycle: {merged_into: A1}}}
";
    let (status, answer) = w.apply(file).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let checks = w.seen.lock().unwrap().clone();
    let above = ["3 open", "1 open"];
    assert_eq!(
        checks[checks.len() - 2],
        seen(Operation::Content, &above, &[])
    );

    // An export holds the codes, and applies again with no change.
    let uri = "/api/v1/plans/demo/p1/export";
    let (_, _, bytes) = w.s.get_raw(uri, &owner).await;
    let file = String::from_utf8(bytes).unwrap();
    assert!(file.contains("up: N1"), "{file}");
    let (status, answer) = w.apply(&file).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["changes"]["cards"]["changed"], json!([]), "{answer}");
}

#[tokio::test]
async fn a_card_whose_type_does_not_list_the_plugin_names_no_card() {
    let w = world().await;
    w.add("N1", json!("A1")).await;
    // Data left behind by a type change outside the API, as the index sees it.
    for sql in [
        "UPDATE card SET fields = json_set(fields, '$.type.name', 'op') WHERE id = 3",
        "DELETE FROM card_index WHERE card_id = 3",
    ] {
        sqlx::query(sql).execute(w.s.store.pool()).await.unwrap();
    }
    let alone = seen(Operation::Content, &[], &[]);
    for code in ["A1", "N1"] {
        let (status, answer) = w.edit(code, json!({"plan": {"order": 5}})).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(w.last(), alone, "{code}");
        let file = format!("cards:\n  - {{code: {code}, fields: {{plan: {{order: 6}}}}}}\n");
        let (status, answer) = w.apply(&file).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(w.last(), alone, "{code}");
    }
    // A type that lists it brings the reference back, and the check sees it first.
    let (status, answer) = w.edit("N1", json!({"type": {"name": "code"}})).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(w.last(), seen(Operation::ChangeType, &["1 open"], &[]));
    let index = w.s.index(3).await;
    assert!(index.contains(&("tree.up".to_owned(), "1".to_owned())));
}

#[tokio::test]
async fn a_loop_already_stored_ends_the_way_up() {
    let w = world().await;
    w.add("N1", json!("B1")).await;
    // B1 names N1 back, as no write lets it.
    for sql in [
        r#"UPDATE card SET fields = json_set(fields, '$.tree', json('{"_v": 1, "up": 3}')) WHERE id = 2"#,
        "INSERT INTO card_index (card_id, path, value) VALUES (2, 'tree.up', '3')",
    ] {
        sqlx::query(sql).execute(w.s.store.pool()).await.unwrap();
    }
    let above = ["3 open", "2 open"];
    let (status, answer) = w.up("A1", json!("N1")).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(w.last(), seen(Operation::Content, &above, &[]));
    let file = "cards:\n  - {code: A1, fields: {plan: {order: 6}}}\n";
    let (status, answer) = w.apply(file).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(w.last(), seen(Operation::Content, &above, &[]));
}

#[tokio::test]
async fn a_card_above_or_below_with_bad_data_does_not_stop_a_write() {
    let w = world().await;
    w.add("N1", json!("B1")).await;
    w.up("A1", json!("N1")).await;
    w.add("N2", json!("A1")).await;
    // The plan of B1, two cards up, has type settings that do not parse; the states of B1
    // and of N2, below, are not in their workflows.
    for sql in [
        "UPDATE card SET fields = json_set(fields, '$.workflow.state', 'gone') WHERE id IN (2, 4)",
        "INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at)
           VALUES (1, 2, 'type', '{\"types\": 5}', 1, 't')",
    ] {
        sqlx::query(sql).execute(w.s.store.pool()).await.unwrap();
    }
    let (above, below) = (["3 open", "2 unknown"], ["4 unknown"]);
    let (status, answer) = w.edit("A1", json!({"plan": {"order": 5}})).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(w.last(), seen(Operation::Content, &above, &below));
    let note = json!({"note": "n", "ifVersion": {"workflow": 1}});
    w.ok("POST", "/api/v1/cards/demo/A1/status", note).await;
    assert_eq!(w.last(), seen(Operation::Status, &above, &below));
    let file = "cards:\n  - {code: A1, fields: {plan: {order: 6}}}\n";
    let (status, answer) = w.apply(file).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(w.last(), seen(Operation::Content, &above, &below));

    // B1 keeps its place in the project's references, so a file cannot close a loop with
    // it that an edit would refuse.
    for sql in [
        r#"UPDATE card SET fields = json_set(fields, '$.tree', json('{"_v": 1, "up": 1}')) WHERE id = 2"#,
        "INSERT INTO card_index (card_id, path, value) VALUES (2, 'tree.up', '1')",
    ] {
        sqlx::query(sql).execute(w.s.store.pool()).await.unwrap();
    }
    let round = json!(["demo/A1", "demo/N1", "demo/B1", "demo/A1"]);
    let note = json!({"note": "m", "ifVersion": {"workflow": 2}});
    let status = w.send("POST", "/api/v1/cards/demo/A1/status", note).await;
    let file = file.replace('6', "7");
    for answer in [status, w.apply(&file).await] {
        refused(&answer, "tree.loop");
        assert_eq!(answer.1["detail"]["path"], round, "{}", answer.1);
    }
    // A session of plan `p1` is not told which card of `p2` is on the way.
    let doing = json!({"to": "doing", "ifVersion": {"workflow": 2}});
    let uri = "/api/v1/cards/demo/A1/status";
    let answer =
        w.s.send("POST", uri, Some(SESSION), Some("s1"), Some(doing));
    let answer = answer.await;
    refused(&answer, "tree.loop");
    let round = json!(["demo/A1", "demo/N1", {"hidden": true}, "demo/A1"]);
    assert_eq!(answer.1["detail"]["path"], round, "{}", answer.1);
}

#[tokio::test]
async fn a_card_above_or_below_has_the_class_its_types_workflow_gives() {
    let w = world().await;
    // Only `code` cards end in `done`; the rest of the plan ends in `merged`.
    sqlx::query(
        "INSERT INTO plan_workflow (plan_id, type, workflow_id)
         SELECT p.id, 'code', w.id FROM plan p, workflow w
          WHERE p.slug = 'p1' AND w.name = 'deferrable'",
    )
    .execute(w.s.store.pool())
    .await
    .unwrap();
    for (code, up) in [("N1", "A1"), ("N2", "N1")] {
        let (status, answer) = w.add(code, json!(up)).await;
        assert_eq!(status, StatusCode::CREATED, "{answer}");
    }
    sqlx::query(
        "UPDATE card SET fields = json_set(fields, '$.workflow.state', 'done') WHERE id = 3",
    )
    .execute(w.s.store.pool())
    .await
    .unwrap();
    let order = json!({"plan": {"order": 1}});
    for (code, above, below) in [
        ("A1", vec![], vec!["3 done"]),
        ("N2", vec!["3 done", "1 open"], vec![]),
    ] {
        let (status, answer) = w.edit(code, order.clone()).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(w.last(), seen(Operation::Content, &above, &below));
        let file = format!("cards:\n  - {{code: {code}, fields: {{plan: {{order: 2}}}}}}\n");
        let (status, answer) = w.apply(&file).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(w.last(), seen(Operation::Content, &above, &below));
    }
}

#[tokio::test]
async fn a_card_that_names_itself_is_not_below_itself_on_any_route() {
    let w = world().await;
    refused(&w.up("A1", json!("A1")).await, "tree.loop");
    assert_eq!(w.last(), seen(Operation::Content, &["1 open"], &[]));
    let file = "cards:\n  - {code: A1, fields: {tree: {up: A1}}}\n";
    refused(&w.apply(file).await, "tree.loop");
    assert_eq!(w.last(), seen(Operation::Content, &["1 open"], &[]));

    // One stored before the plugin refused it: the write that clears it sees no card below.
    sqlx::raw_sql(
        "UPDATE card SET fields = json_set(fields, '$.tree', json('{\"_v\":1,\"up\":1}')) WHERE id = 1;
         INSERT INTO card_index (card_id, path, value) VALUES (1, 'tree.up', '1')",
    )
    .execute(w.s.store.pool())
    .await
    .unwrap();
    let (status, answer) = w.up("A1", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(w.last(), seen(Operation::Content, &[], &[]));
}

#[tokio::test]
async fn an_export_with_a_reference_to_no_card_applies_with_no_change() {
    let w = world().await;
    sqlx::query(
        "UPDATE card SET fields = json_set(fields, '$.tree', json('{\"_v\":1,\"up\":99}')) WHERE id = 1",
    )
    .execute(w.s.store.pool())
    .await
    .unwrap();
    let uri = "/api/v1/plans/demo/p1/export";
    let (_, _, bytes) = w.s.get_raw(uri, &w.s.owner).await;
    let file = String::from_utf8(bytes).unwrap();
    assert!(file.contains("up: null"), "{file}");
    let (status, answer) = w.apply(&file).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["changes"]["cards"]["changed"], json!([]), "{answer}");
}

/// A plugin that refuses a card two levels down, naming the way up from the card itself.
struct Flat;

impl CardModule for Flat {
    fn name(&self) -> &'static str {
        "tree"
    }
    fn schema(&self) -> Option<&ModuleSchema> {
        Some(&TREE)
    }
    fn index_paths(&self) -> &'static [&'static str] {
        &["tree.up"]
    }
    fn reads(&self, _op: Operation) -> Vec<ReadSpec> {
        vec![ReadSpec::AncestorsByPath { path: "tree.up" }]
    }
    fn check(&self, ctx: &WriteContext<'_>) -> Result<(), Reject> {
        let above = &ctx.refs.ancestors("tree.up").unwrap().cards;
        if above.len() < 2 {
            return Ok(());
        }
        let ids = std::iter::once(ctx.card.id).chain(above.iter().map(|c| c.id));
        Err(Reject::new("tree", "tree.deep").with_path(ids.collect()))
    }
}

#[tokio::test]
async fn a_refusal_can_name_the_card_being_created() {
    let w = world_of(Box::new(Flat), Arc::default()).await;
    let (status, answer) = w.add("N1", json!("A1")).await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    let answer = w.add("N2", json!("N1")).await;
    refused(&answer, "tree.deep");
    let path = json!(["demo/N2", "demo/N1", "demo/A1"]);
    assert_eq!(answer.1["detail"]["path"], path);
}
