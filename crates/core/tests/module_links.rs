use cardplan_core::card::Card;
use cardplan_core::error::{Error, FieldError, FieldReason};
use cardplan_core::module::{
    Blocked, Caller, Decided, Edge, HookError, IndexRow, Link, LinkEnd, LinkGraph, LinkKind,
    LinkedCard, Operation, PlanSettings, ReadSpec, RefReads, Registry, Reject, Source, TypeConfig,
    Write, Writer, blocks, builtin_schema, gates_open, links_of, write_builtin,
};
use cardplan_core::schema::{FieldType, ScalarType};
use cardplan_core::workflow::{StateClass, Workflow};
use serde_json::{Value, json};

use LinkKind::{Finish, Start};

fn types() -> TypeConfig {
    TypeConfig::parse(
        &json!({"types": {
            "code": {"finish_targets": ["decide"]},
            "decide": {"behaviours": ["decision_on_done"]},
            "plain": {},
            "solo": {"finish_targets": []}
        }}),
        &[],
    )
    .unwrap()
}

fn items(links: &[(i64, LinkKind)]) -> Value {
    let items: Vec<Value> = links
        .iter()
        .map(|(to, kind)| json!({"to": to, "kind": kind.as_str()}))
        .collect();
    json!(items)
}

/// Card 1 of type `ty` in `state` with `links`.
fn card(ty: &str, state: &str, links: &[(i64, LinkKind)]) -> Card {
    let mut card = Card::new(1, "C1", "Card");
    card.fields.insert(
        "plan".into(),
        json!({"_v": 1, "project_id": 1, "plan_id": 1}),
    );
    card.fields
        .insert("type".into(), json!({"_v": 1, "name": ty}));
    card.fields
        .insert("workflow".into(), json!({"_v": 1, "state": state}));
    card.fields.insert("lifecycle".into(), json!({"_v": 1}));
    if !links.is_empty() {
        card.fields
            .insert("links".into(), json!({"_v": 1, "items": items(links)}));
    }
    card
}

fn archived(mut card: Card) -> Card {
    card.fields.insert(
        "lifecycle".into(),
        json!({"_v": 2, "archived_at": "2026-12-01T00:00:00.000Z"}),
    );
    card
}

fn end(id: i64, ty: &str, state: &str) -> LinkEnd {
    let class = Workflow::deferrable().class_of(state).unwrap();
    LinkEnd {
        id,
        state: state.into(),
        class,
        archived: false,
        merged: false,
        type_name: Some(ty.into()),
        finish_targets: None,
        valid_decision: (ty == "decide").then_some(class == StateClass::Done),
    }
}

fn edge(from: i64, to: i64, kind: LinkKind) -> Edge {
    Edge { from, to, kind }
}

fn run(
    op: Operation,
    old: &Card,
    new: Card,
    graph: Option<&LinkGraph>,
) -> Result<Decided, HookError> {
    let registry = Registry::new(vec![], &[]).unwrap();
    let workflow = Workflow::deferrable();
    let types = types();
    let write = Write {
        op,
        source: Source::Normal,
        force: false,
        sent: &[],
        stored: old,
        writer: Writer {
            caller: Caller::Owner,
            actor: "owner",
            now: "t",
            write_id: "w1",
        },
        workflow: &workflow,
        stored_workflow: &workflow,
        types: &types,
        data: &[],
        plan: Some(&PlanSettings::default()),
        decisions: None,
        groups: None,
        links: graph,
        refs: &RefReads::default(),
    };
    registry.run(&write, new, || Ok(()))
}

fn rejected(result: Result<Decided, HookError>) -> Reject {
    match result {
        Err(HookError::Reject(r)) => r,
        other => panic!("expected a rejection, got {other:?}"),
    }
}

fn graph(ends: Vec<LinkEnd>, reachable: Vec<Edge>, incoming: Vec<Edge>) -> LinkGraph {
    LinkGraph {
        ends,
        reachable,
        incoming,
    }
}

