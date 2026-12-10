use cardplan_core::error::{Error, IncompatibleReason};
use cardplan_core::schema::{
    FieldType, Layer, Role, ScalarType, SchemaDef, check_field_name, check_schema_name,
};
use serde_json::json;

fn reasons(err: Error) -> Vec<(String, IncompatibleReason)> {
    match err {
        Error::SchemaIncompatible(items) => items.into_iter().map(|i| (i.path, i.reason)).collect(),
        other => panic!("expected schema_incompatible, got {other:?}"),
    }
}

#[test]
fn parses_every_supported_keyword() {
    let def = SchemaDef::parse(
        &json!({
            "properties": {
                "model": {"type": "string", "maxLength": 40, "enum": ["a", "b"],
                          "title": "Model", "description": "Which model", "x-role": "model",
                          "x-indexed": true},
                "asks": {"type": "array", "items": {"type": "string"}, "maxItems": 5, "x-role": "asks"},
                "count": {"type": "integer"},
                "ratio": {"type": "number"},
                "done": {"type": "boolean"}
            },
            "required": ["model"]
        }),
        Layer::Project, &[])
    .unwrap();

    let model = &def.properties["model"];
    assert_eq!(model.ty, Some(FieldType::Scalar(ScalarType::String)));
    assert_eq!(model.max_length, Some(40));
    assert_eq!(model.enum_values, Some(vec![json!("a"), json!("b")]));
    assert_eq!(model.title.as_deref(), Some("Model"));
    assert_eq!(model.description.as_deref(), Some("Which model"));
    assert_eq!(model.role, Some(Role::Model));
    assert!(model.indexed);
    let asks = &def.properties["asks"];
    assert_eq!(asks.ty, Some(FieldType::Array(ScalarType::String)));
    assert_eq!(asks.max_items, Some(5));
    assert_eq!(
        def.properties["count"].ty,
        Some(FieldType::Scalar(ScalarType::Integer))
    );
    assert_eq!(
        def.properties["ratio"].ty,
        Some(FieldType::Scalar(ScalarType::Number))
    );
    assert_eq!(
        def.properties["done"].ty,
        Some(FieldType::Scalar(ScalarType::Boolean))
    );
    assert!(def.required.contains("model"));
}

#[test]
fn accepts_explicit_object_type_and_closed_additional_properties() {
    let def = SchemaDef::parse(
        &json!({"type": "object", "additionalProperties": false,
                "properties": {"a": {"type": "string"}}}),
        Layer::Project,
        &[],
    );
    assert!(def.is_ok());
}

#[test]
fn rejects_open_additional_properties() {
    let err = SchemaDef::parse(
        &json!({"additionalProperties": true, "properties": {}}),
        Layer::Project,
        &[],
    )
    .unwrap_err();
    assert_eq!(
        reasons(err),
        vec![(
            "/additionalProperties".into(),
            IncompatibleReason::UnsupportedKeyword("additionalProperties".into())
        )]
    );
}

#[test]
fn rejects_nested_objects_and_refs() {
    let err = SchemaDef::parse(
        &json!({"properties": {
            "nested": {"type": "object"},
            "linked": {"$ref": "#/defs/x"}
        }}),
        Layer::Project,
        &[],
    )
    .unwrap_err();
    let got = reasons(err);
    assert!(got.contains(&(
        "/properties/nested/type".into(),
        IncompatibleReason::BadType
    )));
    assert!(got.contains(&(
        "/properties/linked/$ref".into(),
        IncompatibleReason::UnsupportedKeyword("$ref".into())
    )));
}

#[test]
fn rejects_arrays_of_arrays_and_extra_item_keywords() {
    let err = SchemaDef::parse(
        &json!({"properties": {
            "deep": {"type": "array", "items": {"type": "array"}},
            "loose": {"type": "array", "items": {"type": "string", "minLength": 1}}
        }}),
        Layer::Project,
        &[],
    )
    .unwrap_err();
    let got = reasons(err);
    assert!(got.contains(&(
        "/properties/deep/items/type".into(),
        IncompatibleReason::BadType
    )));
    assert!(got.contains(&(
        "/properties/loose/items/minLength".into(),
        IncompatibleReason::UnsupportedKeyword("minLength".into())
    )));
}

