use std::collections::BTreeMap;

use cardplan_core::card::Card;
use cardplan_core::content::{
    ContentDecision, ContentError, EditInput, EditRequest, MergeTarget, edit,
};
use cardplan_core::error::Error;
use cardplan_core::module::{
    Caller, Edge, LinkEnd, LinkGraph, LinkKind, PlanSettings, RECORD_DECISION, RefReads, Registry,
    TypeConfig, Writer,
};
use cardplan_core::schema::{DataSchema, Layer, SchemaDef, merge};
use cardplan_core::workflow::{PlanWorkflows, RuleDef, StateClass, Workflow};
use serde_json::{Map, Value, json};

fn types() -> TypeConfig {
    TypeConfig::parse(
        &json!({"types": {
            "code": {"schemas": ["extra"], "finish_targets": ["decide"]},
            "decide": {},
            "plain": {},
            "noted": {"schemas": ["note"]}
        }}),
        &[],
    )
    .unwrap()
}

fn schema(name: &str, body: Value) -> DataSchema {
    let def = SchemaDef::parse(&body, Layer::Project, &[]).unwrap();
    merge(name, Some(&def), None).unwrap()
}

fn end(id: i64, ty: &str, state: &str) -> LinkEnd {
    LinkEnd {
        id,
        state: state.into(),
        class: Workflow::deferrable().class_of(state).unwrap(),
        archived: false,
        merged: false,
        type_name: Some(ty.into()),
        finish_targets: None,
        valid_decision: None,
    }
}

/// Card 1 of type `code` in `todo`, with `extra.model` set and a start link to card 7.
fn card() -> Card {
    let mut card = Card::new(1, "A1", "Old");
    card.fields = json!({
        "plan": {"_v": 1, "project_id": 1, "plan_id": 10},
        "type": {"_v": 1, "name": "code"},
        "workflow": {"_v": 1, "state": "todo"},
        "lifecycle": {"_v": 1},
        "links": {"_v": 1, "items": [{"to": 7, "kind": "start"}]},
        "extra": {"_v": 2, "model": "m1"}
    })
    .as_object()
    .unwrap()
    .clone();
    card
}

struct World {
    owner: bool,
    card: Card,
    workflows: PlanWorkflows,
    types: TypeConfig,
    plan: PlanSettings,
    links: LinkGraph,
    schemas: Vec<DataSchema>,
    history: bool,
    force: bool,
    merge_chain: Vec<(i64, i64)>,
    /// Cards whose plan is archived.
    archived_plans: Vec<i64>,
}

impl World {
    fn new() -> World {
        World {
            owner: true,
            card: card(),
            workflows: PlanWorkflows {
                default: Workflow::deferrable(),
                types: BTreeMap::from([("decide".into(), Workflow::deferrable_decide())]),
            },
            types: types(),
            plan: PlanSettings {
                lanes: vec!["l1".into()],
                phases: vec![],
            },
            links: LinkGraph {
                ends: vec![
                    end(7, "plain", "todo"),
                    end(8, "decide", "todo"),
                    end(9, "plain", "todo"),
                ],
                ..LinkGraph::default()
            },
            schemas: vec![
                schema(
                    "extra",
                    json!({"properties": {"model": {"type": "string", "x-indexed": true},
                                          "n": {"type": "integer"}}}),
                ),
                schema(
                    "note",
                    json!({"properties": {"text": {"type": "string"}}, "required": ["text"]}),
                ),
            ],
            history: false,
            force: false,
            merge_chain: vec![],
            archived_plans: vec![],
        }
    }

    fn run(
        &self,
        title: Option<&str>,
        fields: Value,
        if_version: Value,
    ) -> Result<ContentDecision, ContentError> {
        let Value::Object(fields) = fields else {
            panic!("fields must be an object")
        };
        let if_version: BTreeMap<String, u64> = serde_json::from_value(if_version).unwrap();
        // As the server finds it: a card of the project.
        let merge_target = fields
            .get("lifecycle")
            .and_then(|l| l.get("merged_into"))
            .and_then(Value::as_i64)
            .and_then(|id| self.links.ends.iter().find(|e| e.id == id))
            .map(|e| MergeTarget {
                id: e.id,
                archived: e.archived,
                plan_archived: self.archived_plans.contains(&e.id),
            });
        let request = EditRequest {
            title: title.map(Into::into),
            fields,
            if_version,
            force: self.force,
        };
        let input = EditInput {
            writer: Writer {
                caller: if self.owner {
                    Caller::Owner
                } else {
                    Caller::Session
                },
                actor: "owner",
                now: "t",
                write_id: "w1",
            },
            workflows: &self.workflows,
            types: &self.types,
            plan: &self.plan,
            decisions: None,
            groups: None,
            links: &self.links,
            refs: &RefReads::default(),
            schemas: &self.schemas,
            decision_history: self.history,
            merge_target,
            merge_chain: &self.merge_chain,
        };
        edit(
            &Registry::new(vec![], &[]).unwrap(),
            &input,
            &self.card,
            &request,
        )
    }