// --- the schema ---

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
fn links_is_a_versioned_builtin_schema() {
    let schema = builtin_schema("links").unwrap();
    assert!(schema.versioned);
    let mut card = Card::new(1, "C1", "Card");
    write_builtin(
        &mut card,
        schema,
        &json!({"items": [{"to": 2, "kind": "start"}, {"to": 3, "kind": "finish"}]}),
    )
    .unwrap();
    assert_eq!(
        card.fields["links"],
        json!({"_v": 1, "items": [{"to": 2, "kind": "start"}, {"to": 3, "kind": "finish"}]})
    );
    assert_eq!(
        links_of(&card),
        [
            Link { to: 2, kind: Start },
            Link {
                to: 3,
                kind: Finish
            }
        ]
    );
    write_builtin(&mut card, schema, &json!({"items": []})).unwrap();
    assert_eq!(card.fields["links"], json!({"_v": 2, "items": []}));
    assert!(links_of(&card).is_empty());
}

#[test]
fn malformed_link_items_are_refused_at_their_path() {
    let schema = builtin_schema("links").unwrap();
    let mut card = Card::new(1, "C1", "Card");
    let err = write_builtin(
        &mut card,
        schema,
        &json!({"items": [
            {"to": "C2", "kind": "start"},
            {"to": 3, "kind": "after"},
            {"to": 4},
            7,
            {"to": 5, "kind": "start", "note": "x"},
            {"to": 6, "kind": 1}
        ]}),
    )
    .unwrap_err();
    assert_eq!(
        field_errors(err),
        [
            (
                "/fields/links/items/0/to".to_owned(),
                FieldReason::WrongType {
                    expected: FieldType::Scalar(ScalarType::Integer)
                }
            ),
            (
                "/fields/links/items/1/kind".to_owned(),
                FieldReason::NotInEnum
            ),
            (
                "/fields/links/items/2/kind".to_owned(),
                FieldReason::Required
            ),
            ("/fields/links/items/3".to_owned(), FieldReason::NotAnObject),
            (
                "/fields/links/items/4/note".to_owned(),
                FieldReason::Unknown
            ),
            (
                "/fields/links/items/5/kind".to_owned(),
                FieldReason::WrongType {
                    expected: FieldType::Scalar(ScalarType::String)
                }
            ),
        ]
    );
    assert!(card.fields.get("links").is_none());
}

#[test]
fn link_items_must_be_an_array_and_cannot_be_null() {
    let schema = builtin_schema("links").unwrap();
    let mut card = Card::new(1, "C1", "Card");
    for items in [json!(null), json!({"to": 2}), json!("C2")] {
        let err = write_builtin(&mut card, schema, &json!({ "items": items })).unwrap_err();
        assert_eq!(
            field_errors(err),
            [("/fields/links/items".to_owned(), FieldReason::NotAnArray)]
        );
    }
}

// --- link structure ---

#[test]
fn adding_a_link_that_closes_a_cycle_is_refused_with_its_path() {
    let old = card("plain", "todo", &[]);
    let new = card("plain", "todo", &[(2, Start)]);
    let g = graph(
        vec![end(2, "plain", "todo")],
        vec![
            edge(2, 3, Start),
            edge(3, 4, Finish),
            edge(3, 1, Finish),
            edge(4, 1, Start),
        ],
        vec![],
    );
    let reject = rejected(run(Operation::Links, &old, new, Some(&g)));
    assert_eq!(reject.code, "link_cycle");
    assert_eq!(reject.module, "links");
    assert_eq!(
        reject.path,
        [1, 2, 3, 1],
        "the shortest way back, start at both ends"
    );
}

#[test]
fn finish_and_start_links_count_alike_for_cycles() {
    let old = card("plain", "todo", &[]);
    let new = card("plain", "todo", &[(2, Finish)]);
    let g = graph(
        vec![end(2, "plain", "todo")],
        vec![edge(2, 1, Start)],
        vec![],
    );
    assert_eq!(
        rejected(run(Operation::Links, &old, new, Some(&g))).code,
        "link_cycle"
    );
}

