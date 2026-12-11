use cardplan_core::card::Card;
use cardplan_core::error::{Error, FieldError, FieldReason};
use cardplan_core::module::{builtin_schema, write_builtin};
use cardplan_core::schema::{FieldType, ScalarType};
use serde_json::{Value, json};

fn card_with(name: &str, value: Value) -> Card {
    let mut card = Card::new(1, "C1", "Card");
    card.fields.insert(name.into(), value);
    card
}

fn field_errors(err: Error) -> Vec<(String, FieldReason)> {
    match err {
        Error::FieldInvalid(list) => list
            .into_iter()
            .map(|FieldError { path, reason }| (path, reason))
            .collect(),
        other => panic!("expected field_invalid, got {other:?}"),
    }
}

#[test]
fn every_builtin_schema_is_defined() {
    for name in ["plan", "type", "workflow", "lifecycle", "audit"] {
        assert_eq!(builtin_schema(name).unwrap().name, name);
    }
    assert!(
        builtin_schema("decision").is_none(),
        "decision has no schema"
    );
    assert!(
        builtin_schema("links").is_none(),
        "links is not built in yet"
    );
    assert!(!builtin_schema("audit").unwrap().versioned);
}

#[test]
fn fields_not_in_the_request_keep_their_value() {
    let mut card = card_with(
        "workflow",
        json!({"_v": 3, "state": "review", "note": "old", "pr": 7, "future": "kept"}),
    );
    let schema = builtin_schema("workflow").unwrap();
    write_builtin(&mut card, schema, &json!({"note": "new"})).unwrap();
    assert_eq!(
        card.fields["workflow"],
        json!({"_v": 4, "state": "review", "note": "new", "pr": 7, "future": "kept"})
    );
}

#[test]
fn null_clears_a_nullable_field() {
    let mut card = card_with("workflow", json!({"_v": 1, "state": "review", "pr": 7}));
    let schema = builtin_schema("workflow").unwrap();
    write_builtin(&mut card, schema, &json!({"pr": null})).unwrap();
    assert_eq!(card.fields["workflow"], json!({"_v": 2, "state": "review"}));
}

#[test]
fn null_on_a_required_field_is_refused() {
    let mut card = card_with("workflow", json!({"_v": 1, "state": "todo"}));
    let schema = builtin_schema("workflow").unwrap();
    let err = write_builtin(&mut card, schema, &json!({"state": null})).unwrap_err();
    assert_eq!(
        field_errors(err),
        [(
            "/fields/workflow/state".to_owned(),
            FieldReason::WrongType {
                expected: FieldType::Scalar(ScalarType::String)
            }
        )]
    );
    assert_eq!(card.fields["workflow"], json!({"_v": 1, "state": "todo"}));
}

#[test]
fn an_unchanged_write_keeps_the_version() {
    let mut card = card_with(
        "plan",
        json!({"_v": 5, "project_id": 1, "plan_id": 2, "lane": "a"}),
    );
    let schema = builtin_schema("plan").unwrap();
    write_builtin(&mut card, schema, &json!({"lane": "a"})).unwrap();
    assert_eq!(card.fields["plan"]["_v"], json!(5));
}

#[test]
fn a_whole_float_version_keeps_counting() {
    let mut card = card_with("type", json!({"_v": 3.0, "name": "code"}));
    let schema = builtin_schema("type").unwrap();
    write_builtin(&mut card, schema, &json!({"name": "op"})).unwrap();
    assert_eq!(card.fields["type"], json!({"_v": 4, "name": "op"}));
}

#[test]
fn an_unreadable_version_never_advances() {
    let schema = builtin_schema("type").unwrap();
    for stored in [json!({"_v": "7", "name": "code"}), json!("junk")] {
        let mut card = card_with("type", stored.clone());
        let err = write_builtin(&mut card, schema, &json!({"name": "op"})).unwrap_err();
        assert!(matches!(err, Error::VersionConflict(_)));
        assert_eq!(card.fields["type"], stored);
    }
}

#[test]
fn pr_numbers_must_fit_a_signed_integer() {
    let mut card = card_with("workflow", json!({"_v": 1, "state": "todo"}));
    let schema = builtin_schema("workflow").unwrap();
    let err = write_builtin(&mut card, schema, &json!({"pr": u64::MAX})).unwrap_err();
    assert!(matches!(err, Error::FieldInvalid(_)));
}