    fn refused(&self, fields: Value, if_version: Value) -> (&'static str, Option<String>) {
        match self.run(None, fields, if_version) {
            Ok(d) => panic!("expected a refusal, got {d:?}"),
            Err(ContentError::Invalid(Error::FieldInvalid(errors))) => {
                ("field_invalid", errors.first().map(|e| e.path.clone()))
            }
            Err(ContentError::Rejected(r)) => (r.code, r.detail.clone()),
            Err(e) => (e.code(), None),
        }
    }
}

#[test]
fn only_the_owner_edits() {
    let mut world = World::new();
    world.owner = false;
    let err = world
        .run(Some("New"), json!({}), json!({"title": 1}))
        .unwrap_err();
    assert_eq!(err, ContentError::OutOfScope);
}

#[test]
fn named_keys_need_a_matching_if_version() {
    let world = World::new();
    match world.run(
        Some("New"),
        json!({"plan": {"lane": "l1"}}),
        json!({"plan": 1}),
    ) {
        Err(ContentError::Invalid(Error::IfVersionMissing(keys))) => assert_eq!(keys, ["title"]),
        other => panic!("{other:?}"),
    }
    // A key the request names is compared even when its value does not change.
    match world.run(None, json!({"extra": {"model": "m1"}}), json!({"extra": 1})) {
        Err(ContentError::Invalid(Error::VersionConflict(found))) => {
            assert_eq!((found[0].expected, found[0].actual), (1, 2));
        }
        other => panic!("{other:?}"),
    }
    // Known keys the request does not change are ignored; unknown ones are refused.
    let d = world
        .run(Some("New"), json!({}), json!({"title": 1, "links": 99}))
        .unwrap();
    assert_eq!(d.card.title, "New");
    assert!(matches!(
        world.run(Some("New"), json!({}), json!({"title": 1, "nope": 1})),
        Err(ContentError::Invalid(Error::IfVersionUnknown(_)))
    ));
}

#[test]
fn only_changed_keys_get_new_versions() {
    let world = World::new();
    let d = world
        .run(
            Some("Old"),
            json!({"extra": {"model": "m1"}, "plan": {"lane": "l1"}}),
            json!({"title": 1, "extra": 2, "plan": 1}),
        )
        .unwrap();
    assert_eq!(d.versions, BTreeMap::from([("plan".into(), 2)]));
    assert_eq!(d.card.title_v, 1);
}

#[test]
fn data_schemas_are_replaced_whole_and_built_ins_merge() {
    let world = World::new();
    let d = world
        .run(
            None,
            json!({"extra": {"n": 3}, "plan": {"lane": "l1"}}),
            json!({"extra": 2, "plan": 1}),
        )
        .unwrap();
    assert_eq!(d.card.fields["extra"], json!({"_v": 3, "n": 3}));
    assert_eq!(
        d.card.fields["plan"],
        json!({"_v": 2, "project_id": 1, "plan_id": 10, "lane": "l1"})
    );
    // null clears a built-in field, and a data schema as a whole.
    let world = World {
        card: d.card,
        ..World::new()
    };
    let d = world
        .run(
            None,
            json!({"extra": null, "plan": {"lane": null}}),
            json!({"extra": 3, "plan": 2}),
        )
        .unwrap();
    assert_eq!(d.card.fields["extra"], json!({"_v": 4}));
    assert!(d.card.fields["plan"].get("lane").is_none());
    assert_eq!(
        d.versions,
        BTreeMap::from([("extra".into(), 4), ("plan".into(), 3)])
    );
}