#[test]
fn reachable_edges_that_do_not_return_are_fine() {
    let old = card("plain", "todo", &[(5, Start)]);
    let new = card("plain", "todo", &[(5, Start), (2, Start)]);
    let g = graph(
        vec![end(2, "plain", "todo"), end(5, "plain", "todo")],
        // The card's own stored edges come back in the reachable set; the
        // candidate links replace them.
        vec![edge(2, 3, Start), edge(3, 5, Start), edge(1, 9, Start)],
        vec![],
    );
    let decided = run(Operation::Links, &old, new, Some(&g)).unwrap();
    assert_eq!(
        decided.index_rows,
        [
            IndexRow {
                path: "links.start".into(),
                value: json!(5)
            },
            IndexRow {
                path: "links.start".into(),
                value: json!(2)
            },
        ]
    );
}

#[test]
fn removing_links_needs_no_cycle_check() {
    let old = card("plain", "todo", &[(2, Start), (3, Finish)]);
    let new = card("plain", "todo", &[(3, Finish)]);
    let g = graph(vec![end(3, "plain", "todo")], vec![], vec![]);
    let decided = run(Operation::Links, &old, new, Some(&g)).unwrap();
    assert_eq!(
        decided.index_rows,
        [IndexRow {
            path: "links.finish".into(),
            value: json!(3)
        }]
    );
}

#[test]
fn a_repeated_link_is_a_conflict() {
    let old = card("plain", "todo", &[(2, Start)]);
    let new = card("plain", "todo", &[(2, Start), (2, Start)]);
    let g = graph(vec![end(2, "plain", "todo")], vec![], vec![]);
    let reject = rejected(run(Operation::Links, &old, new, Some(&g)));
    assert_eq!(reject.code, "conflict");
    assert_eq!(reject.detail.as_deref(), Some("link_exists"));
}

#[test]
fn one_pair_may_have_a_start_and_a_finish_link() {
    let old = card("plain", "todo", &[]);
    let new = card("plain", "todo", &[(2, Start), (2, Finish)]);
    let g = graph(vec![end(2, "plain", "todo")], vec![], vec![]);
    run(Operation::Links, &old, new, Some(&g)).unwrap();
}

#[test]
fn a_link_to_itself_or_a_missing_card_is_invalid() {
    let old = card("plain", "todo", &[]);
    for (links, path) in [
        (vec![(1, Start)], "/fields/links/items/0/to"),
        (vec![(2, Start), (8, Finish)], "/fields/links/items/1/to"),
    ] {
        let new = card("plain", "todo", &links);
        let g = graph(vec![end(2, "plain", "todo")], vec![], vec![]);
        let reject = rejected(run(Operation::Links, &old, new, Some(&g)));
        assert_eq!(reject.code, "field_invalid");
        assert_eq!(reject.detail.as_deref(), Some(path));
    }
}

#[test]
fn a_new_link_to_an_archived_card_is_refused_but_removing_one_is_not() {
    let g = graph(
        vec![
            LinkEnd {
                archived: true,
                ..end(2, "plain", "done")
            },
            end(3, "plain", "todo"),
        ],
        vec![],
        vec![],
    );
    let old = card("plain", "todo", &[]);
    let new = card("plain", "todo", &[(2, Start)]);
    let reject = rejected(run(Operation::Links, &old, new, Some(&g)));
    assert_eq!(reject.code, "card_archived");
    assert_eq!(
        reject.cards,
        [LinkedCard {
            card: 2,
            state: "done".into(),
            kind: Some(Start)
        }]
    );

    // An old link to an archived card stays; removing it is always allowed.
    let old = card("plain", "todo", &[(2, Start)]);
    run(
        Operation::Links,
        &old,
        card("plain", "todo", &[(2, Start), (3, Finish)]),
        Some(&g),
    )
    .unwrap();
    run(Operation::Links, &old, card("plain", "todo", &[]), Some(&g)).unwrap();
}

#[test]
fn a_link_to_a_merged_card_is_allowed() {
    let g = graph(
        vec![LinkEnd {
            merged: true,
            ..end(2, "plain", "todo")
        }],
        vec![],
        vec![],
    );
    let old = card("plain", "todo", &[]);
    run(
        Operation::Links,
        &old,
        card("plain", "todo", &[(2, Start)]),
        Some(&g),
    )
    .unwrap();
}

