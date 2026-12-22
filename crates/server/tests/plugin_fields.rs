//! A type that lists a plugin, and writing the plugin's fields on every route.

mod common;

use axum::http::StatusCode;
use cardplan_core::module::{
    CardModule, Effect, ModuleField, ModuleSchema, ModuleType, Operation, ReadView, Reject,
    WriteContext,
};
use cardplan_core::schema::{FieldType, ScalarType};
use common::{Server, server_with};
use serde_json::{Value, json};

const fn field(name: &'static str, nullable: bool) -> ModuleField {
    ModuleField {
        name,
        ty: ModuleType::Plain(FieldType::Scalar(ScalarType::String)),
        nullable,
        server_managed: false,
        max_length: None,
    }
}

static SPRINT: ModuleSchema = ModuleSchema {
    name: "sprint",
    versioned: true,
    fields: &[
        field("key", false),
        field("goal", true),
        ModuleField {
            ty: ModuleType::Plain(FieldType::Scalar(ScalarType::Integer)),
            ..field("size", true)
        },
        ModuleField {
            ty: ModuleType::Plain(FieldType::Array(ScalarType::String)),
            ..field("tags", true)
        },
        ModuleField {
            server_managed: true,
            ..field("moved", true)
        },
    ],
};

struct Sprint;

impl CardModule for Sprint {
    fn name(&self) -> &'static str {
        "sprint"
    }
    fn schema(&self) -> Option<&ModuleSchema> {
        Some(&SPRINT)
    }
    fn index_paths(&self) -> &'static [&'static str] {
        &["sprint.key", "sprint.size", "sprint.tags"]
    }
    fn decorate(&self, view: &ReadView<'_>) -> Option<Value> {
        Some(json!(view.card.live("sprint").is_some()))
    }
    /// A status write stamps a card that has a sprint.
    fn on_change(&self, ctx: &WriteContext<'_>) -> Result<Vec<Effect>, Reject> {
        let stamps = ctx.op == Operation::Status && ctx.card.live("sprint").is_some();
        let stamp = Effect::SetOwnFields(json!({"moved": ctx.new.state}));
        Ok(if stamps { vec![stamp] } else { vec![] })
    }
}

/// A plugin that shows something on every card.
struct Shows;

impl CardModule for Shows {
    fn name(&self) -> &'static str {
        "shows"
    }
    fn every_type(&self) -> bool {
        true
    }
    fn decorate(&self, _view: &ReadView<'_>) -> Option<Value> {
        Some(json!("all"))
    }
}

/// A plugin that stamps its own group on every write.
struct Stamps;

static STAMPS: ModuleSchema = ModuleSchema {
    name: "stamps",
    versioned: true,
    fields: &[
        field("key", true),
        ModuleField {
            server_managed: true,
            ..field("by", true)
        },
    ],
};

impl CardModule for Stamps {
    fn name(&self) -> &'static str {
        "stamps"
    }
    fn schema(&self) -> Option<&ModuleSchema> {
        Some(&STAMPS)
    }
    fn on_change(&self, ctx: &WriteContext<'_>) -> Result<Vec<Effect>, Reject> {
        let by = json!({"by": ctx.writer.write_id});
        Ok(vec![Effect::SetOwnFields(by)])
    }
}

const TYPES: &str = "/api/v1/schemas/demo/type";
const CARD: &str = "/api/v1/cards/demo/A1";

fn types(code: Value) -> Value {
    json!({"types": {"code": code, "op": {"schemas": []}}})
}

/// The server with the plugin, and `code` listing it.
async fn planned() -> Server {
    with_plugins(vec![Box::new(Sprint)]).await
}

