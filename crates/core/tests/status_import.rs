//! `status::import`: a source status written as it is, with no claim and none of the
//! transition, readiness, gate or PR checks.

use cardplan_core::card::Card;
use cardplan_core::module::{
    Caller, Effect, LinkEnd, LinkGraph, RefReads, Registry, TypeConfig, Writer,
};
use cardplan_core::schema::DataSchema;
use cardplan_core::status::{
    Auth, ClaimKeys, ImportedStatus, StatusDecision, StatusError, StatusInput, import,
};
use cardplan_core::workflow::{StateClass, Workflow};
use serde_json::json;

fn types() -> TypeConfig {
    TypeConfig::parse(
        &json!({"types": {
            "code": {},
            "decide": {},
        }}),
        &[],
    )
    .unwrap()
}

/// Card 1 of type `ty`, still in `todo`, starting after card 2.
fn card(ty: &str) -> Card {
    let mut card = Card::new(1, "C1", "Pick a store");
    card.fields.insert(
        "plan".into(),
        json!({"_v": 1, "project_id": 1, "plan_id": 10}),
    );
    card.fields
        .insert("type".into(), json!({"_v": 1, "name": ty}));
    card.fields
        .insert("workflow".into(), json!({"_v": 1, "state": "todo"}));
    card.fields.insert("lifecycle".into(), json!({"_v": 1}));
    card.fields.insert(
        "links".into(),
        json!({"_v": 1, "items": [{"to": 2, "kind": "start"}]}),
    );
    card
}

fn run(card: &Card, to: &str, note: &str) -> Result<StatusDecision, StatusError> {
    let workflow = match card.fields["type"]["name"].as_str() {
        Some("code") => Workflow::deferrable_pr(),
        _ => Workflow::deferrable_decide(),
    };
    let types = types();
    // The card it starts after is still open: the import does not check readiness.
    let links = LinkGraph {
        ends: vec![LinkEnd {
            id: 2,
            state: "todo".into(),
            class: StateClass::Open,
            archived: false,
            merged: false,
            type_name: Some("code".into()),
            finish_targets: None,
            valid_decision: None,
        }],
        ..LinkGraph::default()
    };
    let auth = Auth {
        token_valid: true,
        project_in_scope: true,
        plans: None,
    };
    let claims = ClaimKeys {
        presented: None,
        issue_id: "claim".into(),
        issue_hash: "hash".into(),
    };
    let data: Vec<&DataSchema> = vec![];
    let input = StatusInput {
        auth: &auth,
        card: Some(card),
        workflow: &workflow,
        types: &types,
        links: &links,
        refs: &RefReads::default(),
        writer: Writer {
            caller: Caller::Owner,
            actor: "owner",
            now: "2026-12-13T08:00:00.000Z",
            write_id: "w1",
        },
        plan: None,
        decisions: None,
        groups: None,
        data: &data,
        claims: &claims,
    };
    let status = ImportedStatus {
        to: to.into(),
        note: note.into(),
    };
    import(&Registry::new(vec![], &[]).unwrap(), &input, &status)
}

#[test]
fn an_active_source_state_is_written_without_a_claim_or_readiness() {
    let d = run(&card("code"), "doing", "Working on it.").unwrap();
    let workflow = &d.card.fields["workflow"];
    assert_eq!(workflow["state"], "doing");
    assert_eq!(workflow["note"], "Working on it.");
    assert!(workflow["claim_hash"].is_null(), "{workflow}");
    assert_eq!((d.claim_id, d.claim_hash), (None, None));
    let event = d.event.unwrap();
    assert_eq!(
        (event.from_state.as_str(), event.to_state.as_str()),
        ("todo", "doing")
    );
}

#[test]
fn review_without_a_pr_is_kept() {
    let d = run(&card("code"), "review", "").unwrap();
    assert_eq!(d.card.fields["workflow"]["state"], "review");
}

#[test]
fn a_done_decision_card_needs_a_note_and_records_it() {
    let refused = run(&card("decide"), "done", " ").unwrap_err();
    assert_eq!(refused.code(), "decision_empty");
    let d = run(&card("decide"), "done", "Use SQLite").unwrap();
    assert_eq!(
        d.effects,
        vec![Effect::RecordDecision {
            title: "Pick a store".into(),
            body: "Use SQLite".into(),
        }]
    );
}

#[test]
fn a_state_outside_the_workflow_or_an_archived_card_is_refused() {
    assert_eq!(
        run(&card("code"), "shipped", "").unwrap_err().code(),
        "field_invalid"
    );
    let mut archived = card("code");
    archived.fields.insert(
        "lifecycle".into(),
        json!({"_v": 1, "archived_at": "2026-12-01T00:00:00.000Z"}),
    );
    assert_eq!(
        run(&archived, "doing", "").unwrap_err().code(),
        "card_archived"
    );
}

#[test]
fn a_merged_card_takes_its_source_status() {
    let mut merged = card("code");
    merged
        .fields
        .insert("lifecycle".into(), json!({"_v": 1, "merged_into": 2}));
    let d = run(&merged, "done", "Folded into C2.").unwrap();
    assert_eq!(d.card.fields["workflow"]["state"], "done");
}