#[test]
fn finish_links_must_point_at_the_types_finish_targets() {
    let g = graph(
        vec![end(2, "plain", "todo"), end(3, "decide", "todo")],
        vec![],
        vec![],
    );
    let old = card("code", "todo", &[]);
    let reject = rejected(run(
        Operation::Links,
        &old,
        card("code", "todo", &[(2, Finish)]),
        Some(&g),
    ));
    assert_eq!(reject.code, "link_target_invalid");
    assert_eq!(
        reject.cards,
        [LinkedCard {
            card: 2,
            state: "todo".into(),
            kind: Some(Finish)
        }]
    );
    // Allowed targets, start links and types without finish_targets pass.
    run(
        Operation::Links,
        &old,
        card("code", "todo", &[(3, Finish), (2, Start)]),
        Some(&g),
    )
    .unwrap();
    run(
        Operation::Links,
        &card("plain", "todo", &[]),
        card("plain", "todo", &[(2, Finish)]),
        Some(&g),
    )
    .unwrap();
    // An empty list allows no finish link at all.
    let reject = rejected(run(
        Operation::Links,
        &card("solo", "todo", &[]),
        card("solo", "todo", &[(3, Finish)]),
        Some(&g),
    ));
    assert_eq!(reject.code, "link_target_invalid");
}

#[test]
fn changing_type_rechecks_finish_links_both_ways() {
    // Outgoing: the new type's finish_targets apply to existing links.
    let g = graph(vec![end(2, "plain", "todo")], vec![], vec![]);
    let old = card("plain", "todo", &[(2, Finish)]);
    let reject = rejected(run(
        Operation::ChangeType,
        &old,
        card("code", "todo", &[(2, Finish)]),
        Some(&g),
    ));
    assert_eq!(reject.code, "link_target_invalid");

    // Incoming: a source whose finish_targets leave out the new type.
    let source = LinkEnd {
        finish_targets: Some(vec!["decide".into()]),
        ..end(9, "code", "doing")
    };
    let g = graph(vec![source], vec![], vec![edge(9, 1, Finish)]);
    let old = card("decide", "todo", &[]);
    let reject = rejected(run(
        Operation::ChangeType,
        &old,
        card("plain", "todo", &[]),
        Some(&g),
    ));
    assert_eq!(reject.code, "link_target_invalid");
    assert_eq!(
        reject.cards,
        [LinkedCard {
            card: 9,
            state: "doing".into(),
            kind: Some(Finish)
        }]
    );
    // Keeping a type that fits passes; start links in are not checked.
    let g = graph(
        vec![LinkEnd {
            finish_targets: Some(vec!["decide".into()]),
            ..end(9, "code", "doing")
        }],
        vec![],
        vec![edge(9, 1, Start)],
    );
    run(
        Operation::ChangeType,
        &old,
        card("plain", "todo", &[]),
        Some(&g),
    )
    .unwrap();
}

// --- links and archived cards ---

#[test]
fn reopening_a_card_checks_its_links_to_archived_cards() {
    let g = graph(
        vec![
            LinkEnd {
                archived: true,
                ..end(2, "plain", "todo")
            },
            LinkEnd {
                archived: true,
                ..end(3, "plain", "done")
            },
        ],
        vec![],
        vec![],
    );
    let old = card("plain", "done", &[(2, Start), (3, Finish)]);
    let reject = rejected(run(
        Operation::Status,
        &old,
        card("plain", "doing", &[(2, Start), (3, Finish)]),
        Some(&g),
    ));
    assert_eq!(reject.code, "card_archived");
    assert_eq!(
        reject.cards,
        [LinkedCard {
            card: 2,
            state: "todo".into(),
            kind: Some(Start)
        }],
        "an archived card that is done does not count"
    );
    // A card that stays unfinished keeps its old links.
    let old = card("plain", "todo", &[(2, Start)]);
    run(
        Operation::Status,
        &old,
        card("plain", "doing", &[(2, Start)]),
        Some(&g),
    )
    .unwrap();
}

