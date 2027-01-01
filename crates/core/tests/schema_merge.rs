use cardplan_core::error::{Error, IncompatibleReason};
use cardplan_core::schema::{
    FieldType, Format, Layer, Role, ScalarType, SchemaDef, check_type_roles, merge,
};
use serde_json::{Value, json};

fn project(v: Value) -> SchemaDef {
    SchemaDef::parse(&v, Layer::Project, &[]).unwrap()
}

fn plan(v: Value) -> SchemaDef {
    SchemaDef::parse(&v, Layer::Plan, &[]).unwrap()
}

fn reasons(err: Error) -> Vec<(Option<String>, String, IncompatibleReason)> {
    match err {
        Error::SchemaIncompatible(items) => items
            .into_iter()
            .map(|i| (i.plan, i.path, i.reason))
            .collect(),
        other => panic!("expected schema_incompatible, got {other:?}"),
    }
}

fn single(err: Error) -> (String, IncompatibleReason) {
    let mut got = reasons(err);
    assert_eq!(got.len(), 1, "{got:?}");
    let (_, path, reason) = got.remove(0);
    (path, reason)
}

#[test]
fn project_layer_alone_is_the_merged_schema() {
    let p = project(
        json!({"properties": {"model": {"type": "string", "x-role": "model"}},
                           "required": ["model"]}),
    );
    let merged = merge("extra", Some(&p), None).unwrap();
    assert_eq!(merged.name, "extra");
    assert_eq!(
        merged.fields["model"].ty,
        FieldType::Scalar(ScalarType::String)
    );
    assert_eq!(merged.fields["model"].role, Some(Role::Model));
    assert!(merged.required.contains("model"));
}

#[test]
fn plan_layer_needs_a_project_schema_of_the_same_name() {
    let pl = plan(json!({"properties": {"a": {"type": "string"}}}));
    assert_eq!(
        single(merge("extra", None, Some(&pl)).unwrap_err()),
        ("".into(), IncompatibleReason::NoProjectSchema)
    );
}

#[test]
fn properties_are_the_union_of_both_layers() {
    let p = project(json!({"properties": {"a": {"type": "string"}}}));
    let pl = plan(json!({"properties": {"b": {"type": "integer"}}}));
    let merged = merge("extra", Some(&p), Some(&pl)).unwrap();
    assert_eq!(merged.fields.keys().collect::<Vec<_>>(), vec!["a", "b"]);
}

#[test]
fn a_shared_field_keeps_one_type() {
    let p = project(json!({"properties": {"a": {"type": "string"},
                                          "l": {"type": "array", "items": {"type": "string"}}}}));
    let same = plan(json!({"properties": {"a": {"type": "string"}}}));
    assert!(merge("extra", Some(&p), Some(&same)).is_ok());

    let other = plan(json!({"properties": {"a": {"type": "integer"}}}));
    assert_eq!(
        single(merge("extra", Some(&p), Some(&other)).unwrap_err()),
        ("/properties/a/type".into(), IncompatibleReason::TypeChanged)
    );
    let other_items =
        plan(json!({"properties": {"l": {"type": "array", "items": {"type": "integer"}}}}));
    assert_eq!(
        single(merge("extra", Some(&p), Some(&other_items)).unwrap_err()),
        ("/properties/l/type".into(), IncompatibleReason::TypeChanged)
    );
}

#[test]
fn plan_layer_inherits_the_type_when_it_only_sets_enum() {
    let p = project(json!({"properties": {"lane": {"type": "string", "enum": ["a", "b", "c"]}}}));
    let pl = plan(json!({"properties": {"lane": {"enum": ["b", "c", "d"]}}}));
    let merged = merge("extra", Some(&p), Some(&pl)).unwrap();
    assert_eq!(
        merged.fields["lane"].ty,
        FieldType::Scalar(ScalarType::String)
    );
    assert_eq!(
        merged.fields["lane"].enum_values,
        Some(vec![json!("b"), json!("c")])
    );
}

#[test]
fn a_plan_only_field_without_type_is_refused() {
    let p = project(json!({"properties": {}}));
    let pl = plan(json!({"properties": {"ghost": {"enum": ["x"]}}}));
    assert_eq!(
        single(merge("extra", Some(&p), Some(&pl)).unwrap_err()),
        ("/properties/ghost".into(), IncompatibleReason::MissingType)
    );
}

#[test]
fn enum_from_one_layer_is_used_as_is() {
    let p = project(json!({"properties": {"a": {"type": "string"}}}));
    let pl = plan(json!({"properties": {"a": {"enum": ["x"]}}}));
    let merged = merge("extra", Some(&p), Some(&pl)).unwrap();
    assert_eq!(merged.fields["a"].enum_values, Some(vec![json!("x")]));
}