#[test]
fn server_written_and_unknown_keys_are_refused() {
    let world = World::new();
    for (fields, path) in [
        (json!({"workflow": {"state": "doing"}}), "/fields/workflow"),
        (
            json!({"lifecycle": {"archived_at": "x"}}),
            "/fields/lifecycle/archived_at",
        ),
        (json!({"audit": {}}), "/fields/audit"),
        (json!({"code": {"value": "A2"}}), "/fields/code"),
        (json!({"plan": {"plan_id": 2}}), "/fields/plan/plan_id"),
        (json!({"plan": null}), "/fields/plan"),
        (json!({"links": {"items": null}}), "/fields/links/items"),
        (json!({"note": {"text": "t"}}), "/fields/note"),
        (json!({"extra": {"_v": 9}}), "/fields/extra/_v"),
        (json!({"extra": {"n": "x"}}), "/fields/extra/n"),
        (json!({"plan": {"lane": "l9"}}), "/fields/plan/lane"),
    ] {
        let mut keys = Map::new();
        for k in fields.as_object().unwrap().keys() {
            keys.insert(
                k.clone(),
                json!(world.card.versions().get(k).copied().unwrap_or(0)),
            );
        }
        assert_eq!(
            world.refused(fields.clone(), Value::Object(keys)),
            ("field_invalid", Some(path.into())),
            "{fields}"
        );
    }
}

#[test]
fn links_follow_the_link_rules() {
    let mut world = World::new();
    world.links.ends.push(LinkEnd {
        archived: true,
        ..end(5, "plain", "todo")
    });
    let links = |items: Value| json!({"links": {"items": items}});
    let v = json!({"links": 1});
    assert_eq!(
        world.refused(links(json!([{"to": 6, "kind": "start"}])), v.clone()),
        ("field_invalid", Some("/fields/links/items/0/to".into()))
    );
    assert_eq!(
        world
            .refused(links(json!([{"to": 5, "kind": "start"}])), v.clone())
            .0,
        "card_archived"
    );
    assert_eq!(
        world
            .refused(links(json!([{"to": 9, "kind": "finish"}])), v.clone())
            .0,
        "link_target_invalid"
    );
    world.links.reachable = vec![Edge {
        from: 9,
        to: 1,
        kind: LinkKind::Start,
    }];
    assert_eq!(
        world
            .refused(links(json!([{"to": 9, "kind": "start"}])), v.clone())
            .0,
        "link_cycle"
    );
    // Removing every link and keeping an old link to an archived card are fine.
    let d = world.run(None, links(json!([])), v).unwrap();
    assert_eq!(d.card.fields["links"], json!({"_v": 2, "items": []}));
}

#[test]
fn a_type_change_must_drop_the_old_data_and_fit_the_new_type() {
    let world = World::new();
    assert_eq!(
        world.refused(json!({"type": {"name": "plain"}}), json!({"type": 1})),
        ("field_invalid", Some("/fields/extra".into()))
    );
    let d = world
        .run(
            None,
            json!({"type": {"name": "plain"}, "extra": null}),
            json!({"type": 1, "extra": 2}),
        )
        .unwrap();
    assert_eq!(d.card.fields["extra"], json!({"_v": 3}));
    // The new type's required data is checked on the whole card.
    assert_eq!(
        world
            .refused(
                json!({"type": {"name": "noted"}, "extra": null}),
                json!({"type": 1, "extra": 2})
            )
            .0,
        "field_invalid"
    );
    let d = world
        .run(
            None,
            json!({"type": {"name": "noted"}, "extra": null, "note": {"text": "t"}}),
            json!({"type": 1, "extra": 2, "note": 0}),
        )
        .unwrap();
    assert_eq!(d.card.fields["note"], json!({"_v": 1, "text": "t"}));
    assert_eq!(
        world.refused(
            json!({"type": {"name": "nope"}, "extra": {"n": 1}}),
            json!({"type": 1, "extra": 2})
        ),
        ("field_invalid", Some("/fields/type/name".into()))
    );
    // `{}` clears as `null` does.
    let d = world
        .run(
            None,
            json!({"type": {"name": "plain"}, "extra": {}}),
            json!({"type": 1, "extra": 2}),
        )
        .unwrap();
    assert_eq!(d.card.fields["extra"], json!({"_v": 3}));
    // An unknown type is what is wrong, whatever data comes with it and whatever the
    // card's state.
    let mut world = World::new();
    world.card.fields["workflow"] = json!({"_v": 2, "state": "doing"});
    assert_eq!(
        world.refused(json!({"type": {"name": "nope"}}), json!({"type": 1})),
        ("field_invalid", Some("/fields/type/name".into()))
    );
    assert_eq!(
        world.refused(
            json!({"type": {"name": "nope"}, "note": {"text": "t"}}),
            json!({"type": 1, "note": 0})
        ),
        ("field_invalid", Some("/fields/type/name".into()))
    );
    // Even with ifVersion short of what the write names.
    assert_eq!(
        world.refused(
            json!({"type": {"name": "nope"}, "note": {"text": "t"}}),
            json!({"type": 1})
        ),
        ("field_invalid", Some("/fields/type/name".into()))
    );
    // A card whose stored type is gone takes no data rather than dropping it unsaid.
    let mut world = World::new();
    world.card.fields["type"] = json!({"_v": 1, "name": "gone"});
    assert_eq!(
        world.refused(json!({"extra": {"model": "m2"}}), json!({"extra": 1})),
        ("field_invalid", Some("/fields/extra".into()))
    );
    // Leaving it for a known type still has to clear what that type does not apply.
    assert_eq!(
        world.refused(json!({"type": {"name": "plain"}}), json!({"type": 1})),
        ("field_invalid", Some("/fields/extra".into()))
    );
    // An unknown type comes before a server-written key.
    let world = World::new();
    assert_eq!(
        world.refused(
            json!({"type": {"name": "nope"}, "workflow": {"state": "x"}}),
            json!({"type": 1})
        ),
        ("field_invalid", Some("/fields/type/name".into()))
    );
}