#[test]
fn unarchiving_checks_links_to_archived_cards() {
    let g = graph(
        vec![LinkEnd {
            archived: true,
            ..end(2, "plain", "review")
        }],
        vec![],
        vec![],
    );
    let old = archived(card("plain", "todo", &[(2, Start)]));
    let reject = rejected(run(
        Operation::Unarchive,
        &old,
        card("plain", "todo", &[(2, Start)]),
        Some(&g),
    ));
    assert_eq!(reject.code, "card_archived");
}

#[test]
fn archiving_an_unfinished_card_that_others_wait_on_is_refused() {
    let g = graph(
        vec![
            end(7, "plain", "todo"),
            LinkEnd {
                archived: true,
                ..end(8, "plain", "todo")
            },
            end(9, "plain", "done"),
        ],
        vec![],
        vec![edge(7, 1, Finish), edge(8, 1, Start), edge(9, 1, Start)],
    );
    let old = card("plain", "todo", &[]);
    let reject = rejected(run(
        Operation::Archive,
        &old,
        archived(card("plain", "todo", &[])),
        Some(&g),
    ));
    assert_eq!(reject.code, "still_depended");
    assert_eq!(
        reject.cards,
        [LinkedCard {
            card: 7,
            state: "todo".into(),
            kind: Some(Finish)
        }],
        "archived and finished sources do not count"
    );
    // A finished card can be archived while others still link to it.
    let old = card("plain", "done", &[]);
    run(
        Operation::Archive,
        &old,
        archived(card("plain", "done", &[])),
        Some(&g),
    )
    .unwrap();
}

// --- reads ---

#[test]
fn the_links_module_asks_for_the_graph_it_checks() {
    let registry = Registry::new(vec![], &[]).unwrap();
    let reads = |op| registry.reads(op);
    assert_eq!(
        reads(Operation::Links),
        [ReadSpec::LinkTargets, ReadSpec::LinkReachable]
    );
    assert_eq!(
        reads(Operation::Create),
        [
            ReadSpec::PlanSettings,
            ReadSpec::LinkTargets,
            ReadSpec::LinkReachable
        ]
    );
    assert_eq!(
        reads(Operation::Content),
        [
            ReadSpec::PlanSettings,
            ReadSpec::LinkTargets,
            ReadSpec::LinkReachable,
            ReadSpec::LinkSources
        ]
    );
    assert_eq!(
        reads(Operation::Status),
        [ReadSpec::LinkTargets, ReadSpec::LinkSources]
    );
    assert_eq!(reads(Operation::Unarchive), [ReadSpec::LinkTargets]);
    assert_eq!(
        reads(Operation::Unmerge),
        [ReadSpec::LinkTargets, ReadSpec::LinkSources]
    );
    assert_eq!(
        reads(Operation::ChangeType),
        [ReadSpec::LinkTargets, ReadSpec::LinkSources]
    );
    assert_eq!(reads(Operation::Archive), [ReadSpec::LinkSources]);
    assert_eq!(reads(Operation::Merge), []);
}

#[test]
fn a_snapshot_without_the_graph_the_modules_asked_for_is_a_bug() {
    let old = card("plain", "todo", &[]);
    let new = card("plain", "todo", &[(2, Start)]);
    assert!(matches!(
        run(Operation::Links, &old, new, None),
        Err(HookError::Bug(_))
    ));
}

// --- read views ---

#[test]
fn gates_open_lists_unsatisfied_finish_links_in_link_order() {
    let links = [
        Link {
            to: 2,
            kind: Finish,
        },
        Link { to: 3, kind: Start },
        Link {
            to: 4,
            kind: Finish,
        },
        Link {
            to: 5,
            kind: Finish,
        },
        Link {
            to: 6,
            kind: Finish,
        },
    ];
    let ends = [
        end(2, "plain", "review"),
        end(3, "plain", "todo"),
        end(4, "decide", "done"),
        LinkEnd {
            valid_decision: Some(false),
            ..end(5, "decide", "done")
        },
        LinkEnd {
            merged: true,
            ..end(6, "plain", "todo")
        },
    ];
    assert_eq!(
        gates_open(&links, &ends),
        [
            LinkedCard {
                card: 2,
                state: "review".into(),
                kind: Some(Finish)
            },
            LinkedCard {
                card: 5,
                state: "done".into(),
                kind: Some(Finish)
            },
        ]
    );
}

