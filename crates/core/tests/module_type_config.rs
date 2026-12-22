use cardplan_core::error::{Error, IncompatibleReason};
use cardplan_core::module::{
    CardModule, FinishLink, HandledBy, Preamble, Registry, TypeConfig, TypeUse,
};
use serde_json::{Value, json};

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
            "code": {"schemas": ["invoice"], "modules": ["cycle"], "preamble": "preamble",
                     "handled_by": "session", "finish_targets": ["decide"]},
            "op": {"schemas": [], "preamble": "op_preamble", "handled_by": "owner",
                   "finish_targets": []},
            "decide": {"schemas": [], "preamble": null, "handled_by": null}
        }}),
        &[],
    )
    .unwrap();

    let code = config.get("code").unwrap();
    assert_eq!(code.schemas, ["invoice"]);
    assert_eq!(code.modules, ["cycle"]);
    assert_eq!(code.field_keys(), ["invoice", "cycle"]);
    assert_eq!(code.preamble, Some(Preamble::Preamble));
    assert_eq!(code.handled_by, HandledBy::Session);
    assert_eq!(
        code.finish_targets.as_deref(),
        Some(&["decide".to_owned()][..])
    );

    let op = config.get("op").unwrap();
    assert_eq!(op.preamble, Some(Preamble::OpPreamble));
    assert_eq!(op.handled_by, HandledBy::Owner);
    assert_eq!(op.finish_targets.as_deref(), Some(&[][..]));

    let decide = config.get("decide").unwrap();
    assert_eq!(decide.preamble, None);
    assert_eq!(decide.handled_by, HandledBy::Owner, "unset means the owner");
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
    assert!(task.modules.is_empty());
    assert_eq!(task.handled_by, HandledBy::Owner);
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
        &json!({"types": {"Code": {}, "ok": {"schemas": "invoice", "handled_by": "both"}}}),
        &[],
    )
    .unwrap_err();
    assert_eq!(
        reasons(err),
        [
            ("/types/Code".to_owned(), IncompatibleReason::BadName),
            (
                "/types/ok/handled_by".to_owned(),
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
        &json!({"types": {"code": {"schemas": ["invoice", "invoice"]}}}),
        &[],
    )
    .unwrap_err();
    assert_eq!(
        reasons(err),
        [(
            "/types/code/schemas/1".to_owned(),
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

#[test]
fn plan_layer_adds_types_to_the_project_layer() {
    let project = TypeConfig::parse(
        &json!({"types": {"code": {"schemas": ["invoice"]}, "decide": {}}}),
        &[],
    )
    .unwrap();
    let plan = TypeConfig::parse(
        &json!({"types": {"probe": {"finish_targets": ["decide"]}}}),
        &project.type_names(),
    )
    .unwrap();

    let effective = project.with_plan("demo", &plan).unwrap();

    assert_eq!(
        effective.iter().map(|(name, _)| name).collect::<Vec<_>>(),
        ["code", "decide", "probe"]
    );
    assert_eq!(effective.get("code"), project.get("code"));
    assert_eq!(effective.get("probe"), plan.get("probe"));
}

#[test]
fn an_empty_plan_layer_leaves_the_project_types() {
    let project = TypeConfig::parse(&json!({"types": {"code": {}}}), &[]).unwrap();
    assert_eq!(
        project.with_plan("demo", &TypeConfig::default()).unwrap(),
        project
    );
}

#[test]
fn layering_refuses_a_type_both_layers_define() {
    // The project layer added a type a plan layer already defines.
    let project = TypeConfig::parse(&json!({"types": {"code": {}, "probe": {}}}), &[]).unwrap();
    let plan = TypeConfig::parse(&json!({"types": {"probe": {}}}), &[]).unwrap();

    let Error::SchemaIncompatible(list) = project.with_plan("demo", &plan).unwrap_err() else {
        panic!("expected schema_incompatible");
    };
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].plan.as_deref(), Some("demo"));
    assert_eq!(list[0].path, "/types/probe");
    assert_eq!(list[0].reason, IncompatibleReason::TypeExists);
}

#[test]
fn schema_names_must_name_a_defined_data_schema() {
    let config = TypeConfig::parse(
        &json!({"types": {
            "code": {"schemas": ["invoice", "extra"]},
            "op": {"schemas": ["missing"]}
        }}),
        &[],
    )
    .unwrap();

    config
        .check_schemas(None, &["extra", "invoice", "missing"], &[])
        .unwrap();
    let err = config.check_schemas(None, &["invoice"], &[]).unwrap_err();
    assert_eq!(
        reasons(err),
        [
            (
                "/types/code/schemas/1".to_owned(),
                IncompatibleReason::UnknownSchema("extra".into())
            ),
            (
                "/types/op/schemas/0".to_owned(),
                IncompatibleReason::UnknownSchema("missing".into())
            ),
        ]
    );
}

#[test]
fn schema_names_follow_the_name_rule_and_refuse_reserved_names() {
    let config = TypeConfig::parse(
        &json!({"types": {"code": {"schemas": ["Bad", "workflow", "title", "ext", "ok"]}}}),
        &[],
    )
    .unwrap();

    // A name outside the rule or reserved is refused even if listed as defined.
    let err = config
        .check_schemas(None, &["Bad", "workflow", "title", "ext", "ok"], &["ext"])
        .unwrap_err();
    assert_eq!(
        reasons(err),
        [
            (
                "/types/code/schemas/0".to_owned(),
                IncompatibleReason::BadName
            ),
            (
                "/types/code/schemas/1".to_owned(),
                IncompatibleReason::ReservedName
            ),
            (
                "/types/code/schemas/2".to_owned(),
                IncompatibleReason::ReservedName
            ),
            (
                "/types/code/schemas/3".to_owned(),
                IncompatibleReason::ReservedName
            ),
        ]
    );
}

#[test]
fn layering_refuses_plan_finish_targets_the_project_no_longer_has() {
    let project = TypeConfig::parse(&json!({"types": {"code": {}, "decide": {}}}), &[]).unwrap();
    let plan = TypeConfig::parse(
        &json!({"types": {"probe": {"finish_targets": ["code", "decide"]}}}),
        &project.type_names(),
    )
    .unwrap();
    // The project layer later dropped `decide`.
    let project = TypeConfig::parse(&json!({"types": {"code": {}}}), &[]).unwrap();

    let Error::SchemaIncompatible(list) = project.with_plan("demo", &plan).unwrap_err() else {
        panic!("expected schema_incompatible");
    };
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].plan.as_deref(), Some("demo"));
    assert_eq!(list[0].path, "/types/probe/finish_targets/1");
    assert_eq!(
        list[0].reason,
        IncompatibleReason::UnknownType("decide".into())
    );
}

#[test]
fn schema_issues_of_a_plan_layer_name_the_plan() {
    let plan =
        TypeConfig::parse(&json!({"types": {"probe": {"schemas": ["y"]}}}), &["code"]).unwrap();

    let Error::SchemaIncompatible(list) =
        plan.check_schemas(Some("demo"), &["x"], &[]).unwrap_err()
    else {
        panic!("expected schema_incompatible");
    };
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].plan.as_deref(), Some("demo"));
    assert_eq!(list[0].path, "/types/probe/schemas/0");
    assert_eq!(
        list[0].reason,
        IncompatibleReason::UnknownSchema("y".into())
    );
}

