//! Roles: a value a plugin reads without naming the module or data schema that holds it.

mod common;

use axum::http::StatusCode;
use cardplan_core::module::{
    CardModule, ModuleField, ModuleSchema, ModuleType, Reject, WriteContext,
};
use cardplan_core::schema::{FieldType, ScalarType};
use common::{Server, server_with};
use serde_json::{Value, json};

const INTEGER: FieldType = FieldType::Scalar(ScalarType::Integer);

/// Defines the role `cap.size`, needs it, and refuses a card whose size grows past 8.
struct Cap;

impl CardModule for Cap {
    fn name(&self) -> &'static str {
        "cap"
    }
    fn roles(&self) -> &'static [(&'static str, FieldType)] {
        &[("cap.size", INTEGER)]
    }
    fn needs(&self) -> &'static [&'static str] {
        &["cap.size"]
    }
    fn validate(&self, ctx: &WriteContext<'_>) -> Result<(), Reject> {
        let size = |card| ctx.role(card, "cap.size").and_then(|v| v.as_i64());
        let (was, is) = (size(ctx.stored), size(ctx.card));
        if is > was && is > Some(8) {
            let detail = format!("{was:?} to {is:?}");
            return Err(Reject::new("points", "cap.too_big").with_detail(detail));
        }
        Ok(())
    }
}

static POINTS: ModuleSchema = ModuleSchema {
    name: "points",
    versioned: true,
    fields: &[
        ModuleField {
            name: "count",
            ty: ModuleType::Plain(INTEGER),
            nullable: true,
            server_managed: false,
            max_length: None,
        },
        ModuleField {
            name: "task",
            ty: ModuleType::Plain(FieldType::Scalar(ScalarType::String)),
            nullable: true,
            server_managed: false,
            max_length: None,
        },
    ],
};

/// Provides `cap.size` and the built-in role `prompt`.
struct Points;

impl CardModule for Points {
    fn name(&self) -> &'static str {
        "points"
    }
    fn schema(&self) -> Option<&ModuleSchema> {
        Some(&POINTS)
    }
    fn provides(&self) -> &'static [(&'static str, &'static str)] {
        &[("cap.size", "count"), ("prompt", "task")]
    }
}

const TYPES: &str = "/api/v1/schemas/demo/type";
const EXTRA: &str = "/api/v1/schemas/demo/extra";
const PLAN_EXTRA: &str = "/api/v1/schemas/demo/plans/p1/extra";
const CARD: &str = "/api/v1/cards/demo/A1";

async fn sized() -> Server {
    server_with(vec![Box::new(Cap), Box::new(Points)]).await
}

fn types(modules: Value) -> Value {
    json!({"types": {"code": {"schemas": ["extra"], "modules": modules}, "op": {}}})
}

/// The data schema `extra` with a field `days` that has `role`.
fn days(ty: &str, role: Option<&str>) -> Value {
    let mut days = json!({"type": ty});
    if let Some(role) = role {
        days["x-role"] = role.into();
    }
    json!({"properties": {"model": {"type": "string"}, "days": days}})
}

/// Writes a schema and gives the status and the issues, if any.
async fn put(s: &Server, uri: &str, key: &str, def: Value, version: u64) -> (StatusCode, Value) {
    let body = json!({"definition": def, "ifVersion": version});
    let (status, answer) = s.put(uri, &s.owner, key, body).await;
    (status, answer["detail"]["issues"].clone())
}

const OK: (StatusCode, Value) = (StatusCode::OK, Value::Null);

fn refused(issue: Value) -> (StatusCode, Value) {
    (StatusCode::UNPROCESSABLE_ENTITY, json!([issue]))
}

#[tokio::test]
async fn a_module_provides_a_role_to_another_and_to_the_reads() {
    let s = sized().await;
    let missing = json!({
        "path": "/types/code/modules/0", "reason": "role_not_provided", "detail": "cap.size",
    });
    let alone = put(&s, TYPES, "t1", types(json!(["cap"])), 1).await;
    assert_eq!(alone, refused(missing));
    let both = put(&s, TYPES, "t2", types(json!(["cap", "points"])), 1).await;
    assert_eq!(both, OK);

    let edit = |count: u64, v: u64| {
        json!({"fields": {"points": {"count": count, "task": "Do {CODE}"}},
               "ifVersion": {"points": v}})
    };
    let (status, answer) = s
        .send("PATCH", CARD, Some(&s.owner), Some("e1"), Some(edit(8, 0)))
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (status, answer) = s
        .send("PATCH", CARD, Some(&s.owner), Some("e2"), Some(edit(9, 1)))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["code"], "cap.too_big");
    assert_eq!(
        answer["detail"]["message"], "Some(8) to Some(9)",
        "{answer}"
    );

    let (_, prime) = s.get(&format!("{CARD}/prime"), &s.owner).await;
    assert_eq!(
        prime["roles"],
        json!({"cap.size": 8, "prompt": "Do {CODE}"})
    );
    let prompt = async || {
        let (_, _, text) = s.get_raw(&format!("{CARD}/prompt"), &s.owner).await;
        String::from_utf8(text).unwrap()
    };
    assert_eq!(prompt().await, "Do A1");

    // An empty value counts as none.
    let edit =
        json!({"fields": {"points": {"count": null, "task": ""}}, "ifVersion": {"points": 1}});
    let (status, answer) = s
        .send("PATCH", CARD, Some(&s.owner), Some("e3"), Some(edit))
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (_, prime) = s.get(&format!("{CARD}/prime"), &s.owner).await;
    assert_eq!(prime["roles"], json!({}));
    assert_eq!(prompt().await, "");
}

