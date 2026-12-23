//! Writing a plugin's fields on a create and an edit.

use std::collections::BTreeMap;

use cardplan_core::card::Card;
use cardplan_core::content::{
    ContentDecision, ContentError, CreateInput, CreateRequest, EditInput, EditRequest, create, edit,
};
use cardplan_core::error::{Error, FieldReason};
use cardplan_core::module::{
    Caller, CardModule, LinkGraph, ModuleField, ModuleSchema, ModuleType, PlanSettings, RefReads,
    Registry, TypeConfig, Writer,
};
use cardplan_core::schema::{FieldType, ScalarType};
use cardplan_core::workflow::Workflow;
use serde_json::{Value, json};

const fn field(name: &'static str, nullable: bool, server_managed: bool) -> ModuleField {
    ModuleField {
        name,
        ty: ModuleType::Plain(FieldType::Scalar(ScalarType::String)),
        nullable,
        server_managed,
        max_length: Some(5),
    }
}

/// `key` is required, `goal` may be null and `stamp` is the server's.
static SPRINT: ModuleSchema = ModuleSchema {
    name: "sprint",
    versioned: true,
    fields: &[
        field("key", false, false),
        field("goal", true, false),
        field("stamp", true, true),
    ],
};

struct Sprint;

impl CardModule for Sprint {
    fn name(&self) -> &'static str {
        "sprint"
    }
    fn schema(&self) -> Option<&ModuleSchema> {
        Some(&SPRINT)
    }
}

/// A plugin with no fields.
struct Loud;

impl CardModule for Loud {
    fn name(&self) -> &'static str {
        "loud"
    }
}

fn registry() -> Registry {
    Registry::new(vec![Box::new(Sprint), Box::new(Loud)], &[]).unwrap()
}

/// `gone` is a plugin the registry lacks.
fn types() -> TypeConfig {
    TypeConfig::parse(
        &json!({"types": {
            "code": {"modules": ["sprint", "loud", "gone"]},
            "plain": {}
        }}),
        &[],
    )
    .unwrap()
}

const WRITER: Writer<'static> = Writer {
    caller: Caller::Owner,
    actor: "owner",
    now: "t",
    write_id: "w1",
};

fn new_card(ty: &str, fields: Value) -> Result<ContentDecision, ContentError> {
    let mut all = json!({"type": {"name": ty}});
    let map = all.as_object_mut().unwrap();
    map.extend(fields.as_object().unwrap().clone());
    let request = CreateRequest {
        code: "N1".into(),
        title: "New card".into(),
        fields: map.clone(),
    };
    let input = CreateInput {
        writer: WRITER,
        project_id: 1,
        plan_id: 10,
        workflows: &Workflow::deferrable().into(),
        types: &types(),
        plan: &PlanSettings::default(),
        decisions: None,
        groups: None,
        links: &LinkGraph::default(),
        refs: &RefReads::default(),
        schemas: &[],
    };
    create(&registry(), &input, &request)
}

/// Edits `card`, naming every key at its current version.
fn change(card: &Card, fields: Value) -> Result<ContentDecision, ContentError> {
    let fields = fields.as_object().unwrap().clone();
    let versions = card.versions();
    let if_version: BTreeMap<String, u64> = fields
        .keys()
        .map(|k| (k.clone(), versions.get(k).copied().unwrap_or(0)))
        .collect();
    change_at(card, fields.into(), if_version)
}

fn change_at(
    card: &Card,
    fields: Value,
    if_version: BTreeMap<String, u64>,
) -> Result<ContentDecision, ContentError> {
    let request = EditRequest {
        title: None,
        fields: fields.as_object().unwrap().clone(),
        if_version,
        force: false,
    };
    let input = EditInput {
        writer: WRITER,
        workflows: &Workflow::deferrable().into(),
        types: &types(),
        plan: &PlanSettings::default(),
        decisions: None,
        groups: None,
        links: &LinkGraph::default(),
        refs: &RefReads::default(),
        schemas: &[],
        decision_history: false,
        merge_target: None,
        merge_chain: &[],
    };
    edit(&registry(), &input, card, &request)
}