#[test]
fn layering_reports_every_issue_in_path_order_naming_the_plan() {
    let project = TypeConfig::parse(&json!({"types": {"code": {}, "probe": {}}}), &[]).unwrap();
    let targets: Vec<String> = (0..11).map(|i| format!("t{i}")).collect();
    // The plan layer was parsed while the project still had these types.
    let mut earlier: Vec<&str> = targets.iter().map(String::as_str).collect();
    earlier.extend(["code", "gone"]);
    let plan = TypeConfig::parse(
        &json!({"types": {
            "probe": {"finish_targets": ["gone"]},
            "extra": {"finish_targets": targets},
        }}),
        &earlier,
    )
    .unwrap();

    let Error::SchemaIncompatible(list) = project.with_plan("demo", &plan).unwrap_err() else {
        panic!("expected schema_incompatible");
    };
    assert!(list.iter().all(|i| i.plan.as_deref() == Some("demo")));
    let paths: Vec<&str> = list.iter().map(|i| i.path.as_str()).collect();
    let mut expected: Vec<String> = (0..11)
        .map(|i| format!("/types/extra/finish_targets/{i}"))
        .collect();
    // The refused `probe` gets no finish target issue of its own.
    expected.push("/types/probe".to_owned());
    assert_eq!(paths, expected);
}

#[test]
fn plan_types_may_point_finish_links_at_each_other() {
    let project = TypeConfig::parse(&json!({"types": {"code": {}}}), &[]).unwrap();
    let plan = TypeConfig::parse(
        &json!({"types": {"probe": {"finish_targets": ["check", "code"]}, "check": {}}}),
        &project.type_names(),
    )
    .unwrap();
    let effective = project.with_plan("demo", &plan).unwrap();
    assert_eq!(effective.type_names(), ["check", "code", "probe"]);
}

