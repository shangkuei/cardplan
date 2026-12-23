use std::collections::BTreeMap;

use cardplan_core::card::Card;
use cardplan_core::content::{
    ArchiveInput, ArchiveRequest, ContentDecision, ContentError, archive,
};
use cardplan_core::module::{
    Caller, Edge, LinkEnd, LinkGraph, LinkKind, PlanSettings, RefReads, Registry, TypeConfig,
    Writer,
};
use cardplan_core::schema::{DataSchema, Layer, SchemaDef, merge};
use cardplan_core::workflow::Workflow;
use serde_json::json;

const NOW: &str = "2026-12-11T10:00:00.000Z";

fn end(id: i64, state: &str) -> LinkEnd {
    LinkEnd {
        id,
        state: state.into(),
        class: Workflow::deferrable().class_of(state).unwrap(),
        archived: false,
        merged: false,
        type_name: Some("plain".into()),
        finish_targets: None,
        valid_decision: None,
    }
}

/// Card 1 in `todo`, with a start link to card 7.
fn card() -> Card {
    let mut card = Card::new(1, "A1", "A1");
    card.fields = json!({
        "plan": {"_v": 1, "project_id": 1, "plan_id": 10},
        "type": {"_v": 1, "name": "plain"},
        "workflow": {"_v": 3, "state": "todo"},
        "lifecycle": {"_v": 1},
        "links": {"_v": 1, "items": [{"to": 7, "kind": "start"}]}
    })
    .as_object()
    .unwrap()
    .clone();
    card
}

struct World {
    owner: bool,
    card: Card,
    workflow: Workflow,
    types: TypeConfig,
    plan: PlanSettings,
    links: LinkGraph,
    /// The data schemas the card's type applies.
    schemas: Vec<DataSchema>,
    /// A workflow version to send with the request, if any.
    workflow_v: Option<u64>,
}

impl World {
    fn new() -> World {
        World {
            owner: true,
            card: card(),
            workflow: Workflow::deferrable(),
            types: TypeConfig::parse(&json!({"types": {"plain": {}}}), &[]).unwrap(),
            plan: PlanSettings::default(),
            links: LinkGraph {
                ends: vec![end(7, "todo"), end(8, "todo")],
                ..LinkGraph::default()
            },
            schemas: vec![],
            workflow_v: None,
        }
    }

    fn run(&self, archived: bool, v: u64, force: bool) -> Result<ContentDecision, ContentError> {
        let input = ArchiveInput {
            writer: Writer {
                caller: if self.owner {
                    Caller::Owner
                } else {
                    Caller::Session
                },
                actor: "owner",
                now: NOW,
                write_id: "w1",
            },
            workflow: &self.workflow,
            types: &self.types,
            plan: &self.plan,
            decisions: None,
            groups: None,
            links: &self.links,
            refs: &RefReads::default(),
            schemas: &self.schemas,
        };
        let request = ArchiveRequest {
            archived,
            if_version: BTreeMap::from([("lifecycle".to_owned(), v)])
                .into_iter()
                .chain(self.workflow_v.map(|w| ("workflow".to_owned(), w)))
                .collect(),
            force,
        };
        archive(
            &Registry::new(vec![], &[]).unwrap(),
            &input,
            &self.card,
            &request,
        )
    }

    fn code(&self, archived: bool, v: u64, force: bool) -> &'static str {
        match self.run(archived, v, force) {
            Ok(d) => panic!("expected a refusal, got {d:?}"),
            Err(e) => e.code(),
        }
    }
}

#[test]
fn the_owner_archives_and_unarchives() {
    let mut world = World::new();
    let d = world.run(true, 1, false).unwrap();
    assert_eq!(
        d.card.fields["lifecycle"],
        json!({"_v": 2, "archived_at": NOW})
    );
    assert_eq!(d.versions, BTreeMap::from([("lifecycle".to_owned(), 2)]));

    world.card = d.card;
    let d = world.run(false, 2, false).unwrap();
    assert_eq!(d.card.fields["lifecycle"], json!({"_v": 3}));
    assert_eq!(d.card.fields["workflow"]["state"], "todo");

    world.owner = false;
    assert_eq!(world.code(true, 2, false), "out_of_scope");
}