#[test]
fn a_type_is_locked_outside_the_open_class_or_with_decision_history() {
    let change = json!({"type": {"name": "plain"}, "extra": null});
    let v = json!({"type": 1, "extra": 2});
    let mut world = World::new();
    world.card.fields["workflow"] = json!({"_v": 2, "state": "doing"});
    assert_eq!(world.refused(change.clone(), v.clone()).0, "type_locked");
    let mut world = World::new();
    world.history = true;
    assert_eq!(world.refused(change, v).0, "type_locked");

    // A decision card that finish links point at keeps recording decisions.
    let mut world = World::new();
    world.card.fields["type"] = json!({"_v": 1, "name": "decide"});
    world.card.fields.remove("extra");
    world.links.incoming = vec![Edge {
        from: 9,
        to: 1,
        kind: LinkKind::Finish,
    }];
    let to_plain = json!({"type": {"name": "plain"}});
    assert_eq!(
        world.refused(to_plain.clone(), json!({"type": 1})).0,
        "type_locked"
    );
    world.links.incoming.clear();
    world.run(None, to_plain, json!({"type": 1})).unwrap();

    // A merged card never becomes a decision card.
    let mut world = World::new();
    world.card.fields["lifecycle"] = json!({"_v": 2, "merged_into": 7});
    assert_eq!(
        world
            .refused(
                json!({"type": {"name": "decide"}, "extra": null}),
                json!({"type": 1, "extra": 2})
            )
            .0,
        "type_locked"
    );
}

#[test]
fn a_type_change_rechecks_finish_links_into_the_card() {
    let mut world = World::new();
    world.links.ends.push(LinkEnd {
        finish_targets: Some(vec!["code".into()]),
        ..end(9, "code", "todo")
    });
    world
        .links
        .ends
        .retain(|e| !(e.id == 9 && e.finish_targets.is_none()));
    world.links.incoming = vec![Edge {
        from: 9,
        to: 1,
        kind: LinkKind::Finish,
    }];
    assert_eq!(
        world
            .refused(
                json!({"type": {"name": "plain"}, "extra": null}),
                json!({"type": 1, "extra": 2})
            )
            .0,
        "link_target_invalid"
    );
}

fn merge_to(to: Value) -> Value {
    json!({"lifecycle": {"merged_into": to}})
}

#[test]
fn a_card_merges_into_another_and_back() {
    let world = World::new();
    let d = world
        .run(None, merge_to(json!(7)), json!({"lifecycle": 1}))
        .unwrap();
    assert_eq!(
        d.card.fields["lifecycle"],
        json!({"_v": 2, "merged_into": 7})
    );
    assert_eq!(d.versions, BTreeMap::from([("lifecycle".to_owned(), 2)]));
    assert!(
        d.index_rows
            .iter()
            .any(|r| r.path == "lifecycle.merged_into" && r.value == json!(7))
    );

    // Unmerging an open card leaves its workflow alone.
    let mut world = World::new();
    world.card.fields["lifecycle"] = json!({"_v": 2, "merged_into": 7});
    let d = world
        .run(None, merge_to(Value::Null), json!({"lifecycle": 2}))
        .unwrap();
    assert_eq!(d.card.fields["lifecycle"], json!({"_v": 3}));
    assert_eq!(d.versions, BTreeMap::from([("lifecycle".to_owned(), 3)]));
}