#[test]
fn schema_issues_of_the_project_layer_name_no_plan() {
    let config = TypeConfig::parse(&json!({"types": {"code": {"schemas": ["y"]}}}), &[]).unwrap();
    let Error::SchemaIncompatible(list) = config.check_schemas(None, &[], &[]).unwrap_err() else {
        panic!("expected schema_incompatible");
    };
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].plan, None);
}

fn config(json: serde_json::Value) -> TypeConfig {
    TypeConfig::parse(&json, &[]).unwrap()
}

fn all_conform(_: &str, _: &str) -> Vec<String> {
    vec![]
}

#[test]
fn types_without_cards_change_freely() {
    let old = config(json!({"types": {
        "code": {"schemas": ["a"], "handled_by": "session", "finish_targets": ["decide"]},
        "decide": {}
    }}));
    let new = config(json!({"types": {"other": {"schemas": ["b"]}}}));
    let used = TypeUse::default();
    assert_eq!(old.check_change(&new, None, &used, &all_conform), Ok(()));
}

#[test]
fn types_with_cards_keep_their_rules() {
    let old = config(json!({"types": {
        "code": {"schemas": ["a", "b"], "handled_by": "session", "preamble": "preamble"},
        "op": {},
        "gone": {}
    }}));
    let new = config(json!({"types": {
        "code": {"schemas": ["a", "c", "d"], "handled_by": "owner", "preamble": "op_preamble"},
        "op": {"schemas": ["c"]}
    }}));
    let used = TypeUse {
        in_use: vec!["code".into(), "op".into(), "gone".into()],
        finish_links: vec![],
    };
    let err = old
        .check_change(&new, Some("7"), &used, &|t, s| match (t, s) {
            ("code", "d") => vec!["C1".into()],
            _ => vec![],
        })
        .unwrap_err();
    assert_eq!(
        reasons(err.clone()),
        [
            (
                "/types/code/schemas".to_owned(),
                IncompatibleReason::SchemaRemoved("b".into())
            ),
            (
                "/types/code/schemas/2".to_owned(),
                IncompatibleReason::CardsDoNotConform(vec!["C1".into()])
            ),
            ("/types/gone".to_owned(), IncompatibleReason::TypeInUse),
        ]
    );
    let Error::SchemaIncompatible(list) = err else {
        unreachable!()
    };
    assert!(list.iter().all(|i| i.plan.as_deref() == Some("7")));
}

#[test]
fn finish_targets_tighten_only_when_links_conform() {
    let old = config(
        json!({"types": {"code": {}, "op": {"finish_targets": ["decide", "code"]},
                                      "decide": {}}}),
    );
    let used = TypeUse {
        in_use: vec!["code".into(), "op".into(), "decide".into()],
        finish_links: vec![
            FinishLink {
                from: "C1".into(),
                from_type: "code".into(),
                to_type: "decide".into(),
            },
            FinishLink {
                from: "C2".into(),
                from_type: "code".into(),
                to_type: "op".into(),
            },
            FinishLink {
                from: "O1".into(),
                from_type: "op".into(),
                to_type: "decide".into(),
            },
        ],
    };
    // Loosening, or tightening to what the links already use, passes.
    let fits = config(
        json!({"types": {"code": {"finish_targets": ["decide", "op"]},
                                       "op": {}, "decide": {}}}),
    );
    assert_eq!(old.check_change(&fits, None, &used, &all_conform), Ok(()));
    let tight = config(json!({"types": {"code": {"finish_targets": ["decide"]},
                                        "op": {"finish_targets": []}, "decide": {}}}));
    assert_eq!(
        reasons(
            old.check_change(&tight, None, &used, &all_conform)
                .unwrap_err()
        ),
        [
            (
                "/types/code/finish_targets".to_owned(),
                IncompatibleReason::LinksDoNotConform(vec!["C2".into()])
            ),
            (
                "/types/op/finish_targets".to_owned(),
                IncompatibleReason::LinksDoNotConform(vec!["O1".into()])
            ),
        ]
    );
}

#[test]
fn a_type_with_cards_missing_from_the_settings_counts_as_empty() {
    let old = config(json!({"types": {}}));
    let new = config(
        json!({"types": {"legacy": {"schemas": ["strict"], "finish_targets": ["op"]}, "op": {}}}),
    );
    let used = TypeUse {
        in_use: vec!["legacy".into()],
        finish_links: vec![FinishLink {
            from: "L1".into(),
            from_type: "legacy".into(),
            to_type: "code".into(),
        }],
    };
    assert_eq!(
        reasons(
            old.check_change(&new, None, &used, &|_, s| match s {
                "strict" => vec!["L1".into()],
                _ => vec![],
            })
            .unwrap_err()
        ),
        [
            (
                "/types/legacy/finish_targets".to_owned(),
                IncompatibleReason::LinksDoNotConform(vec!["L1".into()])
            ),
            (
                "/types/legacy/schemas/0".to_owned(),
                IncompatibleReason::CardsDoNotConform(vec!["L1".into()])
            ),
        ]
    );
}