#[test]
fn versions_are_checked_and_a_repeat_changes_nothing() {
    let mut world = World::new();
    assert_eq!(world.code(true, 5, false), "version_conflict");
    let d = world.run(false, 1, false).unwrap();
    assert!(d.versions.is_empty());
    world.card.fields["lifecycle"] = json!({"_v": 2, "archived_at": "t"});
    let d = world.run(true, 2, false).unwrap();
    assert!(d.versions.is_empty());
    assert_eq!(d.card.fields["lifecycle"]["archived_at"], "t");
}

#[test]
fn an_active_card_needs_force_and_comes_back_at_the_start() {
    let mut world = World::new();
    world.card.fields["workflow"] =
        json!({"_v": 3, "state": "doing", "claim_hash": "h", "claimed_at": "t"});
    assert_eq!(world.code(true, 1, false), "card_active");
    let d = world.run(true, 1, true).unwrap();
    assert!(d.forced);
    assert_eq!(
        d.card.fields["workflow"],
        json!({"_v": 4, "state": "doing"})
    );

    world.card = d.card;
    // Force has nothing to do on unarchive and is not reported.
    let d = world.run(false, 2, true).unwrap();
    assert_eq!(d.card.fields["workflow"], json!({"_v": 5, "state": "todo"}));
    assert!(!d.forced);

    // A done card keeps its state.
    let mut world = World::new();
    world.card.fields["workflow"] = json!({"_v": 3, "state": "done"});
    world.card.fields["lifecycle"] = json!({"_v": 2, "archived_at": "t"});
    let d = world.run(false, 2, false).unwrap();
    assert_eq!(d.card.fields["workflow"], json!({"_v": 3, "state": "done"}));
}

#[test]
fn waiting_cards_keep_an_unfinished_card_from_archive() {
    let mut world = World::new();
    world.links.incoming = vec![Edge {
        from: 8,
        to: 1,
        kind: LinkKind::Start,
    }];
    assert_eq!(world.code(true, 1, false), "still_depended");
    // A done card can be archived.
    world.card.fields["workflow"] = json!({"_v": 3, "state": "done"});
    world.run(true, 1, false).unwrap();
}

#[test]
fn an_unarchived_card_cannot_wait_on_an_archived_one() {
    let mut world = World::new();
    world.card.fields["lifecycle"] = json!({"_v": 2, "archived_at": "t"});
    world.links.ends[0].archived = true;
    assert_eq!(world.code(false, 2, false), "card_archived");
}

#[test]
fn a_merged_active_card_needs_no_force_and_keeps_its_state() {
    let mut world = World::new();
    world.card.fields["workflow"] = json!({"_v": 3, "state": "doing"});
    world.card.fields["lifecycle"] = json!({"_v": 2, "merged_into": 7});
    let d = world.run(true, 2, false).unwrap();
    assert!(!d.forced);
    world.card = d.card;
    let d = world.run(false, 3, false).unwrap();
    assert_eq!(
        d.card.fields["workflow"],
        json!({"_v": 3, "state": "doing"})
    );
}

#[test]
fn a_workflow_version_sent_is_checked() {
    let mut world = World::new();
    world.card.fields["workflow"] =
        json!({"_v": 3, "state": "doing", "claim_hash": "h", "claimed_at": "t"});
    world.workflow_v = Some(2);
    assert_eq!(world.code(true, 1, true), "version_conflict");
    world.workflow_v = Some(3);
    let d = world.run(true, 1, true).unwrap();
    assert_eq!(d.card.fields["workflow"]["_v"], 4);
}

#[test]
fn a_card_whose_data_no_longer_fits_its_schema_can_be_archived() {
    let def = SchemaDef::parse(
        &json!({"properties": {"level": {"type": "string", "enum": ["low"]}}}),
        Layer::Project,
        &[],
    )
    .unwrap();
    let mut w = World::new();
    w.schemas = vec![merge("info", Some(&def), None).unwrap()];
    w.card
        .fields
        .insert("info".into(), json!({"_v": 1, "level": "gone"}));
    assert!(w.run(true, 1, false).is_ok());
}
