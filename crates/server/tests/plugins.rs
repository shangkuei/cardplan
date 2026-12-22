//! Plugin names against stored data schemas: at server start, and on every schema write.
mod common;

use axum::http::StatusCode;
use cardplan_core::module::{CardModule, RegistryError};
use cardplan_core::schema::{FieldType, ScalarType};
use cardplan_server::app::plugins::{self, PluginError};
use cardplan_server::store::Reads;
use common::{extra, seeded, server_with};
use serde_json::json;

struct Plugin(&'static str);

impl CardModule for Plugin {
    fn name(&self) -> &'static str {
        self.0
    }
}

fn plugin(name: &'static str) -> Box<dyn CardModule> {
    Box::new(Plugin(name))
}

async fn refused(plugins: Vec<Box<dyn CardModule>>) -> Vec<RegistryError> {
    let (store, _) = seeded().await;
    match plugins::registry(&store.read().await.unwrap(), plugins).await {
        Err(PluginError::Conflicts(conflicts, _)) => conflicts,
        Err(other) => panic!("expected conflicts, got {other}"),
        Ok(_) => panic!("expected conflicts, got a registry"),
    }
}

#[tokio::test]
async fn start_refuses_a_plugin_named_like_a_stored_schema() {
    assert_eq!(
        refused(vec![plugin("extra")]).await,
        [RegistryError::SchemaNameClash("extra".into())]
    );
}

#[tokio::test]
async fn start_refuses_a_plugin_named_like_a_stored_field() {
    assert_eq!(
        refused(vec![plugin("model")]).await,
        [RegistryError::FieldNameClash {
            plugin: "model".into(),
            schema: "extra".into()
        }]
    );
}

#[tokio::test]
async fn start_checks_plan_layer_fields_of_every_project() {
    let (store, _) = seeded().await;
    sqlx::query(
        r#"INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at) VALUES
             (1, 2, 'extra', '{"properties": {"effort": {"type": "string"}}}', 1, 't'),
             (2, NULL, 'notes', '{"properties": {"text": {"type": "string"}}}', 1, 't')"#,
    )
    .execute(store.pool())
    .await
    .unwrap();
    let conflicts = match plugins::registry(
        &store.read().await.unwrap(),
        vec![plugin("effort"), plugin("text")],
    )
    .await
    {
        Err(PluginError::Conflicts(conflicts, _)) => conflicts,
        _ => panic!("expected conflicts"),
    };
    assert_eq!(
        conflicts,
        [
            RegistryError::FieldNameClash {
                plugin: "effort".into(),
                schema: "extra".into()
            },
            RegistryError::FieldNameClash {
                plugin: "text".into(),
                schema: "notes".into()
            },
        ]
    );
}

#[tokio::test]
async fn start_lists_every_conflict_in_its_message() {
    let (store, _) = seeded().await;
    let err = plugins::registry(
        &store.read().await.unwrap(),
        vec![plugin("extra"), plugin("model")],
    )
    .await
    .err()
    .expect("refused");
    let message = err.to_string();
    assert!(
        message.contains("plugin extra is named like the data schema extra (in demo)"),
        "{message}"
    );
    assert!(
        message.contains("plugin model is named like a field of the data schema extra (in demo)"),
        "{message}"
    );
}

/// A plugin that requires others.
struct Needs(&'static str, &'static [&'static str]);

impl CardModule for Needs {
    fn name(&self) -> &'static str {
        self.0
    }
    fn requires(&self) -> &'static [&'static str] {
        self.1
    }
}

#[tokio::test]
async fn start_says_which_requirements_cannot_be_met() {
    let (store, _) = seeded().await;
    let plugins: Vec<Box<dyn CardModule>> = vec![
        Box::new(Needs("alpha", &["beta", "nope"])),
        Box::new(Needs("beta", &["alpha"])),
    ];
    let err = plugins::registry(&store.read().await.unwrap(), plugins)
        .await
        .err()
        .expect("refused");
    assert_eq!(
        err.to_string(),
        "plugins cannot be registered:\n  - plugin alpha requires nope, which this server does \
         not have\n  - plugins require each other: alpha, beta"
    );
}