#[test]
fn a_missing_schema_starts_at_version_one() {
    let mut card = Card::new(1, "C1", "Card");
    let schema = builtin_schema("type").unwrap();
    write_builtin(&mut card, schema, &json!({"name": "code"})).unwrap();
    assert_eq!(card.fields["type"], json!({"_v": 1, "name": "code"}));
}

#[test]
fn a_new_schema_needs_its_required_fields() {
    let mut card = Card::new(1, "C1", "Card");
    let schema = builtin_schema("workflow").unwrap();
    let err = write_builtin(&mut card, schema, &json!({"note": "x"})).unwrap_err();
    assert_eq!(
        field_errors(err),
        [("/fields/workflow/state".to_owned(), FieldReason::Required)]
    );
    assert!(card.fields.get("workflow").is_none());
}

#[test]
fn an_empty_write_to_a_missing_schema_writes_nothing() {
    let mut card = Card::new(1, "C1", "Card");
    let schema = builtin_schema("lifecycle").unwrap();
    write_builtin(&mut card, schema, &json!({"merged_into": null})).unwrap();
    assert!(card.fields.get("lifecycle").is_none());
}

#[test]
fn refuses_server_managed_unknown_and_version_fields() {
    let mut card = card_with("plan", json!({"_v": 1, "project_id": 1, "plan_id": 2}));
    let schema = builtin_schema("plan").unwrap();
    let err = write_builtin(
        &mut card,
        schema,
        &json!({"plan_id": 3, "_v": 9, "colour": "red", "lane": 4}),
    )
    .unwrap_err();
    assert_eq!(
        field_errors(err),
        [
            (
                "/fields/plan/_v".to_owned(),
                FieldReason::VersionNotWritable
            ),
            ("/fields/plan/colour".to_owned(), FieldReason::Unknown),
            (
                "/fields/plan/lane".to_owned(),
                FieldReason::WrongType {
                    expected: FieldType::Scalar(ScalarType::String)
                }
            ),
            (
                "/fields/plan/plan_id".to_owned(),
                FieldReason::ServerManaged
            ),
        ]
    );
}

#[test]
fn archived_at_and_claims_are_server_managed() {
    let mut card = Card::new(1, "C1", "Card");
    let err = write_builtin(
        &mut card,
        builtin_schema("lifecycle").unwrap(),
        &json!({"archived_at": "2026-01-01T00:00:00Z"}),
    )
    .unwrap_err();
    assert_eq!(
        field_errors(err),
        [(
            "/fields/lifecycle/archived_at".to_owned(),
            FieldReason::ServerManaged
        )]
    );
    let err = write_builtin(
        &mut card,
        builtin_schema("workflow").unwrap(),
        &json!({"claim_hash": "x"}),
    )
    .unwrap_err();
    assert_eq!(
        field_errors(err),
        [(
            "/fields/workflow/claim_hash".to_owned(),
            FieldReason::ServerManaged
        )]
    );
}

#[test]
fn audit_is_never_written_by_a_request() {
    let mut card = Card::new(1, "C1", "Card");
    let err = write_builtin(
        &mut card,
        builtin_schema("audit").unwrap(),
        &json!({"updated_by": "me"}),
    )
    .unwrap_err();
    assert_eq!(
        field_errors(err),
        [(
            "/fields/audit/updated_by".to_owned(),
            FieldReason::ServerManaged
        )]
    );
}

#[test]
fn a_builtin_schema_cannot_be_cleared_whole() {
    let mut card = card_with("workflow", json!({"_v": 1, "state": "todo"}));
    let schema = builtin_schema("workflow").unwrap();
    for request in [json!(null), json!("x")] {
        let err = write_builtin(&mut card, schema, &request).unwrap_err();
        assert_eq!(
            field_errors(err),
            [("/fields/workflow".to_owned(), FieldReason::NotAnObject)]
        );
    }
}

#[test]
fn note_is_limited_to_200_characters() {
    let mut card = card_with("workflow", json!({"_v": 1, "state": "todo"}));
    let schema = builtin_schema("workflow").unwrap();
    write_builtin(&mut card, schema, &json!({"note": "字".repeat(200)})).unwrap();
    let err = write_builtin(&mut card, schema, &json!({"note": "字".repeat(201)})).unwrap_err();
    assert_eq!(
        field_errors(err),
        [(
            "/fields/workflow/note".to_owned(),
            FieldReason::TooLong { max: 200 }
        )]
    );
}