#[test]
fn a_merge_target_is_another_card_off_any_merge_cycle() {
    let mut world = World::new();
    let at = Some("/fields/lifecycle/merged_into".to_owned());
    for to in [json!(1), json!(99)] {
        assert_eq!(
            world.refused(merge_to(to), json!({"lifecycle": 1})),
            ("field_invalid", at.clone())
        );
    }
    // 7 is merged into 9, and 9 into this card.
    world.merge_chain = vec![(7, 9), (9, 1)];
    assert_eq!(
        world.refused(merge_to(json!(7)), json!({"lifecycle": 1})),
        ("field_invalid", at.clone())
    );
    world.merge_chain = vec![(7, 9)];
    world
        .run(None, merge_to(json!(7)), json!({"lifecycle": 1}))
        .unwrap();
    // The archive time stays the server's.
    assert_eq!(
        world.refused(
            json!({"lifecycle": {"archived_at": "2026-12-11T00:00:00.000Z"}}),
            json!({"lifecycle": 1})
        ),
        (
            "field_invalid",
            Some("/fields/lifecycle/archived_at".into())
        )
    );
}

#[test]
fn decision_cards_and_archived_targets_take_no_merge() {
    let mut world = World::new();
    world.card.fields["type"] = json!({"_v": 1, "name": "decide"});
    world.card.fields.remove("extra");
    assert_eq!(
        world.refused(merge_to(json!(7)), json!({"lifecycle": 1})),
        (
            "field_invalid",
            Some("/fields/lifecycle/merged_into".into())
        )
    );

    let mut world = World::new();
    world.links.ends[0].archived = true;
    assert_eq!(
        world.refused(merge_to(json!(7)), json!({"lifecycle": 1})).0,
        "card_archived"
    );
}

#[test]
fn a_card_whose_workflow_records_decisions_takes_no_merge() {
    let mut world = World::new();
    let mut def = world.workflows.default.to_def();
    let done = def.states.iter_mut().find(|s| s.key == "done").unwrap();
    done.rules.push(RuleDef {
        rule: RECORD_DECISION.into(),
        settings: Default::default(),
    });
    world.workflows = Workflow::new(def).unwrap().into();
    assert_eq!(
        world.refused(merge_to(json!(7)), json!({"lifecycle": 1})),
        (
            "field_invalid",
            Some("/fields/lifecycle/merged_into".into())
        )
    );
}

#[test]
fn merging_an_active_card_needs_force_and_clears_its_claim() {
    let mut world = World::new();
    world.card.fields["workflow"] =
        json!({"_v": 4, "state": "doing", "claim_hash": "h", "claimed_at": "t"});
    assert_eq!(
        world.refused(merge_to(json!(7)), json!({"lifecycle": 1})).0,
        "card_active"
    );
    world.force = true;
    let d = world
        .run(None, merge_to(json!(7)), json!({"lifecycle": 1}))
        .unwrap();
    assert_eq!(
        d.card.fields["workflow"],
        json!({"_v": 5, "state": "doing"})
    );
    assert_eq!(
        d.versions,
        BTreeMap::from([("lifecycle".to_owned(), 2), ("workflow".to_owned(), 5)])
    );
    // A card with no claim still gets a new workflow version.
    world.card.fields["workflow"] = json!({"_v": 4, "state": "doing"});
    let d = world
        .run(None, merge_to(json!(7)), json!({"lifecycle": 1}))
        .unwrap();
    assert_eq!(d.card.fields["workflow"]["_v"], json!(5));
}

