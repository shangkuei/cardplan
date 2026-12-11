use cardplan_core::error::{Error, FieldReason};
use cardplan_core::schema::{DataSchema, FieldType, Layer, ScalarType, SchemaDef, merge};
use serde_json::{Value, json};

fn schema() -> DataSchema {
    let def = SchemaDef::parse(
        &json!({"properties": {
            "model": {"type": "string", "maxLength": 5},
            "effort": {"type": "string", "enum": ["low", "high"]},
            "count": {"type": "integer", "enum": [1, 2]},
            "ratio": {"type": "number"},
            "done": {"type": "boolean"},
            "asks": {"type": "array", "items": {"type": "string"}, "maxItems": 2}
        }, "required": ["model"]}),
        Layer::Project,
        &[],
    )
    .unwrap();
    merge("extra", Some(&def), None).unwrap()
}

fn errors(result: Result<(), Error>) -> Vec<(String, FieldReason)> {
    match result.unwrap_err() {
        Error::FieldInvalid(errors) => errors.into_iter().map(|e| (e.path, e.reason)).collect(),
        other => panic!("expected field_invalid, got {other:?}"),
    }
}

#[test]
fn accepts_a_valid_value() {
    let value = json!({"model": "opus", "effort": "high", "count": 2, "ratio": 0.5,
                       "done": true, "asks": ["a", "b"]});
    assert!(schema().validate_request(&value, "/fields/extra").is_ok());
}

#[test]
fn null_and_empty_object_clear_the_schema() {
    assert!(
        schema()
            .validate_request(&Value::Null, "/fields/extra")
            .is_ok()
    );
    assert!(
        schema()
            .validate_request(&json!({}), "/fields/extra")
            .is_ok()
    );
}

#[test]
fn reports_each_error_with_its_json_path() {
    let value = json!({"model": "too long", "effort": "mid", "count": 1.5, "ratio": "x",
                       "done": 1, "asks": ["a", 2, "c"], "extra": 1});
    let got = errors(schema().validate_request(&value, "/fields/extra"));
    let expect = [
        (
            "/fields/extra/asks/1",
            FieldReason::WrongType {
                expected: FieldType::Scalar(ScalarType::String),
            },
        ),
        ("/fields/extra/asks", FieldReason::TooManyItems { max: 2 }),
        (
            "/fields/extra/count",
            FieldReason::WrongType {
                expected: FieldType::Scalar(ScalarType::Integer),
            },
        ),
        (
            "/fields/extra/done",
            FieldReason::WrongType {
                expected: FieldType::Scalar(ScalarType::Boolean),
            },
        ),
        ("/fields/extra/effort", FieldReason::NotInEnum),
        ("/fields/extra/extra", FieldReason::Unknown),
        ("/fields/extra/model", FieldReason::TooLong { max: 5 }),
        (
            "/fields/extra/ratio",
            FieldReason::WrongType {
                expected: FieldType::Scalar(ScalarType::Number),
            },
        ),
    ];
    assert_eq!(got.len(), expect.len(), "{got:?}");
    for (path, reason) in expect {
        assert!(
            got.contains(&(path.into(), reason.clone())),
            "{path} {reason:?}: {got:?}"
        );
    }
}

#[test]
fn a_request_may_not_carry_a_version() {
    let got = errors(schema().validate_request(&json!({"model": "a", "_v": 3}), "/fields/extra"));
    assert_eq!(
        got,
        vec![("/fields/extra/_v".into(), FieldReason::VersionNotWritable)]
    );
}

#[test]
fn a_stored_value_keeps_its_version() {
    assert!(
        schema()
            .validate_value(Some(&json!({"model": "a", "_v": 3})), "/fields/extra")
            .is_ok()
    );
}

#[test]
fn missing_required_fields_are_reported() {
    let got = errors(schema().validate_request(&json!({"effort": "low"}), "/fields/extra"));
    assert_eq!(
        got,
        vec![("/fields/extra/model".into(), FieldReason::Required)]
    );
}

#[test]
fn null_means_no_value() {
    let got = errors(
        schema().validate_request(&json!({"model": null, "effort": "low"}), "/fields/extra"),
    );
    assert_eq!(
        got,
        vec![("/fields/extra/model".into(), FieldReason::Required)]
    );
}

