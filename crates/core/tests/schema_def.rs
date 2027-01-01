use cardplan_core::error::{Error, IncompatibleReason};
use cardplan_core::schema::{
    FieldType, Format, Layer, Role, ScalarType, SchemaDef, check_field_name, check_schema_name,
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
    let of_plugin = Role::Plugin("cap.size".into());
    assert_eq!(Role::parse("cap.size"), Some(of_plugin));
    for bad in [
        "size", "cap.", ".size", "cap.a.b", "Cap.size", "prompt.", "",
    ] {
        assert_eq!(Role::parse(bad), None, "{bad}");
    }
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
                "/properties/a/description".into(),
                IncompatibleReason::KeywordNotForLayer("description".into())
            ),
            (
                "/properties/a/title".into(),
                IncompatibleReason::KeywordNotForLayer("title".into())
            ),
            (
                "/title".into(),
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

#[test]
fn array_items_take_an_enum_and_strings_take_a_format() {
    let def = SchemaDef::parse(
        &json!({"properties": {
            "due": {"type": "string", "format": "date"},
            "at": {"type": "string", "format": "date-time"},
            "tags": {"type": "array", "items": {"type": "string", "enum": ["bug", "docs"]}},
            "days": {"type": "array", "items": {"type": "string", "format": "date"}}
        }}),
        Layer::Project,
        &[],
    )
    .unwrap();
    assert_eq!(def.properties["due"].format, Some(Format::Date));
    assert_eq!(def.properties["at"].format, Some(Format::DateTime));
    assert_eq!(
        def.properties["tags"].items.enum_values,
        Some(vec![json!("bug"), json!("docs")])
    );
    assert_eq!(def.properties["tags"].enum_values, None);
    assert_eq!(def.properties["days"].items.format, Some(Format::Date));
}

#[test]
fn formats_and_item_options_must_fit_the_field() {
    let err = SchemaDef::parse(
        &json!({"properties": {
            "a": {"type": "string", "format": "uri"},
            "b": {"type": "string", "format": 1},
            "c": {"type": "integer", "format": "date"},
            "d": {"type": "array", "items": {"type": "string"}, "format": "date"},
            "e": {"type": "array", "items": {"type": "integer", "format": "date"}},
            "f": {"type": "array", "items": {"type": "integer", "enum": [1, "x"]}},
            "g": {"type": "array", "items": {"type": "string", "enum": []}},
            "h": {"type": "array", "items": {"type": "string", "enum": "x"}},
            "i": {"type": "string", "format": "date", "enum": ["2026-12-31", "soon"]},
            "j": {"type": "array", "items": {"type": "string", "format": "date", "enum": ["soon"]}},
            "k": {"type": "string", "items": {"enum": ["x"]}},
            "m": {"type": "string", "format": "date", "maxLength": 40},
            "l": {"type": "string", "format": "date-time", "enum": ["2026-12-31T10:00:00.000Z", "2026-12-31T18:00:00+08:00"]}
        }}),
        Layer::Project,
        &[],
    )
    .unwrap_err();
    use IncompatibleReason as R;
    let at = |path: &str, reason| (format!("/properties/{path}"), reason);
    assert_eq!(
        reasons(err),
        vec![
            at("a/format", R::UnknownFormat("uri".into())),
            at("b/format", R::Malformed),
            at("c/format", R::KeywordNotForType("format".into())),
            at("d/format", R::KeywordNotForType("format".into())),
            at("e/items/format", R::KeywordNotForType("format".into())),
            at("f/items/enum/1", R::BadEnumValue),
            at("g/items/enum", R::EmptyEnum),
            at("h/items/enum", R::Malformed),
            at("i/enum/1", R::BadEnumValue),
            at("j/items/enum/0", R::BadEnumValue),
            at("k/items", R::UnsupportedKeyword("items".into())),
            at("l/enum/1", R::BadEnumValue),
            at("m/maxLength", R::KeywordNotForType("maxLength".into())),
        ]
    );
}

#[test]
fn a_plan_field_may_write_items_without_types() {
    let schema = json!({"properties": {"tags": {"items": {"enum": ["bug"]}}}});
    let plan = SchemaDef::parse(&schema, Layer::Plan, &[]).unwrap();
    assert_eq!(plan.properties["tags"].ty, None);
    assert_eq!(
        plan.properties["tags"].items.enum_values,
        Some(vec![json!("bug")])
    );

    let err = SchemaDef::parse(
        &json!({"properties": {
            "a": {"items": {"type": "string", "enum": ["bug"]}},
            "b": {"items": ["bug"]}
        }}),
        Layer::Plan,
        &[],
    )
    .unwrap_err();
    assert_eq!(
        reasons(err),
        vec![
            (
                "/properties/a/items/type".into(),
                IncompatibleReason::UnsupportedKeyword("type".into())
            ),
            ("/properties/b/items".into(), IncompatibleReason::Malformed),
        ]
    );
}

#[test]
fn issues_come_in_path_order_with_array_indexes_as_numbers() {
    let mut options = vec![json!("x"); 11];
    options[2] = json!(1);
    options[10] = json!(2);
    let err = SchemaDef::parse(
        &json!({
            "zz": 1,
            "properties": {
                "b": {"type": "integer", "maxLength": 3, "enum": []},
                "a": {"type": "string", "enum": options}
            },
            "required": ["a", "gone"]
        }),
        Layer::Project,
        &[],
    )
    .unwrap_err();
    let paths: Vec<String> = reasons(err).into_iter().map(|(path, _)| path).collect();
    assert_eq!(
        paths,
        [
            "/properties/a/enum/2",
            "/properties/a/enum/10",
            "/properties/b/enum",
            "/properties/b/maxLength",
            "/required/1",
            "/zz",
        ]
    );
}