#[test]
fn project_fields_need_a_type_but_plan_fields_may_inherit_it() {
    let schema = json!({"properties": {"lane": {"enum": ["a"]}}});
    let err = SchemaDef::parse(&schema, Layer::Project, &[]).unwrap_err();
    assert_eq!(
        reasons(err),
        vec![("/properties/lane".into(), IncompatibleReason::MissingType)]
    );
    let plan = SchemaDef::parse(&schema, Layer::Plan, &[]).unwrap();
    assert_eq!(plan.properties["lane"].ty, None);
}

#[test]
fn keywords_must_fit_the_field_type() {
    let err = SchemaDef::parse(
        &json!({"properties": {
            "n": {"type": "integer", "maxLength": 3},
            "s": {"type": "string", "maxItems": 3},
            "l": {"type": "array", "items": {"type": "string"}, "maxLength": 3},
            "e": {"type": "array", "items": {"type": "string"}, "enum": ["x"]}
        }}),
        Layer::Project,
        &[],
    )
    .unwrap_err();
    let got = reasons(err);
    for (path, kw) in [
        ("/properties/n/maxLength", "maxLength"),
        ("/properties/s/maxItems", "maxItems"),
        ("/properties/l/maxLength", "maxLength"),
        ("/properties/e/enum", "enum"),
    ] {
        assert!(
            got.contains(&(
                path.into(),
                IncompatibleReason::KeywordNotForType(kw.into())
            )),
            "{path}: {got:?}"
        );
    }
}

#[test]
fn enum_values_must_match_the_type() {
    let err = SchemaDef::parse(
        &json!({"properties": {"n": {"type": "integer", "enum": [1, "two"]}}}),
        Layer::Project,
        &[],
    )
    .unwrap_err();
    assert_eq!(
        reasons(err),
        vec![(
            "/properties/n/enum/1".into(),
            IncompatibleReason::BadEnumValue
        )]
    );
}

#[test]
fn roles_come_from_the_fixed_list() {
    let err = SchemaDef::parse(
        &json!({"properties": {"x": {"type": "string", "x-role": "owner"}}}),
        Layer::Project,
        &[],
    )
    .unwrap_err();
    assert_eq!(
        reasons(err),
        vec![(
            "/properties/x/x-role".into(),
            IncompatibleReason::UnknownRole("owner".into())
        )]
    );
}

#[test]
fn every_role_parses() {
    for role in Role::ALL {
        assert_eq!(Role::parse(role.as_str()), Some(role));
    }
    assert_eq!(Role::ALL.len(), 10);
}

#[test]
fn roles_have_fixed_types() {
    let err = SchemaDef::parse(
        &json!({"properties": {
            "asks": {"type": "string", "x-role": "asks"},
            "prompt": {"type": "array", "items": {"type": "string"}, "x-role": "prompt"},
            "effort": {"type": "integer", "x-role": "effort"}
        }}),
        Layer::Project,
        &[],
    )
    .unwrap_err();
    let got = reasons(err);
    assert_eq!(got.len(), 3, "{got:?}");
    assert!(got.contains(&(
        "/properties/asks/x-role".into(),
        IncompatibleReason::RoleTypeMismatch {
            role: Role::Asks,
            expected: FieldType::Array(ScalarType::String)
        }
    )));
    assert!(got.contains(&(
        "/properties/prompt/x-role".into(),
        IncompatibleReason::RoleTypeMismatch {
            role: Role::Prompt,
            expected: FieldType::Scalar(ScalarType::String)
        }
    )));
}

#[test]
fn a_role_appears_once_per_schema() {
    let err = SchemaDef::parse(
        &json!({"properties": {
            "a": {"type": "string", "x-role": "prompt"},
            "b": {"type": "string", "x-role": "prompt"}
        }}),
        Layer::Project,
        &[],
    )
    .unwrap_err();
    assert_eq!(
        reasons(err),
        vec![(
            "/properties/b/x-role".into(),
            IncompatibleReason::DuplicateRole(Role::Prompt)
        )]
    );
}

#[test]
fn required_must_name_declared_fields_in_the_project_layer() {
    let err = SchemaDef::parse(
        &json!({"properties": {"a": {"type": "string"}}, "required": ["b"]}),
        Layer::Project,
        &[],
    )
    .unwrap_err();
    assert_eq!(
        reasons(err),
        vec![("/required/0".into(), IncompatibleReason::RequiredUnknown)]
    );
    // A plan layer may require a field that only the project layer declares.
    assert!(SchemaDef::parse(&json!({"required": ["b"]}), Layer::Plan, &[]).is_ok());
}