fn refused(result: Result<ContentDecision, ContentError>) -> (String, FieldReason) {
    match result {
        Err(ContentError::Invalid(Error::FieldInvalid(e))) => {
            (e[0].path.clone(), e[0].reason.clone())
        }
        other => panic!("expected field_invalid, got {other:?}"),
    }
}

/// A `code` card with the sprint `s1`.
fn planned() -> Card {
    let decided = new_card("code", json!({"sprint": {"key": "s1", "goal": "ship"}}));
    decided.unwrap().card
}

#[test]
fn a_new_card_takes_the_fields_of_a_listed_plugin() {
    let decided = new_card("code", json!({"sprint": {"key": "s1", "goal": null}})).unwrap();
    assert_eq!(decided.card.fields["sprint"], json!({"_v": 1, "key": "s1"}));
    assert_eq!(decided.versions["sprint"], 1);
    // A card may lack the data, whatever fields the plugin requires.
    for none in [
        json!({}),
        json!({"sprint": null}),
        json!({"sprint": {}}),
        json!({"sprint": {"goal": null}}),
    ] {
        let card = new_card("code", none).unwrap().card;
        assert!(!card.fields.contains_key("sprint"));
    }
}

#[test]
fn a_create_and_an_edit_refuse_the_same_values() {
    let empty = new_card("code", json!({})).unwrap().card;
    let unknown = FieldReason::Unknown;
    for (fields, path, reason) in [
        (
            json!({"sprint": {"goal": "x"}}),
            "/key",
            FieldReason::Required,
        ),
        (
            json!({"sprint": {"key": null}}),
            "/key",
            FieldReason::WrongType {
                expected: FieldType::Scalar(ScalarType::String),
            },
        ),
        (
            json!({"sprint": {"key": "sprint 1"}}),
            "/key",
            FieldReason::TooLong { max: 5 },
        ),
        (
            json!({"sprint": {"key": "s1", "stamp": "x"}}),
            "/stamp",
            FieldReason::ServerManaged,
        ),
        (
            json!({"sprint": {"key": "s1", "_v": 4}}),
            "/_v",
            FieldReason::VersionNotWritable,
        ),
        (
            json!({"sprint": {"key": "s1", "size": 4}}),
            "/size",
            unknown.clone(),
        ),
        (json!({"sprint": "s1"}), "", FieldReason::NotAnObject),
    ] {
        let expected = (format!("/fields/sprint{path}"), reason);
        assert_eq!(refused(new_card("code", fields.clone())), expected);
        assert_eq!(refused(change(&empty, fields)), expected);
    }
    // A plugin with no fields, and one this server does not have.
    for name in ["loud", "gone"] {
        let expected = (format!("/fields/{name}"), unknown.clone());
        let fields = json!({ name: {"key": "s1"} });
        assert_eq!(refused(new_card("code", fields.clone())), expected);
        assert_eq!(refused(change(&empty, fields)), expected);
    }
}

#[test]
fn a_type_that_does_not_list_the_plugin_refuses_its_fields() {
    let expected = ("/fields/sprint".to_owned(), FieldReason::Unknown);
    let plain = new_card("plain", json!({})).unwrap().card;
    for value in [json!({"key": "s1"}), json!({}), json!(null)] {
        let fields = json!({ "sprint": value });
        assert_eq!(refused(new_card("plain", fields.clone())), expected);
        if !value.is_null() {
            assert_eq!(refused(change(&plain, fields)), expected);
        }
    }
    // An edit may clear what some type lists, held or not; no type lists `sprnt`.
    let cleared = change(&plain, json!({"sprint": null})).unwrap().card;
    assert_eq!(cleared.fields, plain.fields);
    let misspelt = ("/fields/sprnt".to_owned(), FieldReason::Unknown);
    assert_eq!(refused(change(&plain, json!({"sprnt": null}))), misspelt);
}