#[test]
fn blocks_lists_the_unfinished_cards_waiting_on_this_one() {
    let this = end(1, "plain", "doing");
    let incoming = [
        edge(7, 1, Start),
        edge(8, 1, Finish),
        edge(9, 1, Start),
        edge(10, 1, Start),
        edge(11, 1, Start),
    ];
    let sources = [
        end(7, "plain", "todo"),
        end(8, "plain", "doing"),
        end(9, "plain", "done"),
        LinkEnd {
            archived: true,
            ..end(10, "plain", "todo")
        },
        // Started cards still count: archiving this one would strand them.
        end(11, "plain", "doing"),
    ];
    assert_eq!(
        blocks(&this, &incoming, &sources),
        [
            Blocked {
                card: 7,
                kind: Start
            },
            Blocked {
                card: 8,
                kind: Finish
            },
            Blocked {
                card: 11,
                kind: Start
            }
        ]
    );
    assert!(blocks(&end(1, "plain", "done"), &incoming, &sources).is_empty());
    // A decision card blocks finish links until it has a valid decision.
    let decided_without = LinkEnd {
        valid_decision: Some(false),
        ..end(1, "decide", "done")
    };
    assert_eq!(
        blocks(&decided_without, &incoming, &sources),
        [Blocked {
            card: 8,
            kind: Finish
        }]
    );
}

#[test]
fn unmerging_checks_links_both_ways() {
    let merged = |mut card: Card| {
        card.fields
            .insert("lifecycle".into(), json!({"_v": 2, "merged_into": 4}));
        card
    };
    // Out: the card becomes visible and unfinished again.
    let g = graph(
        vec![LinkEnd {
            archived: true,
            ..end(2, "plain", "todo")
        }],
        vec![],
        vec![],
    );
    let old = merged(card("plain", "todo", &[(2, Finish)]));
    let reject = rejected(run(
        Operation::Unmerge,
        &old,
        card("plain", "todo", &[(2, Finish)]),
        Some(&g),
    ));
    assert_eq!(reject.code, "card_archived");

    // In: an archived card becomes unfinished while others wait on it.
    let g = graph(
        vec![end(7, "plain", "todo")],
        vec![],
        vec![edge(7, 1, Start)],
    );
    let mut old = archived(card("plain", "todo", &[]));
    old.fields["lifecycle"]["merged_into"] = json!(4);
    let reject = rejected(run(
        Operation::Unmerge,
        &old,
        archived(card("plain", "todo", &[])),
        Some(&g),
    ));
    assert_eq!(reject.code, "still_depended");
}

#[test]
fn creating_a_card_checks_its_links() {
    let blank = Card::new(1, "C1", "Card");
    let g = graph(
        vec![LinkEnd {
            archived: true,
            ..end(2, "plain", "done")
        }],
        vec![],
        vec![],
    );
    for (links, code) in [
        (vec![(2, Start)], "card_archived"),
        (vec![(3, Start)], "field_invalid"),
    ] {
        let reject = rejected(run(
            Operation::Create,
            &blank,
            card("plain", "todo", &links),
            Some(&g),
        ));
        assert_eq!(reject.code, code);
    }
}

#[test]
fn changing_a_links_kind_is_a_new_link() {
    // Turning the start link to 2 into a finish link adds a link, which is
    // checked for cycles like any other.
    let old = card("plain", "todo", &[(2, Start)]);
    let reject = rejected(run(
        Operation::Links,
        &old,
        card("plain", "todo", &[(3, Start), (2, Finish)]),
        Some(&graph(
            vec![end(2, "plain", "todo"), end(3, "plain", "todo")],
            vec![edge(3, 2, Start), edge(2, 1, Finish)],
            vec![],
        )),
    ));
    assert_eq!(reject.code, "link_cycle");
    assert_eq!(reject.path, [1, 2, 1]);
}