#[test]
fn an_absent_schema_fails_only_when_it_has_required_fields() {
    let got = errors(schema().validate_value(None, "/fields/extra"));
    assert_eq!(
        got,
        vec![("/fields/extra/model".into(), FieldReason::Required)]
    );

    let optional = merge(
        "loose",
        Some(
            &SchemaDef::parse(
                &json!({"properties": {"a": {"type": "string"}}}),
                Layer::Project,
                &[],
            )
            .unwrap(),
        ),
        None,
    )
    .unwrap();
    assert!(optional.validate_value(None, "/fields/loose").is_ok());
}

#[test]
fn a_value_must_be_an_object() {
    let got = errors(schema().validate_request(&json!(["model"]), "/fields/extra"));
    assert_eq!(
        got,
        vec![("/fields/extra".into(), FieldReason::NotAnObject)]
    );
}

#[test]
fn max_length_counts_characters_not_bytes() {
    assert!(
        schema()
            .validate_request(&json!({"model": "繁體中文字"}), "/fields/extra")
            .is_ok()
    );
}

#[test]
fn integers_written_as_whole_floats_are_integers_and_match_enum() {
    assert!(
        schema()
            .validate_request(&json!({"model": "a", "count": 2.0}), "/fields/extra")
            .is_ok()
    );
}

#[test]
fn a_request_holding_only_a_version_is_refused() {
    let got = errors(schema().validate_request(&json!({"_v": 1}), "/fields/extra"));
    assert!(
        got.contains(&("/fields/extra/_v".into(), FieldReason::VersionNotWritable)),
        "{got:?}"
    );
}

#[test]
fn large_integers_are_compared_exactly() {
    let def = SchemaDef::parse(
        &json!({"properties": {"n": {"type": "integer", "enum": [9007199254740993u64]}}}),
        Layer::Project,
        &[],
    )
    .unwrap();
    let s = merge("extra", Some(&def), None).unwrap();
    assert!(
        s.validate_request(&json!({"n": 9007199254740993u64}), "/f")
            .is_ok()
    );
    assert_eq!(
        errors(s.validate_request(&json!({"n": 9007199254740992u64}), "/f")),
        vec![("/f/n".into(), FieldReason::NotInEnum)]
    );
}

#[test]
fn whole_floats_outside_the_integer_range_are_not_integers() {
    let def = SchemaDef::parse(
        &json!({"properties": {"n": {"type": "integer"}}}),
        Layer::Project,
        &[],
    )
    .unwrap();
    let s = merge("extra", Some(&def), None).unwrap();
    assert_eq!(
        errors(s.validate_request(&json!({"n": 1e300}), "/f")),
        vec![(
            "/f/n".into(),
            FieldReason::WrongType {
                expected: FieldType::Scalar(ScalarType::Integer)
            }
        )]
    );
}

#[test]
fn a_whole_float_is_compared_exactly_with_a_large_integer() {
    let def = SchemaDef::parse(
        &json!({"properties": {"n": {"type": "integer", "enum": [9007199254740993u64]}}}),
        Layer::Project,
        &[],
    )
    .unwrap();
    let s = merge("extra", Some(&def), None).unwrap();
    assert_eq!(
        errors(s.validate_request(&json!({"n": 9007199254740992.0}), "/f")),
        vec![("/f/n".into(), FieldReason::NotInEnum)]
    );
}

#[test]
fn an_object_of_only_nulls_clears_like_an_empty_object() {
    assert!(
        schema()
            .validate_request(&json!({"model": null, "effort": null}), "/fields/extra")
            .is_ok()
    );
}

#[test]
fn a_null_clear_still_refuses_unknown_keys_and_versions() {
    let got =
        errors(schema().validate_request(&json!({"modle": null, "_v": null}), "/fields/extra"));
    assert_eq!(
        got,
        vec![
            ("/fields/extra/_v".into(), FieldReason::VersionNotWritable),
            ("/fields/extra/modle".into(), FieldReason::Unknown),
        ]
    );
}