#[test]
fn an_edit_merges_field_by_field() {
    let card = planned();
    let edited = change(&card, json!({"sprint": {"key": "s2"}})).unwrap();
    assert_eq!(
        edited.card.fields["sprint"],
        json!({"_v": 2, "key": "s2", "goal": "ship"})
    );
    assert_eq!(edited.versions, BTreeMap::from([("sprint".into(), 2)]));
    let edited = change(&edited.card, json!({"sprint": {"goal": null}})).unwrap();
    assert_eq!(edited.card.fields["sprint"], json!({"_v": 3, "key": "s2"}));
    // The same values, or none, change nothing.
    for same in [json!({"key": "s1"}), json!({})] {
        let kept = change(&card, json!({ "sprint": same })).unwrap();
        assert!(kept.versions.is_empty());
    }
    let named = BTreeMap::from([("sprint".to_owned(), 7)]);
    let stale = change_at(&card, json!({"sprint": {"key": "s2"}}), named);
    assert_eq!(stale.unwrap_err().code(), "version_conflict");
}

#[test]
fn null_clears_the_data_and_the_version_goes_on() {
    let cleared = change(&planned(), json!({"sprint": null})).unwrap();
    assert_eq!(cleared.card.fields["sprint"], json!({"_v": 2}));
    let again = change(&cleared.card, json!({"sprint": null})).unwrap();
    assert!(again.versions.is_empty());
    let again = change(&cleared.card, json!({"sprint": {"goal": null}})).unwrap();
    assert!(again.versions.is_empty());
    // The required field is asked for again.
    let (path, _) = refused(change(&cleared.card, json!({"sprint": {"goal": "x"}})));
    assert_eq!(path, "/fields/sprint/key");
    let back = change(&cleared.card, json!({"sprint": {"key": "s3"}})).unwrap();
    assert_eq!(back.card.fields["sprint"], json!({"_v": 3, "key": "s3"}));
}

#[test]
fn a_type_change_clears_what_the_new_type_does_not_list() {
    let card = planned();
    let expected = ("/fields/sprint".to_owned(), FieldReason::Unknown);
    let to_plain = json!({"type": {"name": "plain"}});
    assert_eq!(refused(change(&card, to_plain)), expected);
    let emptied = json!({"type": {"name": "plain"}, "sprint": {}});
    assert_eq!(refused(change(&card, emptied)), expected);
    let cleared = json!({"type": {"name": "plain"}, "sprint": null});
    let moved = change(&card, cleared).unwrap().card;
    assert_eq!(moved.fields["sprint"], json!({"_v": 2}));
    // And back, with new data in the same write.
    let back = json!({"type": {"name": "code"}, "sprint": {"key": "s4"}});
    let back = change(&moved, back).unwrap().card;
    assert_eq!(back.fields["sprint"], json!({"_v": 3, "key": "s4"}));
}

#[test]
fn data_left_on_a_type_that_does_not_list_the_plugin_can_be_cleared() {
    let mut card = new_card("plain", json!({})).unwrap().card;
    card.fields
        .insert("sprint".into(), json!({"_v": 1, "key": "s1"}));
    let expected = ("/fields/sprint".to_owned(), FieldReason::Unknown);
    let write = json!({"sprint": {"key": "s2"}});
    assert_eq!(refused(change(&card, write)), expected);
    let cleared = change(&card, json!({"sprint": null})).unwrap().card;
    assert_eq!(cleared.fields["sprint"], json!({"_v": 2}));
}

#[test]
fn data_of_a_plugin_without_a_schema_can_still_be_cleared() {
    // Held from when `loud` had a schema, and when the server had `gone`.
    for name in ["loud", "gone"] {
        let mut card = new_card("code", json!({})).unwrap().card;
        card.fields.insert(name.into(), json!({"_v": 1, "x": 1}));
        let cleared = change(&card, json!({ name: null })).unwrap().card;
        assert_eq!(cleared.fields[name], json!({"_v": 2}));
        // Clearing again, or where there never was any, changes nothing.
        let again = change(&cleared, json!({ name: null })).unwrap().card;
        assert_eq!(again.fields, cleared.fields);
        let new = new_card("code", json!({ name: null })).unwrap().card;
        assert!(!new.fields.contains_key(name));
        let moved = change(&card, json!({"type": {"name": "plain"}, name: null}));
        assert_eq!(moved.unwrap().card.fields[name], json!({"_v": 2}));
    }
}