#[test]
fn repeating_a_stored_link_is_a_conflict() {
    let old = card("plain", "todo", &[(2, Start), (3, Start)]);
    let g = graph(
        vec![end(2, "plain", "todo"), end(3, "plain", "todo")],
        vec![],
        vec![],
    );
    let reject = rejected(run(
        Operation::Links,
        &old,
        card("plain", "todo", &[(2, Start), (3, Start), (3, Start)]),
        Some(&g),
    ));
    assert_eq!(reject.detail.as_deref(), Some("link_exists"));
}

#[test]
fn reopening_an_archived_card_that_others_wait_on_is_refused() {
    let g = graph(
        vec![end(7, "plain", "todo")],
        vec![],
        vec![edge(7, 1, Start)],
    );
    let old = archived(card("plain", "done", &[]));
    let reject = rejected(run(
        Operation::Status,
        &old,
        archived(card("plain", "todo", &[])),
        Some(&g),
    ));
    assert_eq!(reject.code, "still_depended");
}

#[test]
fn a_state_outside_the_workflow_counts_as_unfinished() {
    let g = graph(
        vec![end(7, "plain", "todo")],
        vec![],
        vec![edge(7, 1, Start)],
    );
    let old = card("plain", "gone", &[]);
    let reject = rejected(run(
        Operation::Archive,
        &old,
        archived(card("plain", "gone", &[])),
        Some(&g),
    ));
    assert_eq!(reject.code, "still_depended");
}

#[test]
fn item_errors_come_in_item_order() {
    let schema = builtin_schema("links").unwrap();
    let mut card = Card::new(1, "C1", "Card");
    let mut items: Vec<Value> = (0..11)
        .map(|i| json!({"to": i + 2, "kind": "start"}))
        .collect();
    items[2] = json!({"to": "x", "kind": "start"});
    items[10] = json!({"to": "y", "kind": "start"});
    let err = write_builtin(&mut card, schema, &json!({ "items": items })).unwrap_err();
    let paths: Vec<String> = field_errors(err).into_iter().map(|(p, _)| p).collect();
    assert_eq!(
        paths,
        ["/fields/links/items/2/to", "/fields/links/items/10/to"]
    );
}

#[test]
fn writes_that_keep_the_links_do_not_recheck_the_list() {
    // Repeats in stored links only matter when a write changes the list.
    let stored = card("plain", "todo", &[(2, Start), (2, Start)]);
    let g = graph(vec![end(2, "plain", "todo")], vec![], vec![]);
    run(
        Operation::Status,
        &stored,
        card("plain", "doing", &[(2, Start), (2, Start)]),
        Some(&g),
    )
    .unwrap();
}

#[test]
fn a_merged_card_can_be_archived_while_others_link_to_it() {
    let g = graph(
        vec![end(7, "plain", "todo")],
        vec![],
        vec![edge(7, 1, Start)],
    );
    let mut old = card("plain", "todo", &[]);
    old.fields["lifecycle"] = json!({"_v": 2, "merged_into": 4});
    let mut new = archived(card("plain", "todo", &[]));
    new.fields["lifecycle"]["merged_into"] = json!(4);
    run(Operation::Archive, &old, new, Some(&g)).unwrap();
}

#[test]
fn repeated_stored_links_give_one_index_row() {
    let stored = card("plain", "todo", &[(2, Start), (2, Start)]);
    let g = graph(vec![end(2, "plain", "todo")], vec![], vec![]);
    let decided = run(
        Operation::Status,
        &stored,
        card("plain", "doing", &[(2, Start), (2, Start)]),
        Some(&g),
    )
    .unwrap();
    assert_eq!(
        decided.index_rows,
        [IndexRow {
            path: "links.start".into(),
            value: json!(2)
        }]
    );
}

#[test]
fn a_draft_with_items_that_do_not_parse_is_invalid() {
    let old = card("plain", "todo", &[]);
    let mut new = card("plain", "todo", &[]);
    new.fields.insert(
        "links".into(),
        json!({"_v": 1, "items": [{"to": "7", "kind": "start"}]}),
    );
    let g = graph(vec![], vec![], vec![]);
    let reject = rejected(run(Operation::Links, &old, new, Some(&g)));
    assert_eq!(reject.code, "field_invalid");
    assert_eq!(reject.detail.as_deref(), Some("/fields/links/items/0"));
}