#[test]
fn enum_intersection_must_not_be_empty() {
    let p = project(json!({"properties": {"a": {"type": "string", "enum": ["x"]}}}));
    let pl = plan(json!({"properties": {"a": {"enum": ["y"]}}}));
    assert_eq!(
        single(merge("extra", Some(&p), Some(&pl)).unwrap_err()),
        ("/properties/a/enum".into(), IncompatibleReason::EmptyEnum)
    );
}

#[test]
fn plan_enum_values_are_checked_against_the_inherited_type() {
    let p = project(json!({"properties": {"n": {"type": "integer"}}}));
    let pl = plan(json!({"properties": {"n": {"enum": ["one"]}}}));
    assert_eq!(
        single(merge("extra", Some(&p), Some(&pl)).unwrap_err()),
        (
            "/properties/n/enum/0".into(),
            IncompatibleReason::BadEnumValue
        )
    );
}

#[test]
fn limits_take_the_smaller_value_and_index_is_either_layer() {
    let p = project(json!({"properties": {
        "s": {"type": "string", "maxLength": 100},
        "l": {"type": "array", "items": {"type": "string"}},
        "i": {"type": "string", "x-indexed": true}
    }}));
    let pl = plan(json!({"properties": {
        "s": {"maxLength": 50},
        "l": {"maxItems": 3},
        "i": {"x-indexed": false}
    }}));
    let merged = merge("extra", Some(&p), Some(&pl)).unwrap();
    assert_eq!(merged.fields["s"].max_length, Some(50));
    assert_eq!(merged.fields["l"].max_items, Some(3));
    assert!(merged.fields["i"].indexed);
}

#[test]
fn required_is_the_union_and_must_name_a_merged_field() {
    let p = project(
        json!({"properties": {"a": {"type": "string"}, "b": {"type": "string"}},
                           "required": ["a"]}),
    );
    let pl = plan(json!({"required": ["b"]}));
    let merged = merge("extra", Some(&p), Some(&pl)).unwrap();
    assert_eq!(merged.required.iter().collect::<Vec<_>>(), vec!["a", "b"]);

    let unknown = plan(json!({"required": ["zzz"]}));
    assert_eq!(
        single(merge("extra", Some(&p), Some(&unknown)).unwrap_err()),
        ("/required".into(), IncompatibleReason::RequiredUnknown)
    );
}

#[test]
fn layers_may_not_give_one_field_different_roles() {
    let p = project(json!({"properties": {"a": {"type": "string", "x-role": "summary"}}}));
    let same = plan(json!({"properties": {"a": {"x-role": "summary"}}}));
    assert!(merge("extra", Some(&p), Some(&same)).is_ok());
    let other = plan(json!({"properties": {"a": {"x-role": "source"}}}));
    assert_eq!(
        single(merge("extra", Some(&p), Some(&other)).unwrap_err()),
        (
            "/properties/a/x-role".into(),
            IncompatibleReason::RoleConflict
        )
    );
}

#[test]
fn a_role_is_used_once_after_merging() {
    let p = project(json!({"properties": {"a": {"type": "string", "x-role": "prompt"}}}));
    let pl = plan(json!({"properties": {"b": {"type": "string", "x-role": "prompt"}}}));
    assert_eq!(
        single(merge("extra", Some(&p), Some(&pl)).unwrap_err()),
        (
            "/properties/b/x-role".into(),
            IncompatibleReason::DuplicateRole(Role::Prompt)
        )
    );
}

#[test]
fn a_plan_role_must_fit_the_inherited_type() {
    let p = project(json!({"properties": {"n": {"type": "integer"}}}));
    let pl = plan(json!({"properties": {"n": {"x-role": "model"}}}));
    assert_eq!(
        single(merge("extra", Some(&p), Some(&pl)).unwrap_err()).1,
        IncompatibleReason::RoleTypeMismatch {
            role: Role::Model,
            expected: FieldType::Scalar(ScalarType::String)
        }
    );
}

#[test]
fn a_role_is_used_once_across_the_schemas_of_a_type() {
    let a = merge(
        "first",
        Some(&project(
            json!({"properties": {"p": {"type": "string", "x-role": "prompt"}}}),
        )),
        None,
    )
    .unwrap();
    let b = merge(
        "second",
        Some(&project(
            json!({"properties": {"q": {"type": "string", "x-role": "prompt"}}}),
        )),
        None,
    )
    .unwrap();
    let c = merge(
        "third",
        Some(&project(
            json!({"properties": {"m": {"type": "string", "x-role": "model"}}}),
        )),
        None,
    )
    .unwrap();
    assert!(check_type_roles(&[&a, &c]).is_ok());
    assert_eq!(
        single(check_type_roles(&[&a, &b, &c]).unwrap_err()),
        (
            "/second/properties/q/x-role".into(),
            IncompatibleReason::DuplicateRole(Role::Prompt)
        )
    );
}