#[test]
fn field_names_are_lowercase_identifiers() {
    for ok in ["a", "title_en", "x2", "done_when"] {
        assert!(check_field_name(ok, &[]).is_ok(), "{ok}");
    }
    for bad in ["", "_v", "A", "2x", "a-b", "a b", "名稱"] {
        assert_eq!(
            check_field_name(bad, &[]).unwrap_err().reason,
            IncompatibleReason::BadName,
            "{bad}"
        );
    }
    let err = SchemaDef::parse(
        &json!({"properties": {"_v": {"type": "integer"}}}),
        Layer::Project,
        &[],
    )
    .unwrap_err();
    assert_eq!(
        reasons(err),
        vec![("/properties/_v".into(), IncompatibleReason::BadName)]
    );
}

#[test]
fn schema_names_exclude_title_builtins_and_plugins() {
    assert!(check_schema_name("extra", &[]).is_ok());
    for reserved in [
        "title",
        "plan",
        "type",
        "workflow",
        "lifecycle",
        "links",
        "audit",
        "decision",
    ] {
        assert_eq!(
            reasons(check_schema_name(reserved, &[]).unwrap_err()),
            vec![("".into(), IncompatibleReason::ReservedName)],
            "{reserved}"
        );
    }
    assert_eq!(
        reasons(check_schema_name("budget", &["budget"]).unwrap_err()),
        vec![("".into(), IncompatibleReason::ReservedName)]
    );
    assert_eq!(
        reasons(check_schema_name("_v", &[]).unwrap_err()),
        vec![("".into(), IncompatibleReason::BadName)]
    );
}

#[test]
fn rejects_non_object_definitions() {
    let err = SchemaDef::parse(&json!(["a"]), Layer::Project, &[]).unwrap_err();
    assert_eq!(
        reasons(err),
        vec![("".into(), IncompatibleReason::Malformed)]
    );
}

#[test]
fn limits_must_be_non_negative_integers() {
    let err = SchemaDef::parse(
        &json!({"properties": {"s": {"type": "string", "maxLength": -1}}}),
        Layer::Project,
        &[],
    )
    .unwrap_err();
    assert_eq!(
        reasons(err),
        vec![(
            "/properties/s/maxLength".into(),
            IncompatibleReason::Malformed
        )]
    );
}

#[test]
fn an_empty_enum_is_refused() {
    let err = SchemaDef::parse(
        &json!({"properties": {"a": {"type": "string", "enum": []}}}),
        Layer::Project,
        &[],
    )
    .unwrap_err();
    assert_eq!(
        reasons(err),
        vec![("/properties/a/enum".into(), IncompatibleReason::EmptyEnum)]
    );
}

#[test]
fn field_names_exclude_title_builtins_and_plugins() {
    let err = SchemaDef::parse(
        &json!({"properties": {
            "title": {"type": "string"},
            "plan": {"type": "string"},
            "budget": {"type": "string"},
            "summary": {"type": "string"}
        }}),
        Layer::Project,
        &["budget"],
    )
    .unwrap_err();
    assert_eq!(
        reasons(err),
        vec![
            (
                "/properties/budget".into(),
                IncompatibleReason::ReservedName
            ),
            ("/properties/plan".into(), IncompatibleReason::ReservedName),
            ("/properties/title".into(), IncompatibleReason::ReservedName),
        ]
    );
}

#[test]
fn only_the_project_layer_sets_title_and_description() {
    let schema = json!({
        "title": "Extra",
        "properties": {
            "a": {"type": "string", "title": "A", "description": "about a"}
        }
    });
    assert!(SchemaDef::parse(&schema, Layer::Project, &[]).is_ok());
    let err = SchemaDef::parse(&schema, Layer::Plan, &[]).unwrap_err();
    assert_eq!(
        reasons(err),
        vec![
            (
                "/title".into(),
                IncompatibleReason::KeywordNotForLayer("title".into())
            ),
            (
                "/properties/a/description".into(),
                IncompatibleReason::KeywordNotForLayer("description".into())
            ),
            (
                "/properties/a/title".into(),
                IncompatibleReason::KeywordNotForLayer("title".into())
            ),
        ]
    );
}

#[test]
fn schema_title_and_description_must_be_strings() {
    let err = SchemaDef::parse(
        &json!({"title": 1, "description": ["x"], "properties": {}}),
        Layer::Project,
        &[],
    )
    .unwrap_err();
    assert_eq!(
        reasons(err),
        vec![
            ("/description".into(), IncompatibleReason::Malformed),
            ("/title".into(), IncompatibleReason::Malformed),
        ]
    );
}