#[test]
fn unmerging_an_active_card_returns_it_to_the_start() {
    let mut world = World::new();
    world.card.fields["workflow"] = json!({"_v": 4, "state": "review"});
    world.card.fields["lifecycle"] = json!({"_v": 2, "merged_into": 9});
    let d = world
        .run(None, merge_to(Value::Null), json!({"lifecycle": 2}))
        .unwrap();
    assert_eq!(d.card.fields["workflow"]["state"], "todo");
    assert_eq!(d.card.fields["workflow"]["_v"], json!(5));

    // Back in sight and unfinished, it cannot wait on an archived, unfinished card.
    world.links.ends[0].archived = true;
    assert_eq!(
        world
            .refused(merge_to(Value::Null), json!({"lifecycle": 2}))
            .0,
        "card_archived"
    );
}

#[test]
fn unmerging_an_archived_card_keeps_waiting_cards_in_mind() {
    let mut world = World::new();
    world.card.fields["lifecycle"] =
        json!({"_v": 3, "merged_into": 9, "archived_at": "2026-12-11T00:00:00.000Z"});
    world.links.incoming = vec![Edge {
        from: 8,
        to: 1,
        kind: LinkKind::Start,
    }];
    assert_eq!(
        world
            .refused(merge_to(Value::Null), json!({"lifecycle": 3}))
            .0,
        "still_depended"
    );
    world.links.incoming.clear();
    world
        .run(None, merge_to(Value::Null), json!({"lifecycle": 3}))
        .unwrap();
}

#[test]
fn a_merged_card_moves_to_another_target_under_the_same_rules() {
    let mut world = World::new();
    world.card.fields["lifecycle"] = json!({"_v": 2, "merged_into": 7});
    world.links.ends[2].archived = true;
    assert_eq!(
        world.refused(merge_to(json!(9)), json!({"lifecycle": 2})).0,
        "card_archived"
    );
    world.links.ends[2].archived = false;
    // A loop already stored further along does not hang the check.
    world.merge_chain = vec![(9, 8), (8, 9)];
    let d = world
        .run(None, merge_to(json!(9)), json!({"lifecycle": 2}))
        .unwrap();
    assert_eq!(d.card.fields["lifecycle"]["merged_into"], json!(9));
    // Unmerging while becoming a decision card is one write.
    let d = world
        .run(
            None,
            json!({"lifecycle": {"merged_into": null}, "type": {"name": "decide"}, "extra": null}),
            json!({"lifecycle": 2, "type": 1, "extra": 2}),
        )
        .unwrap();
    assert_eq!(d.card.fields["type"]["name"], "decide");
}

#[test]
fn a_card_never_merges_into_itself_and_forced_merges_say_so() {
    let mut world = World::new();
    world.links.ends.push(end(1, "code", "todo"));
    assert_eq!(
        world.refused(merge_to(json!(1)), json!({"lifecycle": 1})),
        (
            "field_invalid",
            Some("/fields/lifecycle/merged_into".into())
        )
    );
    // A workflow stored without a version moves to version 1.
    let mut world = World::new();
    world.card.fields["workflow"] = json!({"state": "doing"});
    world.force = true;
    let d = world
        .run(None, merge_to(json!(7)), json!({"lifecycle": 1}))
        .unwrap();
    assert_eq!(d.card.fields["workflow"]["_v"], json!(1));
    assert!(d.forced);
    // A stored number counts as merged, whatever its form.
    let mut world = World::new();
    world.card.fields["lifecycle"] = json!({"_v": 2, "merged_into": 7.0});
    world.card.fields["workflow"] = json!({"_v": 4, "state": "doing"});
    let d = world
        .run(None, merge_to(Value::Null), json!({"lifecycle": 2}))
        .unwrap();
    assert_eq!(d.card.fields["workflow"]["state"], "todo");
    assert!(!d.forced);
}

#[test]
fn a_merged_active_card_moves_without_force_and_the_same_target_is_no_change() {
    let mut world = World::new();
    world.card.fields["workflow"] = json!({"_v": 5, "state": "doing"});
    world.card.fields["lifecycle"] = json!({"_v": 2, "merged_into": 7.0});
    let d = world
        .run(None, merge_to(json!(9)), json!({"lifecycle": 2}))
        .unwrap();
    assert_eq!(d.versions, BTreeMap::from([("lifecycle".to_owned(), 3)]));
    assert!(!d.forced);
    // Sending the stored target again in another number form is no merge: the merge
    // rules stay out of it (the built-in write still stores the new form).
    world.links.ends[0].archived = true;
    let d = world
        .run(None, merge_to(json!(7)), json!({"lifecycle": 2}))
        .unwrap();
    assert!(!d.versions.contains_key("workflow"), "{:?}", d.versions);
    assert_eq!(d.card.fields["workflow"]["_v"], json!(5));
}

