use cardplan_core::error::{Error, IncompatibleReason};
use cardplan_core::module::{Preamble, TypeConfig};
use serde_json::json;

fn reasons(err: Error) -> Vec<(String, IncompatibleReason)> {
    match err {
        Error::SchemaIncompatible(list) => list.into_iter().map(|i| (i.path, i.reason)).collect(),
        other => panic!("expected schema_incompatible, got {other:?}"),
    }
}

#[test]
fn parses_every_setting() {
    let config = TypeConfig::parse(
        &json!({"types": {
            "code": {"schemas": ["invoice"], "preamble": "preamble",
                     "behaviours": ["pr_on_review"], "finish_targets": ["decide"]},
            "op": {"schemas": [], "preamble": "op_preamble", "behaviours": [],
                   "finish_targets": []},
            "decide": {"schemas": [], "preamble": null, "behaviours": ["decision_on_done"]}
        }}),
        &[],
    )
    .unwrap();

    let code = config.get("code").unwrap();
    assert_eq!(code.schemas, ["invoice"]);
    assert_eq!(code.preamble, Some(Preamble::Preamble));
    assert_eq!(code.behaviours, ["pr_on_review"]);
    assert_eq!(
        code.finish_targets.as_deref(),
        Some(&["decide".to_owned()][..])
    );

    let op = config.get("op").unwrap();
    assert_eq!(op.preamble, Some(Preamble::OpPreamble));
    assert_eq!(op.finish_targets.as_deref(), Some(&[][..]));

    let decide = config.get("decide").unwrap();
    assert_eq!(decide.preamble, None);
    assert_eq!(decide.finish_targets, None, "unset means unrestricted");
    assert_eq!(
        config.iter().map(|(name, _)| name).collect::<Vec<_>>(),
        ["code", "decide", "op"]
    );
}

#[test]
fn optional_keys_default_to_empty() {
    let config = TypeConfig::parse(&json!({"types": {"task": {}}}), &[]).unwrap();
    let task = config.get("task").unwrap();
    assert!(task.schemas.is_empty());
    assert!(task.behaviours.is_empty());
    assert_eq!(task.preamble, None);
    assert_eq!(task.finish_targets, None);
}

#[test]
fn refuses_unknown_preamble() {
    let err =
        TypeConfig::parse(&json!({"types": {"code": {"preamble": "other"}}}), &[]).unwrap_err();
    assert_eq!(
        reasons(err),
        [(
            "/types/code/preamble".to_owned(),
            IncompatibleReason::Malformed
        )]
    );
}

#[test]
fn refuses_unknown_keys() {
    let err =
        TypeConfig::parse(&json!({"types": {"code": {"colour": "red"}}, "x": 1}), &[]).unwrap_err();
    assert_eq!(
        reasons(err),
        [
            (
                "/types/code/colour".to_owned(),
                IncompatibleReason::UnsupportedKeyword("colour".into())
            ),
            (
                "/x".to_owned(),
                IncompatibleReason::UnsupportedKeyword("x".into())
            ),
        ]
    );
}

#[test]
fn refuses_bad_type_names_and_shapes() {
    let err = TypeConfig::parse(
        &json!({"types": {"Code": {}, "ok": {"schemas": "invoice", "behaviours": [1]}}}),
        &[],
    )
    .unwrap_err();
    assert_eq!(
        reasons(err),
        [
            ("/types/Code".to_owned(), IncompatibleReason::BadName),
            (
                "/types/ok/behaviours/0".to_owned(),
                IncompatibleReason::Malformed
            ),
            (
                "/types/ok/schemas".to_owned(),
                IncompatibleReason::Malformed
            ),
        ]
    );
    assert!(TypeConfig::parse(&json!([]), &[]).is_err());
    assert!(TypeConfig::parse(&json!({}), &[]).is_err());
}

#[test]
fn refuses_duplicates_in_lists() {
    let err = TypeConfig::parse(
        &json!({"types": {"code": {"behaviours": ["pr_on_review", "pr_on_review"]}}}),
        &[],
    )
    .unwrap_err();
    assert_eq!(
        reasons(err),
        [(
            "/types/code/behaviours/1".to_owned(),
            IncompatibleReason::Malformed
        )]
    );
}

#[test]
fn finish_targets_must_name_a_known_type() {
    let err = TypeConfig::parse(
        &json!({"types": {"code": {"finish_targets": ["decide", "nope"]}, "decide": {}}}),
        &[],
    )
    .unwrap_err();
    assert_eq!(
        reasons(err),
        [(
            "/types/code/finish_targets/1".to_owned(),
            IncompatibleReason::UnknownType("nope".into())
        )]
    );
    // A plan layer may point at the project layer's types, not redefine them.
    let err = TypeConfig::parse(&json!({"types": {"decide": {}}}), &["decide"]).unwrap_err();
    assert_eq!(
        reasons(err),
        [("/types/decide".to_owned(), IncompatibleReason::TypeExists)]
    );
    TypeConfig::parse(
        &json!({"types": {"extra": {"finish_targets": ["decide"]}}}),
        &["decide"],
    )
    .unwrap();
}

#[test]
fn null_finish_targets_means_unrestricted() {
    let config =
        TypeConfig::parse(&json!({"types": {"code": {"finish_targets": null}}}), &[]).unwrap();
    assert_eq!(config.get("code").unwrap().finish_targets, None);
}

#[test]
fn finish_targets_may_name_a_type_with_its_own_error() {
    let err = TypeConfig::parse(
        &json!({"types": {"a": {"preamble": "bad"}, "b": {"finish_targets": ["a"]}}}),
        &[],
    )
    .unwrap_err();
    assert_eq!(
        reasons(err),
        [(
            "/types/a/preamble".to_owned(),
            IncompatibleReason::Malformed
        )]
    );
}
