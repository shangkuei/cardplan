//! `content::import`: a new card with the source's id, state, note and merge.

use cardplan_core::content::{ContentError, CreateInput, CreateRequest, Imported, import};
use cardplan_core::error::Error;
use cardplan_core::module::{
    Caller, LinkEnd, LinkGraph, PlanSettings, RefReads, Registry, TypeConfig, Writer,
};
use cardplan_core::workflow::Workflow;
use serde_json::{Value, json};

fn end(id: i64, state: &str) -> LinkEnd {
    LinkEnd {
        id,
        state: state.into(),
        class: Workflow::deferrable().class_of(state).unwrap(),
        archived: false,
        merged: false,
        type_name: Some("code".into()),
        finish_targets: None,
        valid_decision: None,
    }
}

fn run(fields: Value, imported: &Imported) -> Result<Value, ContentError> {
    let types = TypeConfig::parse(&json!({"types": {"code": {}}}), &[]).unwrap();
    let workflow = Workflow::deferrable();
    let plan = PlanSettings::default();
    let links = LinkGraph {
        ends: vec![end(5, "done"), end(6, "todo")],
        ..LinkGraph::default()
    };
    let input = CreateInput {
        writer: Writer {
            caller: Caller::Owner,
            actor: "owner",
            now: "t",
            write_id: "w1",
        },
        project_id: 1,
        plan_id: 10,
        workflows: &workflow.clone().into(),
        types: &types,
        plan: &plan,
        decisions: None,
        groups: None,
        links: &links,
        refs: &RefReads::default(),
        schemas: &[],
    };
    let Value::Object(fields) = fields else {
        panic!("fields must be an object")
    };
    let request = CreateRequest {
        code: "S2".into(),
        title: "Imported".into(),
        fields,
    };
    let registry = Registry::new(vec![], &[]).unwrap();
    import(&registry, &input, &request, imported).map(|d| Value::Object(d.card.fields))
}

fn imported(state: Option<&str>) -> Imported {
    Imported {
        id: 6,
        state: state.map(str::to_owned),
        note: "kept".into(),
        merged_into: Some(5),
    }
}

#[test]
fn the_source_state_note_and_merge_are_kept_without_a_claim() {
    let fields = run(
        json!({"type": {"name": "code"}, "links": {"items": [{"to": 5, "kind": "start"}]}}),
        &imported(Some("review")),
    )
    .unwrap();
    assert_eq!(fields["workflow"]["state"], "review");
    assert_eq!(fields["workflow"]["note"], "kept");
    assert!(fields["workflow"].get("claim_hash").is_none(), "{fields}");
    assert_eq!(fields["lifecycle"]["merged_into"], 5);

    let fresh = run(json!({"type": {"name": "code"}}), &imported(None)).unwrap();
    assert_eq!(fresh["workflow"]["state"], Workflow::deferrable().initial());
}

#[test]
fn a_state_outside_the_workflow_is_refused() {
    match run(json!({"type": {"name": "code"}}), &imported(Some("merged"))) {
        Err(ContentError::Invalid(Error::FieldInvalid(errors))) => {
            assert_eq!(errors[0].path, "/fields/workflow/state");
        }
        other => panic!("expected field_invalid, got {other:?}"),
    }
}

#[test]
fn the_card_cannot_link_to_its_own_import_id() {
    // Id 6 is the card itself.
    let refused = run(
        json!({"type": {"name": "code"}, "links": {"items": [{"to": 6, "kind": "start"}]}}),
        &imported(None),
    );
    assert!(refused.is_err(), "{refused:?}");
}

#[test]
fn a_long_note_or_a_merge_into_itself_or_outside_the_import_is_refused() {
    let mut long = imported(None);
    long.note = "x".repeat(201);
    let mut itself = imported(None);
    itself.merged_into = Some(6);
    let mut outside = imported(None);
    outside.merged_into = Some(999);
    for (case, path) in [
        (long, "/fields/workflow/note"),
        (itself, "/fields/lifecycle/merged_into"),
        (outside, "/fields/lifecycle/merged_into"),
    ] {
        match run(json!({"type": {"name": "code"}}), &case) {
            Err(ContentError::Invalid(Error::FieldInvalid(errors))) => {
                assert_eq!(errors[0].path, path);
            }
            other => panic!("expected field_invalid at {path}, got {other:?}"),
        }
    }
}