/// The server with `plugins`, and `code` listing `sprint`.
async fn with_plugins(plugins: Vec<Box<dyn CardModule>>) -> Server {
    let s = server_with(plugins).await;
    let listed = types(json!({"schemas": ["extra"], "modules": ["sprint"]}));
    let body = json!({"definition": listed, "ifVersion": 1});
    let (status, answer) = s.put(TYPES, &s.owner, "t0", body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    s
}

async fn patch(s: &Server, key: &str, body: Value) -> (StatusCode, Value) {
    s.send("PATCH", CARD, Some(&s.owner), Some(key), Some(body))
        .await
}

async fn sprint_of(s: &Server, code: &str) -> Value {
    let uri = format!("/api/v1/cards/demo/{code}");
    let (_, card) = s.get(&uri, &s.owner).await;
    json!([card["fields"]["sprint"], card["versions"]["sprint"]])
}

#[tokio::test]
async fn type_settings_list_registered_plugins() {
    let s = planned().await;
    let (_, list) = s.get("/api/v1/schemas/demo", &s.owner).await;
    let settings = list["schemas"].as_array().unwrap();
    let shown = settings.iter().find(|x| x["kind"] == "config").unwrap();
    let code = &shown["definition"]["types"]["code"];
    assert_eq!(code["modules"], json!(["sprint"]), "{list}");

    for (i, (code, path, reason, detail)) in [
        (
            json!({"schemas": ["extra"], "modules": ["sprint", "cycle"]}),
            "/types/code/modules/1",
            "unknown_module",
            "cycle",
        ),
        (
            json!({"schemas": ["extra"]}),
            "/types/code/modules",
            "module_removed",
            "sprint",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let body = json!({"definition": types(code), "ifVersion": 2});
        let (status, err) = s.put(TYPES, &s.owner, &format!("t{}", i + 1), body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
        assert_eq!(err["code"], "schema_incompatible", "{err}");
        assert_eq!(
            err["detail"]["issues"],
            json!([{"path": path, "reason": reason, "detail": detail}])
        );
    }

    // A plan's own types list plugins too.
    let body = json!({"definition": {"types": {"loose": {"modules": ["sprint"]}}}, "ifVersion": 0});
    let uri = "/api/v1/schemas/demo/plans/p1/type";
    let (status, answer) = s.put(uri, &s.owner, "p1", body).await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
}

#[tokio::test]
async fn a_create_and_an_edit_write_the_plugins_fields() {
    let s = planned().await;
    let body = json!({"code": "N1", "title": "New", "fields": {
        "type": {"name": "code"}, "sprint": {"key": "s1", "goal": "ship"}}});
    let cards = "/api/v1/plans/demo/p1/cards";
    let (status, answer) = s
        .send("POST", cards, Some(&s.owner), Some("w1"), Some(body))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    let made = json!([{"key": "s1", "goal": "ship"}, 1]);
    assert_eq!(sprint_of(&s, "N1").await, made);

    let set = json!({"fields": {"sprint": {"key": "s1"}}, "ifVersion": {"sprint": 0}});
    let (status, answer) = patch(&s, "w2", set).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let goal = json!({"fields": {"sprint": {"goal": "ship"}}, "ifVersion": {"sprint": 1}});
    let (status, answer) = patch(&s, "w3", goal).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let merged = json!([{"key": "s1", "goal": "ship"}, 2]);
    assert_eq!(sprint_of(&s, "A1").await, merged);
    let payloads = s.payloads().await;
    assert_eq!(
        payloads.last().unwrap()["changes"],
        json!([{"path": "sprint.goal", "from": null, "to": "ship"}])
    );

    let clear = json!({"fields": {"sprint": null}, "ifVersion": {"sprint": 2}});
    let (status, answer) = patch(&s, "w4", clear).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(sprint_of(&s, "A1").await, json!([null, 3]));
}

#[tokio::test]
async fn a_type_that_does_not_list_the_plugin_takes_none_of_its_fields() {
    let s = server_with(vec![Box::new(Sprint)]).await;
    let set = json!({"fields": {"sprint": {"key": "s1"}}, "ifVersion": {"sprint": 0}});
    let (status, err) = patch(&s, "w1", set).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(err["code"], "field_invalid", "{err}");
    assert_eq!(err["detail"]["path"], "/fields/sprint", "{err}");
}

#[tokio::test]
async fn a_plan_file_writes_the_plugins_fields() {
    let s = planned().await;
    let apply = "/api/v1/plans/demo/p1/apply";
    let file = "cards:
  - {code: A1, fields: {sprint: {key: s1, goal: ship}}, versions: {sprint: 0}}
  - {code: T1, title: From a file, fields: {type: {name: code}, sprint: {key: s1}}}
";
    let (status, answer) = s.post_text(apply, &s.owner, Some("w1"), file).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let made = json!([{"key": "s1", "goal": "ship"}, 1]);
    assert_eq!(sprint_of(&s, "A1").await, made);
    assert_eq!(sprint_of(&s, "T1").await, json!([{"key": "s1"}, 1]));
    // The same file again finds everything as it left it.
    let (status, answer) = s.post_text(apply, &s.owner, Some("w1b"), file).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(sprint_of(&s, "A1").await, made);

    // A stale file whose write is refused for another reason: a sent field that differs
    // answers the conflict; one that holds what is stored is no change of the file's.
    let goal = json!({"fields": {"sprint": {"goal": "learn"}}, "ifVersion": {"sprint": 1}});
    assert_eq!(patch(&s, "w2", goal).await.0, StatusCode::OK);
    for (key, sprint, expected) in [
        ("w3", "{key: s2}", "version_conflict"),
        ("w4", "{key: s1}", "field_invalid"),
    ] {
        let file = format!(
            "cards:\n  - {{code: A1, fields: {{sprint: {sprint}, plan: {{lane: nope}}}}, versions: {{sprint: 1, plan: 1}}}}\n"
        );
        let (_, err) = s.post_text(apply, &s.owner, Some(key), &file).await;
        assert_eq!(err["code"], expected, "{sprint}: {err}");
    }
}

#[tokio::test]
async fn a_plan_file_answers_for_its_own_changes_not_the_plugins() {
    let s = server_with(vec![Box::new(Stamps)]).await;
    let listed = types(json!({"schemas": ["extra"], "modules": ["stamps"]}));
    let body = json!({"definition": listed, "ifVersion": 1});
    assert_eq!(s.put(TYPES, &s.owner, "t0", body).await.0, StatusCode::OK);
    let set = json!({"fields": {"stamps": {"key": "s1"}}, "ifVersion": {"stamps": 0}});
    assert_eq!(patch(&s, "w1", set).await.0, StatusCode::OK);
    let (_, card) = s.get(CARD, &s.owner).await;
    let title = &card["versions"]["title"];

    // Another write stamps the card after the file was made.
    let other = json!({"fields": {"plan": {"order": 9}}, "ifVersion": {"plan": 1}});
    let (status, answer) = patch(&s, "w2", other).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let file = |key: &str, new: &str| {
        format!(
            "cards:\n  - {{code: A1, title: {new}, fields: {{stamps: {{key: {key}}}}}, versions: {{stamps: 1, title: {title}}}}}\n"
        )
    };
    let apply = "/api/v1/plans/demo/p1/apply";
    let (_, err) = s
        .post_text(apply, &s.owner, Some("w3"), &file("s2", "New"))
        .await;
    assert_eq!(err["code"], "version_conflict", "{err}");
    let (status, answer) = s
        .post_text(apply, &s.owner, Some("w4"), &file("s1", "New"))
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
}

#[tokio::test]
async fn a_plan_file_clears_the_plugins_data_when_the_type_drops_it() {
    let s = planned().await;
    let apply = "/api/v1/plans/demo/p1/apply";
    let set = json!({"fields": {"sprint": {"key": "s1"}}, "ifVersion": {"sprint": 0}});
    assert_eq!(patch(&s, "w1", set).await.0, StatusCode::OK);
    let file = |fields: &str| format!("cards:\n  - {{code: A1, fields: {{{fields}}}}}\n");
    let (_, err) = s
        .post_text(
            apply,
            &s.owner,
            Some("w2"),
            &file("type: {name: op}, extra: null"),
        )
        .await;
    assert_eq!(err["code"], "field_invalid", "{err}");
    // `T1` never held either.
    let made = "cards:\n  - {code: T1, title: T, fields: {type: {name: code}}}\n";
    let (status, answer) = s.post_text(apply, &s.owner, Some("w3"), made).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let fields = "fields: {type: {name: op}, extra: null, sprint: null}";
    let clear = format!("cards:\n  - {{code: A1, {fields}}}\n  - {{code: T1, {fields}}}\n");
    // The same file again finds everything cleared.
    for key in ["w4", "w5"] {
        let (status, answer) = s.post_text(apply, &s.owner, Some(key), &clear).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(sprint_of(&s, "A1").await, json!([null, 2]));
    }
}

#[tokio::test]
async fn project_types_in_a_plan_file_compare_their_plugins() {
    let s = planned().await;
    for (key, modules, status) in [
        ("w1", "[sprint]", StatusCode::OK),
        ("w2", "[]", StatusCode::UNPROCESSABLE_ENTITY),
    ] {
        let file = format!(
            "project_schemas:\n  type: {{version: 2, body: {{types: {{code: {{schemas: [extra], modules: {modules}}}}}}}}}\n"
        );
        let (got, answer) = s
            .post_text("/api/v1/plans/demo/p1/apply", &s.owner, Some(key), &file)
            .await;
        assert_eq!(got, status, "{answer}");
        if status != StatusCode::OK {
            assert_eq!(answer["code"], "schema_mismatch", "{answer}");
        }
    }
}

/// The codes of plan `p1`'s cards that pass `filter`, or the refusal.
async fn found(s: &Server, filter: &str) -> Value {
    let uri = format!("/api/v1/plans/demo/p1/cards?{filter}");
    let (status, answer) = s.get(&uri, &s.owner).await;
    if status != StatusCode::OK {
        return json!([status.as_u16(), answer["code"]]);
    }
    let cards = answer["cards"].as_array().unwrap();
    cards.iter().map(|c| c["code"].clone()).collect()
}

#[tokio::test]
async fn declared_index_paths_filter_the_listing() {
    let s = planned().await;
    let sprint = json!({"key": "s1", "size": 3, "tags": ["b", "a", "b"]});
    let set = json!({"fields": {"sprint": sprint}, "ifVersion": {"sprint": 0}});
    assert_eq!(patch(&s, "w1", set).await.0, StatusCode::OK);
    let rows = |size: &str| {
        [("key", "s1"), ("size", size), ("tags", "a"), ("tags", "b")]
            .map(|(f, v)| (format!("sprint.{f}"), v.to_owned()))
    };
    assert_eq!(s.index(1).await, rows("3"));
    for (filter, expected) in [
        ("f.sprint.key=s1", json!(["A1"])),
        ("f.sprint.key=s2", json!([])),
        ("f.sprint.size=3.0", json!(["A1"])),
        ("f.sprint.tags=a", json!(["A1"])),
        ("f.sprint.size=big", json!([422, "field_invalid"])),
        // A field the plugin does not index, and no field of it.
        ("f.sprint.goal=x", json!([400, "field_not_indexed"])),
        ("f.sprint.nope=x", json!([400, "field_not_indexed"])),
    ] {
        assert_eq!(found(&s, filter).await, expected, "{filter}");
    }

    // Indexing a data field of the same type keeps the plugin's rows.
    let body = json!({"definition": {"properties": {
        "model": {"type": "string", "x-indexed": true}}}, "ifVersion": 1});
    let uri = "/api/v1/schemas/demo/extra";
    let (status, answer) = s.put(uri, &s.owner, "w2", body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let mut expected = vec![("extra.model".to_owned(), "m1".to_owned())];
    expected.extend(rows("3"));
    assert_eq!(s.index(1).await, expected);

    // So do a type settings write that brings another indexed field, and a status write.
    let more = json!({"definition": {"properties": {
        "area": {"type": "string", "x-indexed": true}}}, "ifVersion": 0});
    let (status, answer) = s
        .put("/api/v1/schemas/demo/more", &s.owner, "w4", more)
        .await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    let code = json!({"schemas": ["extra", "more"], "modules": ["sprint"]});
    let body = json!({"definition": types(code), "ifVersion": 2});
    let (status, answer) = s.put(TYPES, &s.owner, "w5", body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(s.index(1).await, expected);
    let note = json!({"note": "On hold", "ifVersion": {"workflow": 1}});
    let uri = format!("{CARD}/status");
    let (status, answer) = s
        .send("POST", &uri, Some(&s.owner), Some("w6"), Some(note))
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(s.index(1).await, expected);

    let clear = json!({"fields": {"sprint": null}, "ifVersion": {"sprint": 2}});
    assert_eq!(patch(&s, "w3", clear).await.0, StatusCode::OK);
    assert_eq!(found(&s, "f.sprint.key=s1").await, json!([]));
}

#[tokio::test]
async fn a_project_that_uses_no_plugin_does_not_see_it() {
    let s = server_with(vec![Box::new(Sprint)]).await;
    let refused = json!([400, "field_not_indexed"]);
    assert_eq!(found(&s, "f.sprint.key=s1").await, refused);
    let (_, list) = s.get("/api/v1/schemas/demo", &s.owner).await;
    let mut kinds = common::names(&list).into_iter().map(|(_, kind)| kind);
    assert!(kinds.all(|k| k != "plugin"), "{list}");
}

#[tokio::test]
async fn the_schema_listing_shows_the_plugins_a_type_lists() {
    let s = planned().await;
    let (_, list) = s.get("/api/v1/schemas/demo/plans/p1", &s.owner).await;
    let shown = list["schemas"].as_array().unwrap().iter();
    let plugins: Vec<&Value> = shown.filter(|x| x["kind"] == "plugin").collect();
    let text = |more: Value| {
        let mut field = json!({"type": "string"});
        let more = more.as_object().unwrap().clone();
        field.as_object_mut().unwrap().extend(more);
        field
    };
    assert_eq!(
        json!(plugins),
        json!([{"name": "sprint", "kind": "plugin", "definition": {
            "type": "object",
            "properties": {
                "key": text(json!({"x-indexed": true})),
                "goal": text(json!({"nullable": true})),
                "size": {"type": "integer", "nullable": true, "x-indexed": true},
                "tags": {"type": "array", "items": {"type": "string"},
                         "nullable": true, "x-indexed": true},
                "moved": text(json!({"nullable": true, "x-server-managed": true})),
            }
        }}])
    );
}

#[tokio::test]
async fn an_export_applies_again_and_puts_the_plugins_fields_back() {
    let s = planned().await;
    let set = json!({"fields": {"sprint": {"key": "s1"}}, "ifVersion": {"sprint": 0}});
    assert_eq!(patch(&s, "w1", set).await.0, StatusCode::OK);
    // The server's field shows on the card, and not in the file.
    let doing = json!({"to": "doing", "ifVersion": {"workflow": 1}});
    let uri = format!("{CARD}/status");
    let (status, answer) = s
        .send("POST", &uri, Some(common::SESSION), Some("w2"), Some(doing))
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let stamped = json!([{"key": "s1", "moved": "doing"}, 2]);
    assert_eq!(sprint_of(&s, "A1").await, stamped);
    let export = || async {
        let uri = "/api/v1/plans/demo/p1/export";
        let (_, _, bytes) = s.get_raw(uri, &s.owner).await;
        String::from_utf8(bytes).unwrap()
    };
    let file = export().await;
    assert!(!file.contains("moved"), "{file}");
    let apply = "/api/v1/plans/demo/p1/apply";
    let (status, answer) = s.post_text(apply, &s.owner, Some("w3"), &file).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(sprint_of(&s, "A1").await, stamped);

    // A goal set since the export: the file has none, so it is stale.
    let goal = json!({"fields": {"sprint": {"goal": "ship"}}, "ifVersion": {"sprint": 2}});
    assert_eq!(patch(&s, "w4", goal).await.0, StatusCode::OK);
    let (_, err) = s.post_text(apply, &s.owner, Some("w5"), &file).await;
    assert_eq!(err["code"], "version_conflict", "{err}");
    let current = file.replace("sprint: 2", "sprint: 3");
    let (status, answer) = s.post_text(apply, &s.owner, Some("w6"), &current).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        sprint_of(&s, "A1").await,
        json!([{"key": "s1", "moved": "doing"}, 4])
    );
}

#[tokio::test]
async fn prime_shows_only_what_the_types_plugins_compute() {
    let s = with_plugins(vec![Box::new(Sprint), Box::new(Shows)]).await;
    let body = json!({"code": "O1", "title": "Op", "fields": {"type": {"name": "op"}}});
    let cards = "/api/v1/plans/demo/p1/cards";
    let (status, answer) = s
        .send("POST", cards, Some(&s.owner), Some("w1"), Some(body))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    let (_, listed) = s.get(&format!("{CARD}/prime"), &s.owner).await;
    assert_eq!(
        listed["modules"],
        json!({"shows": "all", "sprint": false}),
        "{listed}"
    );
    let (_, other) = s.get("/api/v1/cards/demo/O1/prime", &s.owner).await;
    assert_eq!(other["modules"], json!({"shows": "all"}), "{other}");
}

#[tokio::test]
async fn a_create_an_archive_and_an_apply_write_the_plugins_rows() {
    let s = planned().await;
    let row = |key: &str| vec![("sprint.key".to_owned(), key.to_owned())];
    let id = async |code: &str| -> i64 {
        sqlx::query_scalar("SELECT id FROM card WHERE code = ?1")
            .bind(code)
            .fetch_one(s.store.pool())
            .await
            .unwrap()
    };
    let new = json!({"code": "N1", "title": "New",
                     "fields": {"type": {"name": "code"}, "sprint": {"key": "s1"}}});
    let uri = "/api/v1/plans/demo/p1/cards";
    let (status, answer) = s
        .send("POST", uri, Some(&s.owner), Some("w1"), Some(new))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    let n1 = id("N1").await;
    assert_eq!(s.index(n1).await, row("s1"));

    let body = json!({"ifVersion": {"lifecycle": 1}});
    let uri = "/api/v1/cards/demo/N1/archive";
    let (status, answer) = s
        .send("POST", uri, Some(&s.owner), Some("w2"), Some(body))
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(s.index(n1).await, row("s1"));

    let file = "cards:
  - {code: N2, title: Two, fields: {type: {name: code}, sprint: {key: s2}}}
  - {code: A1, fields: {sprint: {key: s3}}}
";
    let uri = "/api/v1/plans/demo/p1/apply";
    let (status, answer) = s.post_text(uri, &s.owner, Some("w3"), file).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(s.index(id("N2").await).await, row("s2"));
    assert_eq!(found(&s, "f.sprint.key=s3").await, json!(["A1"]));
}
