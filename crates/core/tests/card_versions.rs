use std::collections::{BTreeMap, BTreeSet};

use cardplan_core::card::{Card, valid_code};
use cardplan_core::error::{Error, VersionMismatch};
use serde_json::{Value, json};

fn card_with(fields: Value) -> Card {
    let Value::Object(fields) = fields else {
        panic!("fields must be an object")
    };
    Card {
        id: 7,
        title: "標題".into(),
        title_v: 2,
        fields,
    }
}

fn keys(list: &[&str]) -> BTreeSet<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

fn versions(list: &[(&str, u64)]) -> BTreeMap<String, u64> {
    list.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect()
}

#[test]
fn a_new_card_lists_only_its_title_version() {
    let card = Card::new(1, "K1", "Title");
    assert_eq!(card.title_v, 1);
    assert_eq!(card.code(), "K1");
    assert_eq!(
        Value::from(card.fields.clone()),
        json!({"code": {"_v": 1, "value": "K1"}})
    );
    assert_eq!(card.versions(), versions(&[("title", 1)]));
}

#[test]
fn versions_list_title_and_every_schema_including_tombstones() {
    let card = card_with(json!({
        "workflow": {"state": "todo", "_v": 3},
        "extra": {"_v": 4},
        "audit": {"created_at": "2026-01-01T00:00:00.000Z"}
    }));
    assert_eq!(
        card.versions(),
        versions(&[("title", 2), ("workflow", 3), ("extra", 4)])
    );
}

#[test]
fn a_card_without_a_readable_code_has_an_empty_one() {
    for fields in [json!({}), json!({"code": {"_v": 1}}), json!({"code": "K1"})] {
        assert_eq!(card_with(fields).code(), "");
    }
}

#[test]
fn a_write_cannot_name_the_version_of_the_code() {
    let card = Card::new(1, "K1", "Title");
    let err = card
        .check_if_version(
            &[],
            &keys(&["title"]),
            &versions(&[("title", 1), ("code", 1)]),
        )
        .unwrap_err();
    assert_eq!(err, Error::IfVersionUnknown(vec!["code".into()]));
}

#[test]
fn a_code_is_an_uppercase_letter_then_uppercase_letters_and_digits() {
    for ok in ["A", "A1", "DEMO", "Z123456789ABCDEF"] {
        assert!(valid_code(ok), "{ok}");
    }
    for bad in ["", "1A", "a1", "A-1", "A 1", "AÉ", "Z123456789ABCDEFG"] {
        assert!(!valid_code(bad), "{bad}");
    }
}

#[test]
fn a_tombstone_is_not_a_live_value() {
    let card = card_with(json!({"extra": {"_v": 4}, "other": {"a": 1, "_v": 1}}));
    assert!(card.is_tombstone("extra"));
    assert_eq!(card.live("extra"), None);
    assert!(!card.is_tombstone("other"));
    assert_eq!(card.live("other"), Some(&json!({"a": 1, "_v": 1})));
    assert_eq!(card.live("missing"), None);
}

#[test]
fn writing_a_schema_replaces_it_and_bumps_only_its_version() {
    let mut card = card_with(
        json!({"extra": {"a": 1, "b": 2, "_v": 1}, "workflow": {"_v": 5, "state": "todo"}}),
    );
    card.write_data_schema("extra", &json!({"a": 3})).unwrap();
    assert_eq!(card.fields["extra"], json!({"a": 3, "_v": 2}));
    assert_eq!(card.versions()["workflow"], 5);
    assert_eq!(card.title_v, 2);
}

#[test]
fn a_new_schema_starts_at_version_one() {
    let mut card = card_with(json!({}));
    card.write_data_schema("extra", &json!({"a": 1})).unwrap();
    assert_eq!(card.fields["extra"], json!({"a": 1, "_v": 1}));
}