/// A plugin that gets its roles wrong in every way.
struct Misroled;

impl CardModule for Misroled {
    fn name(&self) -> &'static str {
        "odd"
    }
    fn roles(&self) -> &'static [(&'static str, FieldType)] {
        const TEXT: FieldType = FieldType::Scalar(ScalarType::String);
        &[("size", TEXT), ("odd.a", TEXT), ("odd.a", TEXT)]
    }
    fn provides(&self) -> &'static [(&'static str, &'static str)] {
        &[("odd.a", "text")]
    }
    fn needs(&self) -> &'static [&'static str] {
        &["owner"]
    }
}

#[tokio::test]
async fn start_says_which_roles_are_wrong() {
    let (store, _) = seeded().await;
    let err = plugins::registry(&store.read().await.unwrap(), vec![Box::new(Misroled)])
        .await
        .err()
        .expect("refused");
    let message = err.to_string();
    let lines: Vec<&str> = message.lines().skip(1).collect();
    assert_eq!(
        lines,
        [
            "  - plugin odd defines the role size, not odd.<name>",
            "  - plugin odd defines or provides the role odd.a twice, or gives its field two roles",
            "  - plugin odd provides the role odd.a with text, which is not a field of its schema of the role's type",
            "  - plugin odd uses the role owner, which is not built in and no plugin defines",
        ]
    );
}

#[tokio::test]
async fn start_names_the_project_and_plan_that_hold_a_clashing_field() {
    let (store, _) = seeded().await;
    sqlx::query(
        r#"INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at) VALUES
             (1, 2, 'extra', '{"properties": {"effort": {"type": "string"}}}', 1, 't'),
             (2, NULL, 'extra', '{"properties": {"effort": {"type": "string"}}}', 1, 't')"#,
    )
    .execute(store.pool())
    .await
    .unwrap();
    let err = plugins::registry(&store.read().await.unwrap(), vec![plugin("effort")])
        .await
        .err()
        .expect("refused");
    let message = err.to_string();
    assert!(
        message.contains("a field of the data schema extra (in demo/p2, other)"),
        "{message}"
    );
}

#[tokio::test]
async fn start_accepts_a_plugin_no_stored_name_uses() {
    let (store, _) = seeded().await;
    let registry = plugins::registry(&store.read().await.unwrap(), vec![plugin("shout")])
        .await
        .unwrap();
    assert_eq!(registry.plugin_names(), ["shout"]);
}

#[tokio::test]
async fn start_without_plugins_does_not_read_stored_schemas() {
    let (store, _) = seeded().await;
    sqlx::query("DROP TABLE schema_def")
        .execute(store.pool())
        .await
        .unwrap();
    let registry = plugins::registry(&store.read().await.unwrap(), vec![])
        .await
        .unwrap();
    assert!(registry.plugin_names().is_empty());
    let err = plugins::registry(&store.read().await.unwrap(), vec![plugin("shout")])
        .await
        .err()
        .expect("refused");
    assert!(
        err.to_string()
            .starts_with("reading the data schemas of project demo:"),
        "{err}"
    );
}