#[tokio::test]
async fn a_data_schema_field_provides_a_plugins_role() {
    let s = sized().await;
    let at = "/properties/days/x-role";
    let unknown = json!({"path": at, "reason": "unknown_role", "detail": "cap.other"});
    let wrong = json!({"path": at, "reason": "role_type_mismatch", "detail": "cap.size"});
    let put_days = async |uri, key, ty, role, v| put(&s, uri, key, days(ty, role), v).await;
    assert_eq!(
        put_days(EXTRA, "d1", "integer", Some("cap.other"), 1).await,
        refused(unknown)
    );
    assert_eq!(
        put_days(EXTRA, "d2", "string", Some("cap.size"), 1).await,
        refused(wrong)
    );
    assert_eq!(
        put_days(EXTRA, "d3", "integer", Some("cap.size"), 1).await,
        OK
    );
    assert_eq!(put(&s, TYPES, "t1", types(json!(["cap"])), 1).await, OK);

    // A second provider is refused, so the first gives the role up before another takes it.
    let twice = json!({
        "path": "/points/properties/count/x-role", "reason": "duplicate_role", "detail": "cap.size",
    });
    let both = put(&s, TYPES, "t2", types(json!(["cap", "points"])), 2).await;
    assert_eq!(both, refused(twice));
    // A data schema also takes a whole number written as `9.0`.
    for (key, days) in [("e1", json!(9)), ("e2", json!(9.0))] {
        let edit =
            json!({"fields": {"extra": {"model": "m1", "days": days}}, "ifVersion": {"extra": 1}});
        let (_, answer) = s
            .send("PATCH", CARD, Some(&s.owner), Some(key), Some(edit))
            .await;
        assert_eq!(answer["code"], "cap.too_big", "{answer}");
    }

    assert_eq!(put_days(EXTRA, "d4", "integer", None, 2).await, OK);
    // Until then no write of the type settings passes, even one that changes neither list.
    let missing = json!({
        "path": "/types/code/modules/0", "reason": "role_not_provided", "detail": "cap.size",
    });
    let mut other = types(json!(["cap"]));
    other["types"]["code"]["preamble"] = json!("preamble");
    assert_eq!(put(&s, TYPES, "t4", other, 2).await, refused(missing));
    let both = put(&s, TYPES, "t3", types(json!(["cap", "points"])), 2).await;
    assert_eq!(both, OK);
    // Nor may the schema take the role back while the module has it.
    let (status, issues) = put_days(EXTRA, "d5", "integer", Some("cap.size"), 3).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(issues[0]["reason"], "duplicate_role", "{issues}");
}

#[tokio::test]
async fn unchanged_lists_keep_a_role_that_a_schema_and_a_module_provide() {
    let s = sized().await;
    for sql in [
        r#"UPDATE schema_def SET body = '{"properties": {"model": {"type": "string"},
             "days": {"type": "integer", "x-role": "cap.size"}}}' WHERE name = 'extra'"#,
        r#"UPDATE schema_def SET body = '{"types": {"code": {"schemas": ["extra"],
             "modules": ["cap", "points"]}, "op": {}}}' WHERE name = 'type'"#,
    ] {
        s.sql(sql).await;
    }
    let mut same = types(json!(["cap", "points"]));
    same["types"]["code"]["preamble"] = json!("preamble");
    assert_eq!(put(&s, TYPES, "t1", same, 1).await, OK);
    // Another list is checked again.
    let (_, issues) = put(&s, TYPES, "t2", types(json!(["points", "cap"])), 2).await;
    assert_eq!(issues[0]["reason"], "duplicate_role", "{issues}");
}

#[tokio::test]
async fn a_plan_layer_puts_a_plugins_role_on_its_own_field_only_in_that_plan() {
    let s = sized().await;
    let layer = |ty: &str| json!({"properties": {"days": {"type": ty, "x-role": "cap.size"}}});
    let wrong = json!({
        "path": "/properties/days/x-role", "reason": "role_type_mismatch", "detail": "cap.size",
        "plan": "p1",
    });
    assert_eq!(
        put(&s, PLAN_EXTRA, "p1", layer("string"), 0).await,
        refused(wrong)
    );
    assert_eq!(
        put(&s, PLAN_EXTRA, "p2", layer("integer"), 0).await,
        (StatusCode::CREATED, Value::Null)
    );
    // The project's types also serve the plans without the layer.
    let (status, issues) = put(&s, TYPES, "t1", types(json!(["cap"])), 1).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(issues[0]["reason"], "role_not_provided", "{issues}");
}

#[tokio::test]
async fn a_role_whose_plugin_is_gone_stops_only_the_layer_that_holds_it() {
    let s = server_with(vec![]).await;
    let body = days("integer", Some("cap.size")).to_string();
    sqlx::query("UPDATE schema_def SET body = ? WHERE project_id = 1 AND name = 'extra'")
        .bind(body)
        .execute(s.store.pool())
        .await
        .unwrap();
    let layer = json!({"properties": {"note": {"type": "string"}}});
    let created = (StatusCode::CREATED, Value::Null);
    assert_eq!(put(&s, PLAN_EXTRA, "p1", layer, 0).await, created);
    let gone = json!({
        "path": "/properties/days/x-role", "reason": "unknown_role", "detail": "cap.size",
    });
    let same = days("integer", Some("cap.size"));
    let mut more = same.clone();
    more["properties"]["more"] = json!({"type": "string"});
    assert_eq!(put(&s, EXTRA, "d1", more, 1).await, refused(gone));
    assert_eq!(put(&s, EXTRA, "d2", days("integer", None), 1).await, OK);
}