#[test]
fn loosening_ignores_links_that_already_missed() {
    let old =
        config(json!({"types": {"code": {"finish_targets": ["decide"]}, "decide": {}, "op": {}}}));
    let new = config(
        json!({"types": {"code": {"finish_targets": ["decide", "op"]}, "decide": {}, "op": {}}}),
    );
    let used = TypeUse {
        in_use: vec!["code".into()],
        finish_links: vec![FinishLink {
            from: "C1".into(),
            from_type: "code".into(),
            to_type: String::new(),
        }],
    };
    assert_eq!(old.check_change(&new, None, &used, &all_conform), Ok(()));
}

/// A plugin with nothing but its name.
struct Loud;

impl CardModule for Loud {
    fn name(&self) -> &'static str {
        "loud"
    }
}

#[test]
fn modules_must_be_registered_plugins() {
    let registry = Registry::new(vec![Box::new(Loud)], &[]).unwrap();
    let ok = json!({"types": {
        "a": {"modules": ["loud"]},
        "b": {},
    }});
    config(ok).check_modules(None, &registry).unwrap();

    let bad = config(json!({"types": {
        "a": {"modules": ["loud", "quiet"]},
        "b": {"modules": ["workflow"]},
    }}));
    let err = bad.check_modules(Some("7"), &registry).unwrap_err();
    let unknown = |m: &str| IncompatibleReason::UnknownModule(m.into());
    assert_eq!(
        reasons(err.clone()),
        [
            ("/types/a/modules/1".to_owned(), unknown("quiet")),
            // A built-in module is always there and is not listed.
            ("/types/b/modules/0".to_owned(), unknown("workflow")),
        ]
    );
    let Error::SchemaIncompatible(list) = err else {
        unreachable!()
    };
    assert!(list.iter().all(|i| i.plan.as_deref() == Some("7")));
}

/// A plugin that requires `loud` and a built-in module.
struct Echo;

impl CardModule for Echo {
    fn name(&self) -> &'static str {
        "echo"
    }
    fn requires(&self) -> &'static [&'static str] {
        &["workflow", "loud"]
    }
}

#[test]
fn a_type_lists_what_its_plugins_require() {
    let registry = Registry::new(vec![Box::new(Echo), Box::new(Loud)], &[]).unwrap();
    let ok = json!({"types": {"a": {"modules": ["echo", "loud"]}, "b": {"modules": ["loud"]}}});
    config(ok).check_modules(None, &registry).unwrap();
    let bad = config(json!({"types": {"a": {"modules": ["echo"]}}}));
    assert_eq!(
        reasons(bad.check_modules(None, &registry).unwrap_err()),
        [(
            "/types/a/modules/0".to_owned(),
            IncompatibleReason::ModuleNotListed("loud".into())
        )]
    );
}

#[test]
fn modules_are_a_list_of_distinct_names() {
    for (value, path) in [
        (json!("loud"), "/types/a/modules"),
        (json!(["loud", "loud"]), "/types/a/modules/1"),
        (json!([1]), "/types/a/modules/0"),
    ] {
        let err = TypeConfig::parse(&json!({"types": {"a": {"modules": value}}}), &[]);
        assert_eq!(
            reasons(err.unwrap_err()),
            [(path.to_owned(), IncompatibleReason::Malformed)]
        );
    }
}

#[test]
fn a_type_with_cards_may_add_a_module_but_not_drop_one() {
    let with = |modules: Value| config(json!({"types": {"a": {"modules": modules}}}));
    let used = TypeUse {
        in_use: vec!["a".into()],
        finish_links: vec![],
    };
    let (none, one, two) = (with(json!([])), with(json!(["x"])), with(json!(["y", "x"])));
    none.check_change(&one, None, &used, &all_conform).unwrap();
    one.check_change(&two, None, &used, &all_conform).unwrap();
    assert_eq!(
        reasons(
            two.check_change(&one, None, &used, &all_conform)
                .unwrap_err()
        ),
        [(
            "/types/a/modules".to_owned(),
            IncompatibleReason::ModuleRemoved("y".into())
        )]
    );
    two.check_change(&none, None, &TypeUse::default(), &all_conform)
        .unwrap();
}