#[test]
fn a_card_in_an_archived_plan_takes_no_merge() {
    let mut world = World::new();
    world.archived_plans = vec![7];
    assert_eq!(
        world.refused(merge_to(json!(7)), json!({"lifecycle": 1})).0,
        "plan_archived"
    );
}

/// The deferrable workflow with its states' keys and classes changed by `edit`, no moves.
fn own(edit: impl FnOnce(&mut cardplan_core::workflow::WorkflowDef)) -> Workflow {
    let mut def = Workflow::deferrable().to_def();
    def.name = "own".into();
    def.transitions.clear();
    edit(&mut def);
    Workflow::new(def).unwrap()
}

fn to_plain() -> Value {
    json!({"type": {"name": "plain"}, "extra": null})
}

fn plain_follows(workflow: Workflow) -> World {
    let mut world = World::new();
    world.workflows.types = BTreeMap::from([("plain".into(), workflow)]);
    world
}

#[test]
fn a_type_change_keeps_the_state_the_new_workflow_has_in_the_same_class() {
    let world = plain_follows(own(|_| {}));
    let d = world
        .run(None, to_plain(), json!({"type": 1, "extra": 2}))
        .unwrap();
    assert_eq!(d.card.fields["workflow"], json!({"_v": 1, "state": "todo"}));
    assert!(!d.versions.contains_key("workflow"));
}

#[test]
fn a_type_change_starts_the_card_again_when_the_new_workflow_lacks_its_state() {
    let renamed = own(|def| {
        def.states[0].key = "new".into();
        def.initial = "new".into();
    });
    // The same key in another class is not the same state, a done one included.
    let reclassed = own(|def| {
        def.states[0].key = "new".into();
        def.initial = "new".into();
        let done = def.states.iter_mut().find(|s| s.key == "done").unwrap();
        done.key = "todo".into();
        assert_eq!(done.class, StateClass::Done);
        done.rules.push(RuleDef {
            rule: RECORD_DECISION.into(),
            settings: Default::default(),
        });
    });
    for workflow in [renamed, reclassed] {
        let world = plain_follows(workflow);
        let versions = json!({"type": 1, "extra": 2, "workflow": 1});
        let d = world.run(None, to_plain(), versions).unwrap();
        assert_eq!(d.card.fields["workflow"]["state"], "new");
        assert_eq!(d.versions["workflow"], 2);
        // A workflow version sent with the new type is checked.
        let stale = json!({"type": 1, "extra": 2, "workflow": 9});
        let err = world.run(None, to_plain(), stale).unwrap_err();
        assert_eq!(err.code(), "version_conflict");
    }
}

#[test]
fn the_old_workflow_tells_whether_a_card_may_change_its_type() {
    // `doing` is active in the card's workflow, whatever the new one makes of it.
    let mut world = plain_follows(own(|def| {
        let doing = def.states.iter_mut().find(|s| s.key == "doing").unwrap();
        doing.class = StateClass::Open;
    }));
    world.card.fields["workflow"] = json!({"_v": 1, "state": "doing"});
    let (code, _) = world.refused(to_plain(), json!({"type": 1, "extra": 2}));
    assert_eq!(code, "type_locked");
}

#[test]
fn a_merged_card_may_leave_a_workflow_that_records_decisions_but_not_enter_one() {
    let records = || Workflow::deferrable_decide();
    let mut world = plain_follows(records());
    world.card.fields["lifecycle"] = json!({"_v": 1, "merged_into": 7});
    let v = json!({"type": 1, "extra": 2});
    assert_eq!(world.refused(to_plain(), v.clone()).0, "type_locked");
    world.workflows = PlanWorkflows {
        default: Workflow::deferrable(),
        types: BTreeMap::from([("code".into(), records())]),
    };
    world.run(None, to_plain(), v).unwrap();
}

#[test]
fn a_finish_target_keeps_the_workflow_that_records_its_decision() {
    let mut world = World::new();
    world.workflows.types = BTreeMap::from([("code".into(), Workflow::deferrable_decide())]);
    world.links.incoming = vec![Edge {
        from: 9,
        to: 1,
        kind: LinkKind::Finish,
    }];
    let (code, _) = world.refused(to_plain(), json!({"type": 1, "extra": 2}));
    assert_eq!(code, "type_locked");
}