#[test]
fn clearing_leaves_a_tombstone_and_re_adding_continues_its_version() {
    let mut card = card_with(json!({"extra": {"a": 1, "_v": 3}}));
    card.write_data_schema("extra", &Value::Null).unwrap();
    assert_eq!(card.fields["extra"], json!({"_v": 4}));
    card.write_data_schema("extra", &json!({})).unwrap();
    assert_eq!(card.fields["extra"], json!({"_v": 5}));
    card.write_data_schema("extra", &json!({"a": 2})).unwrap();
    assert_eq!(card.fields["extra"], json!({"a": 2, "_v": 6}));
}

#[test]
fn null_members_are_not_stored() {
    let mut card = card_with(json!({}));
    card.write_data_schema("extra", &json!({"a": 1, "b": null}))
        .unwrap();
    assert_eq!(card.fields["extra"], json!({"a": 1, "_v": 1}));
}

#[test]
fn setting_the_title_bumps_only_the_title_version() {
    let mut card = card_with(json!({"extra": {"_v": 1, "a": 1}}));
    card.set_title("新標題").unwrap();
    assert_eq!(card.title, "新標題");
    assert_eq!(card.title_v, 3);
    assert_eq!(card.versions()["extra"], 1);
}

#[test]
fn if_version_compares_only_the_changed_keys() {
    let card = card_with(json!({"workflow": {"_v": 3}, "extra": {"a": 1, "_v": 4}}));
    // `extra` is known but unchanged, so a stale value is ignored.
    let given = versions(&[("workflow", 3), ("extra", 1)]);
    assert!(
        card.check_if_version(&[], &keys(&["workflow"]), &given)
            .is_ok()
    );
}

#[test]
fn if_version_must_cover_every_changed_key() {
    let card = card_with(json!({"workflow": {"_v": 3}, "extra": {"_v": 4}}));
    let err = card
        .check_if_version(&[], &keys(&["title", "extra"]), &versions(&[("extra", 4)]))
        .unwrap_err();
    assert_eq!(err, Error::IfVersionMissing(vec!["title".into()]));
    assert_eq!(err.status(), 400);
    assert_eq!(err.code(), "if_version_missing");
}

#[test]
fn if_version_mismatch_is_a_conflict() {
    let card = card_with(json!({"workflow": {"_v": 3}}));
    let err = card
        .check_if_version(
            &[],
            &keys(&["workflow", "title"]),
            &versions(&[("workflow", 2), ("title", 2)]),
        )
        .unwrap_err();
    assert_eq!(
        err,
        Error::VersionConflict(vec![VersionMismatch {
            key: "workflow".into(),
            expected: 2,
            actual: 3
        }])
    );
    assert_eq!(err.status(), 409);
}

#[test]
fn unknown_keys_are_refused_so_typos_are_caught() {
    let card = card_with(json!({"workflow": {"_v": 3}}));
    let err = card
        .check_if_version(
            &[],
            &keys(&["workflow"]),
            &versions(&[("workflow", 3), ("wrokflow", 3)]),
        )
        .unwrap_err();
    assert_eq!(err, Error::IfVersionUnknown(vec!["wrokflow".into()]));
    assert_eq!(err.code(), "if_version_unknown");
}

#[test]
fn audit_has_no_version_key() {
    let card = card_with(json!({"audit": {"created_at": "x"}}));
    let err = card
        .check_if_version(&[], &BTreeSet::new(), &versions(&[("audit", 1)]))
        .unwrap_err();
    assert_eq!(err, Error::IfVersionUnknown(vec!["audit".into()]));
}

#[test]
fn a_schema_the_card_never_had_expects_zero() {
    let card = card_with(json!({}));
    // The candidate type applies `extra`, which the card has never held.
    let applied = ["extra"];
    assert!(
        card.check_if_version(&applied, &keys(&["extra"]), &versions(&[("extra", 0)]))
            .is_ok()
    );
    let err = card
        .check_if_version(&applied, &keys(&["extra"]), &versions(&[("extra", 1)]))
        .unwrap_err();
    assert_eq!(
        err,
        Error::VersionConflict(vec![VersionMismatch {
            key: "extra".into(),
            expected: 1,
            actual: 0
        }])
    );
}

