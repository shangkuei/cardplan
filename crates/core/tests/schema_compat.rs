use cardplan_core::error::{Error, IncompatibleReason};
use cardplan_core::schema::{
    Layer, SchemaDef, check_compatible_change, check_initial_extension, check_plan_change,
    check_project_change,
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
fn compatible_changes_are_accepted() {
    let old = project(json!({"properties": {
        "a": {"type": "string", "enum": ["x"], "maxLength": 10},
        "b": {"type": "string", "x-indexed": true, "x-role": "summary"}
    }, "required": ["a"]}));
    let new = project(json!({"properties": {
        "a": {"type": "string", "enum": ["x", "y"], "maxLength": 10},
        "b": {"type": "string", "x-role": "source"},
        "c": {"type": "integer", "x-indexed": true}
    }, "required": ["a"]}));
    assert!(check_compatible_change(&old, &new).is_ok());
}

#[test]
fn loosening_changes_outside_the_allowed_list_are_refused() {
    let old = project(json!({"properties": {
        "e": {"type": "string", "enum": ["x"]},
        "l": {"type": "array", "items": {"type": "string"}, "maxItems": 3},
        "s": {"type": "string", "maxLength": 10, "title": "S", "description": "old"}
    }, "required": ["s"]}));
    let new = project(json!({"properties": {
        "e": {"type": "string"},
        "l": {"type": "array", "items": {"type": "string"}},
        "s": {"type": "string", "maxLength": 20, "title": "T", "description": "new"}
    }}));
    let got: Vec<_> = reasons(check_compatible_change(&old, &new).unwrap_err())
        .into_iter()
        .map(|(_, p, r)| (p, r))
        .collect();
    assert_eq!(
        got,
        vec![
            (
                "/properties/e/enum".into(),
                IncompatibleReason::ChangeNotAllowed("enum".into())
            ),
            (
                "/properties/l/maxItems".into(),
                IncompatibleReason::LimitChanged("maxItems".into())
            ),
            (
                "/properties/s/description".into(),
                IncompatibleReason::ChangeNotAllowed("description".into())
            ),
            (
                "/properties/s/maxLength".into(),
                IncompatibleReason::LimitChanged("maxLength".into())
            ),
            (
                "/properties/s/title".into(),
                IncompatibleReason::ChangeNotAllowed("title".into())
            ),
            (
                "/required/s".into(),
                IncompatibleReason::ChangeNotAllowed("required".into())
            ),
        ]
    );
}

#[test]
fn removing_or_renaming_a_field_is_incompatible() {
    let old = project(json!({"properties": {"a": {"type": "string"}}}));
    let renamed = project(json!({"properties": {"b": {"type": "string"}}}));
    assert_eq!(
        single(check_compatible_change(&old, &renamed).unwrap_err()),
        ("/properties/a".into(), IncompatibleReason::FieldRemoved)
    );
}

#[test]
fn changing_a_type_is_incompatible() {
    let old = project(json!({"properties": {"a": {"type": "string"}}}));
    let new = project(json!({"properties": {"a": {"type": "array", "items": {"type": "string"}}}}));
    assert_eq!(
        single(check_compatible_change(&old, &new).unwrap_err()),
        ("/properties/a/type".into(), IncompatibleReason::TypeChanged)
    );
}

#[test]
fn adding_a_required_field_is_incompatible() {
    let old = project(json!({"properties": {"a": {"type": "string"}}}));
    let new_required = project(
        json!({"properties": {"a": {"type": "string"}, "b": {"type": "string"}},
                                      "required": ["b"]}),
    );
    assert_eq!(
        single(check_compatible_change(&old, &new_required).unwrap_err()),
        ("/required/b".into(), IncompatibleReason::RequiredAdded)
    );
    let now_required = project(json!({"properties": {"a": {"type": "string"}}, "required": ["a"]}));
    assert_eq!(
        single(check_compatible_change(&old, &now_required).unwrap_err()),
        ("/required/a".into(), IncompatibleReason::RequiredAdded)
    );
}

#[test]
fn narrowing_enum_or_limits_after_creation_is_incompatible() {
    let old = project(json!({"properties": {
        "e": {"type": "string", "enum": ["x", "y"]},
        "f": {"type": "string"},
        "s": {"type": "string", "maxLength": 10},
        "l": {"type": "array", "items": {"type": "string"}}
    }}));
    let new = project(json!({"properties": {
        "e": {"type": "string", "enum": ["x"]},
        "f": {"type": "string", "enum": ["x"]},
        "s": {"type": "string", "maxLength": 5},
        "l": {"type": "array", "items": {"type": "string"}, "maxItems": 2}
    }}));
    let got: Vec<_> = reasons(check_compatible_change(&old, &new).unwrap_err())
        .into_iter()
        .map(|(_, p, r)| (p, r))
        .collect();
    assert_eq!(
        got,
        vec![
            (
                "/properties/e/enum".into(),
                IncompatibleReason::EnumNarrowed
            ),
            (
                "/properties/f/enum".into(),
                IncompatibleReason::EnumNarrowed
            ),
            (
                "/properties/l/maxItems".into(),
                IncompatibleReason::LimitChanged("maxItems".into())
            ),
            (
                "/properties/s/maxLength".into(),
                IncompatibleReason::LimitChanged("maxLength".into())
            ),
        ]
    );
}

#[test]
fn project_change_that_clashes_with_a_plan_extension_names_the_plan() {
    let old = project(json!({"properties": {"a": {"type": "string"}}}));
    let new = project(json!({"properties": {"a": {"type": "string"}, "b": {"type": "string"}}}));
    let ext_ok = plan(json!({"properties": {"c": {"type": "integer"}}}));
    let ext_clash = plan(json!({"properties": {"b": {"type": "integer"}}}));
    assert!(check_project_change("extra", Some(&old), &new, &[("round1", &ext_ok)]).is_ok());
    let got = reasons(
        check_project_change(
            "extra",
            Some(&old),
            &new,
            &[("round1", &ext_ok), ("round2", &ext_clash)],
        )
        .unwrap_err(),
    );
    assert_eq!(
        got,
        vec![(
            Some("round2".into()),
            "/properties/b/type".into(),
            IncompatibleReason::TypeChanged
        )]
    );
}

#[test]
fn project_change_is_also_checked_against_its_old_version() {
    let old = project(json!({"properties": {"a": {"type": "string"}}}));
    let new = project(json!({"properties": {}}));
    assert_eq!(
        reasons(check_project_change("extra", Some(&old), &new, &[]).unwrap_err()),
        vec![(
            None,
            "/properties/a".into(),
            IncompatibleReason::FieldRemoved
        )]
    );
    // A brand-new project schema has nothing to stay compatible with.
    assert!(check_project_change("extra", None, &new, &[]).is_ok());
}

#[test]
fn first_extension_may_narrow_when_existing_cards_conform() {
    let p = project(
        json!({"properties": {"lane": {"type": "string", "enum": ["a", "b"]},
                                          "owner": {"type": "string"}}}),
    );
    let ext = plan(json!({"properties": {"lane": {"enum": ["a"]}}, "required": ["owner"]}));
    let fits = json!({"lane": "a", "owner": "me", "_v": 3});
    let merged = check_initial_extension("extra", &p, &ext, &[("K1", Some(&fits))]).unwrap();
    assert_eq!(merged.fields["lane"].enum_values, Some(vec![json!("a")]));
}

#[test]
fn first_extension_lists_cards_that_do_not_conform() {
    let p = project(
        json!({"properties": {"lane": {"type": "string", "enum": ["a", "b"]},
                                          "owner": {"type": "string"}}}),
    );
    let ext = plan(json!({"properties": {"lane": {"enum": ["a"]}}, "required": ["owner"]}));
    let fits = json!({"lane": "a", "owner": "me"});
    let wrong_lane = json!({"lane": "b", "owner": "me"});
    let no_owner = json!({"lane": "a"});
    let got = reasons(
        check_initial_extension(
            "extra",
            &p,
            &ext,
            &[
                ("K1", Some(&fits)),
                ("K2", Some(&wrong_lane)),
                ("K3", Some(&no_owner)),
                ("K4", None),
            ],
        )
        .unwrap_err(),
    );
    assert_eq!(
        got,
        vec![(
            None,
            "".into(),
            IncompatibleReason::CardsDoNotConform(vec!["K2".into(), "K3".into(), "K4".into()])
        )]
    );
}

#[test]
fn a_later_plan_edit_may_not_narrow_a_project_field() {
    let p = project(
        json!({"properties": {"status": {"type": "string", "enum": ["a", "b"]},
                                          "note": {"type": "string"}}}),
    );
    let old = plan(json!({"properties": {}}));
    let narrowed = plan(json!({"properties": {"status": {"enum": ["a"]},
                                              "note": {"maxLength": 5}},
                               "required": ["note"]}));
    let got: Vec<_> = reasons(check_plan_change("extra", &p, &old, &narrowed).unwrap_err())
        .into_iter()
        .map(|(_, p, r)| (p, r))
        .collect();
    assert_eq!(
        got,
        vec![
            (
                "/properties/note/maxLength".into(),
                IncompatibleReason::LimitChanged("maxLength".into())
            ),
            (
                "/properties/status/enum".into(),
                IncompatibleReason::EnumNarrowed
            ),
            ("/required/note".into(), IncompatibleReason::RequiredAdded),
        ]
    );
}

#[test]
fn a_plan_may_restate_the_inherited_type_or_drop_its_enum_override() {
    let p = project(json!({"properties": {"status": {"type": "string", "enum": ["a", "b"]}}}));
    let old = plan(json!({"properties": {"status": {"enum": ["a"]}}}));
    let restated = plan(json!({"properties": {"status": {"type": "string", "enum": ["a"]}}}));
    assert!(check_plan_change("extra", &p, &old, &restated).is_ok());
    // Dropping the override only adds the project's enum values back.
    let dropped = plan(json!({"properties": {}}));
    assert!(check_plan_change("extra", &p, &old, &dropped).is_ok());
}

#[test]
fn a_plan_may_not_remove_its_own_field() {
    let p = project(json!({"properties": {}}));
    let old = plan(json!({"properties": {"extra_note": {"type": "string"}}}));
    let new = plan(json!({"properties": {}}));
    assert_eq!(
        single(check_plan_change("extra", &p, &old, &new).unwrap_err()),
        (
            "/properties/extra_note".into(),
            IncompatibleReason::FieldRemoved
        )
    );
}

#[test]
fn first_extension_may_not_require_an_undeclared_field() {
    let p = project(json!({"properties": {"a": {"type": "string"}}}));
    let ext = plan(json!({"required": ["zzz"]}));
    assert_eq!(
        single(check_initial_extension("extra", &p, &ext, &[]).unwrap_err()),
        ("/required".into(), IncompatibleReason::RequiredUnknown)
    );
}

#[test]
fn a_plan_edit_may_not_change_a_type() {
    let p = project(json!({"properties": {"shared": {"type": "string"}}}));
    let old = plan(json!({"properties": {"own": {"type": "string"}}}));
    let own_changed = plan(json!({"properties": {"own": {"type": "integer"}}}));
    assert_eq!(
        single(check_plan_change("extra", &p, &old, &own_changed).unwrap_err()),
        (
            "/properties/own/type".into(),
            IncompatibleReason::TypeChanged
        )
    );
    let shared_changed = plan(json!({"properties": {"own": {"type": "string"},
                                                    "shared": {"type": "integer"}}}));
    assert_eq!(
        single(check_plan_change("extra", &p, &old, &shared_changed).unwrap_err()),
        (
            "/properties/shared/type".into(),
            IncompatibleReason::TypeChanged
        )
    );
}

#[test]
fn schema_level_title_and_description_may_not_change() {
    let old = project(json!({"title": "Extra", "description": "old", "properties": {}}));
    let new = project(json!({"title": "More", "properties": {}}));
    let got: Vec<_> = reasons(check_compatible_change(&old, &new).unwrap_err())
        .into_iter()
        .map(|(_, p, r)| (p, r))
        .collect();
    assert_eq!(
        got,
        vec![
            (
                "/description".into(),
                IncompatibleReason::ChangeNotAllowed("description".into())
            ),
            (
                "/title".into(),
                IncompatibleReason::ChangeNotAllowed("title".into())
            ),
        ]
    );
}

#[test]
fn plan_edits_that_move_a_merged_limit_are_refused() {
    let p = project(json!({"properties": {"s": {"type": "string", "maxLength": 10}}}));
    let none = plan(json!({"properties": {}}));
    let lower = plan(json!({"properties": {"s": {"maxLength": 5}}}));
    let higher = plan(json!({"properties": {"s": {"maxLength": 50}}}));
    let changed = (
        "/properties/s/maxLength".to_owned(),
        IncompatibleReason::LimitChanged("maxLength".into()),
    );
    assert_eq!(
        single(check_plan_change("extra", &p, &none, &lower).unwrap_err()),
        changed
    );
    assert_eq!(
        single(check_plan_change("extra", &p, &lower, &none).unwrap_err()),
        changed
    );
    // The smaller limit still wins, so the merged schema does not change.
    assert!(check_plan_change("extra", &p, &none, &higher).is_ok());
}

#[test]
fn plan_edits_may_not_drop_required_or_an_only_enum() {
    let p = project(json!({"properties": {"a": {"type": "string"}}}));
    let old = plan(json!({"properties": {"a": {"enum": ["x"]}}, "required": ["a"]}));
    let new = plan(json!({"properties": {}}));
    let got: Vec<_> = reasons(check_plan_change("extra", &p, &old, &new).unwrap_err())
        .into_iter()
        .map(|(_, p, r)| (p, r))
        .collect();
    assert_eq!(
        got,
        vec![
            (
                "/properties/a/enum".into(),
                IncompatibleReason::ChangeNotAllowed("enum".into())
            ),
            (
                "/required/a".into(),
                IncompatibleReason::ChangeNotAllowed("required".into())
            ),
        ]
    );
}

#[test]
fn a_project_change_may_not_tighten_a_field_a_plan_defines() {
    let old = project(json!({"properties": {"a": {"type": "string"}}}));
    let ext = plan(json!({"properties": {
        "b": {"type": "string", "maxLength": 50},
        "c": {"type": "string"}
    }}));
    let new = project(json!({"properties": {
        "a": {"type": "string"},
        "b": {"type": "string", "maxLength": 10},
        "c": {"type": "string", "enum": ["x"]}
    }}));
    assert_eq!(
        reasons(check_project_change("extra", Some(&old), &new, &[("round1", &ext)]).unwrap_err()),
        vec![
            (
                Some("round1".into()),
                "/properties/b/maxLength".into(),
                IncompatibleReason::LimitChanged("maxLength".into())
            ),
            (
                Some("round1".into()),
                "/properties/c/enum".into(),
                IncompatibleReason::EnumNarrowed
            ),
        ]
    );
}

#[test]
fn a_project_may_take_over_a_plan_field_with_display_text() {
    let old = project(json!({"properties": {}}));
    let ext = plan(json!({"properties": {"b": {"type": "string"}}}));
    let new = project(json!({"properties": {"b": {"type": "string", "title": "B"}}}));
    assert!(check_project_change("extra", Some(&old), &new, &[("round1", &ext)]).is_ok());
}

#[test]
fn a_project_issue_is_not_repeated_for_each_plan() {
    let old = project(json!({"properties": {"a": {"type": "string", "maxLength": 5}}}));
    let ext = plan(json!({"properties": {"b": {"type": "string"}}}));
    let new = project(json!({"properties": {"a": {"type": "string", "maxLength": 9}}}));
    assert_eq!(
        reasons(check_project_change("extra", Some(&old), &new, &[("round1", &ext)]).unwrap_err()),
        vec![(
            None,
            "/properties/a/maxLength".into(),
            IncompatibleReason::LimitChanged("maxLength".into())
        )]
    );
}

#[test]
fn a_plan_issue_with_a_different_reason_on_the_same_path_is_kept() {
    let old = project(json!({"properties": {"a": {"type": "string"}}}));
    let ext = plan(json!({"properties": {"a": {"maxLength": 5}}}));
    // The project removes the field: the project layer reports FieldRemoved,
    // and the plan's override no longer has a type to inherit.
    let new = project(json!({"properties": {}}));
    let got =
        reasons(check_project_change("extra", Some(&old), &new, &[("round1", &ext)]).unwrap_err());
    assert_eq!(
        got,
        vec![
            (
                None,
                "/properties/a".into(),
                IncompatibleReason::FieldRemoved
            ),
            (
                Some("round1".into()),
                "/properties/a".into(),
                IncompatibleReason::MissingType
            ),
        ]
    );
}

#[test]
fn a_new_project_schema_with_existing_plan_extensions_is_refused() {
    let new = project(json!({"properties": {"b": {"type": "string", "maxLength": 1}}}));
    let ext = plan(json!({"properties": {"b": {"type": "string"}}}));
    assert_eq!(
        reasons(check_project_change("extra", None, &new, &[("round1", &ext)]).unwrap_err()),
        vec![(
            Some("round1".into()),
            "".into(),
            IncompatibleReason::NoProjectSchema
        )]
    );
}

#[test]
fn item_options_only_grow_and_a_format_never_changes() {
    use IncompatibleReason as R;
    let list = |items: Value| json!({"type": "array", "items": items});
    let options = |values: Value| list(json!({"type": "string", "enum": values}));
    let plain = || list(json!({"type": "string"}));
    let date = || json!({"type": "string", "format": "date"});
    let text = || json!({"type": "string"});
    let change = |old: Value, new: Value| {
        check_compatible_change(
            &project(json!({"properties": {"f": old}})),
            &project(json!({"properties": {"f": new}})),
        )
    };
    assert!(change(options(json!(["a"])), options(json!(["b", "a"]))).is_ok());
    assert!(change(date(), date()).is_ok());
    for (old, new, path, reason) in [
        (
            options(json!(["a", "b"])),
            options(json!(["a"])),
            "items/enum",
            R::EnumNarrowed,
        ),
        (
            plain(),
            options(json!(["a"])),
            "items/enum",
            R::EnumNarrowed,
        ),
        (
            options(json!(["a"])),
            plain(),
            "items/enum",
            R::ChangeNotAllowed("enum".into()),
        ),
        (
            text(),
            date(),
            "format",
            R::ChangeNotAllowed("format".into()),
        ),
        (
            date(),
            text(),
            "format",
            R::ChangeNotAllowed("format".into()),
        ),
        (
            date(),
            json!({"type": "string", "format": "date-time"}),
            "format",
            R::ChangeNotAllowed("format".into()),
        ),
        (
            plain(),
            list(date()),
            "items/format",
            R::ChangeNotAllowed("format".into()),
        ),
    ] {
        assert_eq!(
            single(change(old.clone(), new.clone()).unwrap_err()),
            (format!("/properties/f/{path}"), reason),
            "{old} -> {new}"
        );
    }
}

#[test]
fn a_first_extension_may_add_a_format_or_item_options_that_cards_fit() {
    let p = project(json!({"properties": {
        "due": {"type": "string"},
        "tags": {"type": "array", "items": {"type": "string"}}
    }}));
    let ext = plan(json!({"properties": {
        "due": {"format": "date"},
        "tags": {"items": {"enum": ["bug"]}}
    }}));
    let fits = json!({"due": "2026-12-31", "tags": ["bug"], "_v": 1});
    let bad_due = json!({"due": "next week"});
    let bad_tag = json!({"tags": ["bug", "other"]});
    assert!(
        check_initial_extension("extra", &p, &ext, &[("K1", Some(&fits)), ("K2", None)]).is_ok()
    );
    let got = check_initial_extension(
        "extra",
        &p,
        &ext,
        &[
            ("K1", Some(&fits)),
            ("K2", Some(&bad_due)),
            ("K3", Some(&bad_tag)),
        ],
    );
    assert_eq!(
        single(got.unwrap_err()).1,
        IncompatibleReason::CardsDoNotConform(vec!["K2".into(), "K3".into()])
    );
    // Once the plan has an extension, neither may be added to a field.
    let empty = plan(json!({"properties": {}}));
    let paths: Vec<_> = reasons(check_plan_change("extra", &p, &empty, &ext).unwrap_err())
        .into_iter()
        .map(|(_, path, _)| path)
        .collect();
    assert_eq!(
        paths,
        ["/properties/due/format", "/properties/tags/items/enum"]
    );
}

#[test]
fn a_project_may_not_put_a_format_on_a_field_a_plan_defines() {
    let old = project(json!({"properties": {}}));
    let new = project(json!({"properties": {"due": {"type": "string", "format": "date"}}}));
    let ext = plan(json!({"properties": {"due": {"type": "string"}}}));
    assert_eq!(
        reasons(check_project_change("extra", Some(&old), &new, &[("p1", &ext)]).unwrap_err()),
        vec![(
            Some("p1".into()),
            "/properties/due/format".into(),
            IncompatibleReason::ChangeNotAllowed("format".into())
        )]
    );
}

#[test]
fn issues_across_plans_come_in_path_order_and_keep_the_plan_order_on_one_path() {
    let old = project(json!({"properties": {"z": {"type": "string"}}}));
    let new = project(json!({"properties": {
        "a": {"type": "string"},
        "b": {"type": "string"}
    }}));
    let on_b = plan(json!({"properties": {"b": {"type": "integer"}}}));
    let on_both = plan(json!({"properties": {
        "a": {"type": "integer"},
        "b": {"type": "integer"}
    }}));
    let plans = [("2", &on_b), ("1", &on_both)];
    let err = check_project_change("extra", Some(&old), &new, &plans).unwrap_err();
    let got: Vec<(Option<String>, String)> = reasons(err)
        .into_iter()
        .map(|(plan, path, _)| (plan, path))
        .collect();
    let named = |plan: Option<&str>, path: &str| (plan.map(str::to_owned), path.to_owned());
    assert_eq!(
        got,
        [
            named(Some("1"), "/properties/a/type"),
            named(Some("2"), "/properties/b/type"),
            named(Some("1"), "/properties/b/type"),
            named(None, "/properties/z"),
        ]
    );
}