#[tokio::test]
async fn a_schema_may_not_take_a_plugins_name() {
    let s = server_with(vec![plugin("shout")]).await;
    let (status, err) = s
        .put(
            "/api/v1/schemas/demo/shout",
            &s.owner,
            "w1",
            json!({"definition": extra(json!({"text": {"type": "string"}})), "ifVersion": 0}),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(err["code"], "schema_incompatible");
    assert_eq!(
        err["detail"]["issues"][0]["reason"], "reserved_name",
        "{err}"
    );
    assert!(s.events().await.is_empty());
}

#[tokio::test]
async fn a_project_layer_field_may_not_take_a_plugins_name() {
    let s = server_with(vec![plugin("shout")]).await;
    let (status, err) = s
        .put(
            "/api/v1/schemas/demo/extra",
            &s.owner,
            "w1",
            json!({"definition": extra(json!({"model": {"type": "string"}, "shout": {"type": "string"}})),
                   "ifVersion": 1}),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    let issue = &err["detail"]["issues"][0];
    assert_eq!(issue["reason"], "reserved_name", "{err}");
    assert_eq!(issue["path"], "/properties/shout", "{err}");
    assert!(s.events().await.is_empty());
}

#[tokio::test]
async fn a_plan_layer_field_may_not_take_a_plugins_name() {
    let s = server_with(vec![plugin("shout")]).await;
    let (status, err) = s
        .put(
            "/api/v1/schemas/demo/plans/p1/extra",
            &s.owner,
            "w1",
            json!({"definition": extra(json!({"shout": {"type": "string"}})), "ifVersion": 0}),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    let issue = &err["detail"]["issues"][0];
    assert_eq!(issue["reason"], "reserved_name", "{err}");
    assert_eq!(issue["path"], "/properties/shout", "{err}");
    assert!(s.events().await.is_empty());
}

#[tokio::test]
async fn type_settings_list_what_a_plugin_requires() {
    let needs = |name, others| Box::new(Needs(name, others)) as Box<dyn CardModule>;
    let s = server_with(vec![needs("alpha", &["beta"]), needs("beta", &[])]).await;
    let write = async |key: &str, modules: serde_json::Value| {
        let code = json!({"schemas": ["extra"], "modules": modules});
        let types = json!({"types": {"code": code, "op": {"schemas": []}}});
        let body = json!({"definition": types, "ifVersion": 1});
        s.put("/api/v1/schemas/demo/type", &s.owner, key, body)
            .await
    };
    let (status, err) = write("w1", json!(["alpha"])).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    let issue = json!({
        "path": "/types/code/modules/0", "reason": "module_not_listed", "detail": "beta",
    });
    assert_eq!(err["detail"]["issues"], json!([issue]), "{err}");
    let (status, answer) = write("w2", json!(["alpha", "beta"])).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
}

#[tokio::test]
async fn type_settings_may_not_list_a_plugins_name() {
    let s = server_with(vec![plugin("shout")]).await;
    let (status, err) = s
        .put(
            "/api/v1/schemas/demo/type",
            &s.owner,
            "w1",
            json!({"definition": {"types": {"code": {"schemas": ["extra"]}, "op": {"schemas": []},
                                            "loud": {"schemas": ["shout"]}}},
                   "ifVersion": 1}),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    let issue = &err["detail"]["issues"][0];
    assert_eq!(issue["reason"], "reserved_name", "{err}");
    assert_eq!(issue["path"], "/types/loud/schemas/0", "{err}");
    assert!(s.events().await.is_empty());
}

#[tokio::test]
async fn plan_type_settings_may_not_list_a_plugins_name() {
    let s = server_with(vec![plugin("shout")]).await;
    let (status, err) = s
        .put(
            "/api/v1/schemas/demo/plans/p1/type",
            &s.owner,
            "w1",
            json!({"definition": {"types": {"loud": {"schemas": ["shout"]}}}, "ifVersion": 0}),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    let issue = &err["detail"]["issues"][0];
    assert_eq!(issue["reason"], "reserved_name", "{err}");
    assert_eq!(issue["path"], "/types/loud/schemas/0", "{err}");
    assert!(s.events().await.is_empty());
}

#[tokio::test]
async fn other_names_still_write_with_a_plugin_registered() {
    let s = server_with(vec![plugin("shout")]).await;
    let (status, answer) = s
        .put(
            "/api/v1/schemas/demo/notes",
            &s.owner,
            "w1",
            json!({"definition": extra(json!({"text": {"type": "string"}})), "ifVersion": 0}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
}