#[test]
fn re_adding_after_a_tombstone_expects_the_tombstone_version() {
    let card = card_with(json!({"extra": {"_v": 4}}));
    assert!(
        card.check_if_version(&[], &keys(&["extra"]), &versions(&[("extra", 4)]))
            .is_ok()
    );
    assert!(
        card.check_if_version(&[], &keys(&["extra"]), &versions(&[("extra", 0)]))
            .is_err()
    );
}

#[test]
fn audit_is_never_a_version_key_even_when_listed_as_applied() {
    let card = card_with(json!({}));
    let err = card
        .check_if_version(&["audit"], &BTreeSet::new(), &versions(&[("audit", 0)]))
        .unwrap_err();
    assert_eq!(err, Error::IfVersionUnknown(vec!["audit".into()]));
}

#[test]
fn audit_in_the_changed_keys_needs_no_if_version() {
    let card = card_with(json!({"workflow": {"_v": 3}}));
    assert!(
        card.check_if_version(
            &[],
            &keys(&["workflow", "audit"]),
            &versions(&[("workflow", 3)])
        )
        .is_ok()
    );
}

#[test]
fn a_changed_key_is_always_known() {
    // A schema the type does not apply and the card never held, cleared by the write.
    let card = card_with(json!({}));
    assert!(
        card.check_if_version(&[], &keys(&["gone"]), &versions(&[("gone", 0)]))
            .is_ok()
    );
}

#[test]
fn writing_a_non_object_is_refused_and_keeps_the_data() {
    let mut card = card_with(json!({"extra": {"a": 1, "_v": 3}}));
    let err = card.write_data_schema("extra", &json!(["a"])).unwrap_err();
    assert_eq!(err.code(), "field_invalid");
    assert_eq!(card.fields["extra"], json!({"a": 1, "_v": 3}));
}

#[test]
fn a_field_named_like_the_title_key_does_not_hide_the_title_version() {
    let card = card_with(json!({"title": {"_v": 9}}));
    assert_eq!(card.versions()["title"], 2);
}

#[test]
fn reserved_names_are_not_data_schemas() {
    let mut card = card_with(json!({}));
    for name in ["title", "audit", "workflow"] {
        let err = card.write_data_schema(name, &json!({"a": 1})).unwrap_err();
        assert_eq!(err.code(), "field_invalid", "{name}");
    }
    assert!(card.fields.is_empty());
}

#[test]
fn a_whole_float_version_still_counts() {
    let mut card = card_with(json!({"extra": {"a": 1, "_v": 4.0}}));
    assert_eq!(card.versions()["extra"], 4);
    card.write_data_schema("extra", &json!({"a": 2})).unwrap();
    assert_eq!(card.fields["extra"]["_v"], json!(5));
}

#[test]
fn an_unreadable_stored_version_is_never_reset() {
    let mut card = card_with(json!({"extra": {"a": 1, "_v": 4.5}}));
    let err = card
        .write_data_schema("extra", &json!({"a": 2}))
        .unwrap_err();
    assert_eq!(err.code(), "version_conflict");
    assert_eq!(card.fields["extra"], json!({"a": 1, "_v": 4.5}));
    // No ifVersion value can match it.
    for given in [0, 4] {
        let err = card
            .check_if_version(&[], &keys(&["extra"]), &versions(&[("extra", given)]))
            .unwrap_err();
        assert_eq!(err.code(), "version_conflict");
    }
}

#[test]
fn a_version_at_the_limit_is_refused_instead_of_wrapping() {
    let mut card = card_with(json!({"extra": {"_v": u64::MAX}}));
    assert!(card.write_data_schema("extra", &json!({"a": 1})).is_err());
    assert_eq!(card.fields["extra"], json!({"_v": u64::MAX}));
}