#[test]
fn plan_enum_values_are_type_checked_before_intersecting() {
    let p = project(json!({"properties": {"lane": {"type": "string", "enum": ["a", "b"]}}}));
    let pl = plan(json!({"properties": {"lane": {"enum": ["a", 5]}}}));
    assert_eq!(
        single(merge("extra", Some(&p), Some(&pl)).unwrap_err()),
        (
            "/properties/lane/enum/1".into(),
            IncompatibleReason::BadEnumValue
        )
    );
}

#[test]
fn a_project_field_without_a_type_is_refused_not_dropped() {
    let mut p = project(json!({"properties": {"a": {"type": "string"}}, "required": ["a"]}));
    p.properties.get_mut("a").unwrap().ty = None;
    assert_eq!(
        single(merge("extra", Some(&p), None).unwrap_err()),
        ("/properties/a".into(), IncompatibleReason::MissingType)
    );
}

#[test]
fn item_options_intersect_and_a_format_comes_from_either_layer() {
    let p = project(json!({"properties": {
        "tags": {"type": "array", "items": {"type": "string", "enum": ["a", "b", "c"]}},
        "open": {"type": "array", "items": {"type": "string"}},
        "days": {"type": "array", "items": {"type": "string"}},
        "due": {"type": "string", "format": "date"},
        "at": {"type": "string"}
    }}));
    let q = plan(json!({"properties": {
        "tags": {"items": {"enum": ["c", "a", "z"]}},
        "open": {"items": {"enum": ["x"]}},
        "days": {"items": {"format": "date"}},
        "due": {"format": "date", "x-indexed": true},
        "at": {"format": "date-time"}
    }}));
    let merged = merge("extra", Some(&p), Some(&q)).unwrap();
    let field = |name: &str| &merged.fields[name];
    assert_eq!(
        field("tags").items.enum_values,
        Some(vec![json!("a"), json!("c")])
    );
    assert_eq!(field("open").items.enum_values, Some(vec![json!("x")]));
    assert_eq!(field("days").items.format, Some(Format::Date));
    assert_eq!(field("due").format, Some(Format::Date));
    assert_eq!(field("at").format, Some(Format::DateTime));
}

#[test]
fn layers_that_disagree_on_items_or_format_do_not_merge() {
    use IncompatibleReason as R;
    let p = project(json!({"properties": {
        "tags": {"type": "array", "items": {"type": "string", "enum": ["a"]}},
        "days": {"type": "array", "items": {"type": "string", "format": "date"}},
        "due": {"type": "string", "format": "date"},
        "pick": {"type": "string", "enum": ["2026-12-31", "soon"]},
        "text": {"type": "string"},
        "short": {"type": "string", "maxLength": 40},
        "days_open": {"type": "string", "enum": ["2026-12-31"]},
        "n": {"type": "integer"}
    }}));
    for (field, layer, path, reason) in [
        (
            "short",
            json!({"format": "date"}),
            "maxLength",
            R::KeywordNotForType("maxLength".into()),
        ),
        (
            "days_open",
            json!({"format": "date", "enum": ["2026-12-31", "soon"]}),
            "enum/1",
            R::BadEnumValue,
        ),
        (
            "tags",
            json!({"items": {"enum": ["b"]}}),
            "items/enum",
            R::EmptyEnum,
        ),
        (
            "tags",
            json!({"items": {"enum": [1]}}),
            "items/enum/0",
            R::BadEnumValue,
        ),
        (
            "tags",
            json!({"enum": ["a"]}),
            "enum",
            R::KeywordNotForType("enum".into()),
        ),
        (
            "days",
            json!({"items": {"format": "date-time"}}),
            "items/format",
            R::FormatConflict,
        ),
        (
            "days",
            json!({"items": {"enum": ["soon"]}}),
            "items/enum/0",
            R::BadEnumValue,
        ),
        (
            "due",
            json!({"format": "date-time"}),
            "format",
            R::FormatConflict,
        ),
        ("pick", json!({"format": "date"}), "enum/1", R::BadEnumValue),
        (
            "text",
            json!({"items": {"enum": ["a"]}}),
            "items",
            R::KeywordNotForType("items".into()),
        ),
        (
            "n",
            json!({"format": "date"}),
            "format",
            R::KeywordNotForType("format".into()),
        ),
    ] {
        let q = plan(json!({"properties": {field: layer}}));
        assert_eq!(
            single(merge("extra", Some(&p), Some(&q)).unwrap_err()),
            (format!("/properties/{field}/{path}"), reason),
            "{layer}"
        );
    }
}

#[test]
fn clashes_come_in_path_order() {
    let p = project(json!({"properties": {"a": {"type": "integer"}}}));
    let pl = plan(json!({"properties": {"a": {"maxLength": 3, "enum": []}}}));
    let paths: Vec<String> = reasons(merge("extra", Some(&p), Some(&pl)).unwrap_err())
        .into_iter()
        .map(|(_, path, _)| path)
        .collect();
    assert_eq!(paths, ["/properties/a/enum", "/properties/a/maxLength"]);
}
