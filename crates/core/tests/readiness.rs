use cardplan_core::readiness::{
    CardStatus, GateOpen, LinkTarget, NotReady, Readiness, check_gates, check_ready, open_gates,
    readiness,
};
use cardplan_core::workflow::{Actor, Move, StateClass, Workflow};

use StateClass::{Active, Done, Open, Parked};

fn card(class: StateClass) -> CardStatus {
    CardStatus {
        class,
        merged: false,
    }
}

fn merged_card(class: StateClass) -> CardStatus {
    CardStatus {
        class,
        merged: true,
    }
}

fn target(code: &str, class: StateClass) -> LinkTarget {
    LinkTarget {
        code: code.to_owned(),
        class,
        merged: false,
        valid_decision: None,
    }
}

fn merged_target(code: &str, class: StateClass) -> LinkTarget {
    LinkTarget {
        code: code.to_owned(),
        class,
        merged: true,
        valid_decision: None,
    }
}

fn decision_target(code: &str, class: StateClass, valid: bool) -> LinkTarget {
    LinkTarget {
        code: code.to_owned(),
        class,
        merged: false,
        valid_decision: Some(valid),
    }
}

fn wait(codes: &[&str]) -> Readiness {
    Readiness::Wait(codes.iter().map(|c| (*c).to_owned()).collect())
}

// ---- the five conditions ----

#[test]
fn readiness_table() {
    let cases: Vec<(&str, CardStatus, Vec<LinkTarget>, Readiness)> = vec![
        ("done card is closed", card(Done), vec![], Readiness::Closed),
        (
            "done card is closed even with open deps",
            card(Done),
            vec![target("X1", Open)],
            Readiness::Closed,
        ),
        (
            "merged open card is closed",
            merged_card(Open),
            vec![target("X1", Open)],
            Readiness::Closed,
        ),
        (
            "merged active card is closed",
            merged_card(Active),
            vec![],
            Readiness::Closed,
        ),
        (
            "merged parked card is closed",
            merged_card(Parked),
            vec![],
            Readiness::Closed,
        ),
        (
            "active card is doing",
            card(Active),
            vec![],
            Readiness::Doing,
        ),
        (
            "active card is doing even with open deps",
            card(Active),
            vec![target("X1", Open)],
            Readiness::Doing,
        ),
        (
            "parked card is later",
            card(Parked),
            vec![],
            Readiness::Later,
        ),
        (
            "parked card is later even with open deps",
            card(Parked),
            vec![target("X1", Active)],
            Readiness::Later,
        ),
        (
            "open card without deps is ready",
            card(Open),
            vec![],
            Readiness::Ready,
        ),
        (
            "open card with done deps is ready",
            card(Open),
            vec![target("X1", Done), target("X2", Done)],
            Readiness::Ready,
        ),
        (
            "a merged dep counts as closed whatever its state",
            card(Open),
            vec![merged_target("X1", Open), merged_target("X2", Active)],
            Readiness::Ready,
        ),
        (
            "open dep makes it wait",
            card(Open),
            vec![target("X1", Open)],
            wait(&["X1"]),
        ),
        (
            "active dep makes it wait",
            card(Open),
            vec![target("X1", Active)],
            wait(&["X1"]),
        ),
        (
            "parked dep makes it wait",
            card(Open),
            vec![target("X1", Parked)],
            wait(&["X1"]),
        ),
        (
            "wait lists only the unclosed deps, in link order",
            card(Open),
            vec![
                target("X3", Active),
                target("X1", Done),
                target("X2", Open),
                merged_target("X4", Open),
            ],
            wait(&["X3", "X2"]),
        ),
    ];
    for (name, status, deps, expected) in cases {
        assert_eq!(readiness(status, &deps), expected, "{name}");
    }
}

#[test]
fn readiness_names() {
    assert_eq!(Readiness::Closed.as_str(), "closed");
    assert_eq!(Readiness::Doing.as_str(), "doing");
    assert_eq!(Readiness::Later.as_str(), "later");
    assert_eq!(wait(&["X1"]).as_str(), "wait");
    assert_eq!(Readiness::Ready.as_str(), "ready");
}

#[test]
fn waits_on_lists_codes_only_for_wait() {
    assert_eq!(wait(&["X1", "X2"]).waits_on(), ["X1", "X2"]);
    assert!(Readiness::Ready.waits_on().is_empty());
    assert!(Readiness::Doing.waits_on().is_empty());
}

#[test]
fn link_target_is_closed_when_done_or_merged() {
    assert!(target("X1", Done).is_closed());
    assert!(merged_target("X1", Open).is_closed());
    assert!(!target("X1", Active).is_closed());
    assert!(!target("X1", Parked).is_closed());
}

// ---- finish links: never affect readiness, only block entering done ----

#[test]
fn finish_links_are_not_part_of_readiness() {
    // Readiness takes only start links; an unfinished finish target leaves the card ready.
    let finish = [target("G1", Open)];
    assert_eq!(readiness(card(Open), &[]), Readiness::Ready);
    assert_eq!(open_gates(&finish), ["G1"]);
}

#[test]
fn open_gates_lists_unclosed_finish_targets_in_order() {
    let finish = [
        target("G2", Active),
        target("G1", Done),
        merged_target("G3", Open),
        target("G4", Parked),
    ];
    assert_eq!(open_gates(&finish), ["G2", "G4"]);
}

#[test]
fn open_gates_block_entering_done() {
    let wf = Workflow::merge();
    let mv = wf
        .check_transition("review", "merged", Actor::Session)
        .unwrap();
    let finish = [target("G1", Active), target("G2", Done)];
    let err = check_gates(mv, &finish, false).unwrap_err();
    assert_eq!(
        err,
        GateOpen {
            cards: vec!["G1".to_owned()]
        }
    );
    assert_eq!(err.code(), "gate_open");
}

#[test]
fn closed_gates_allow_entering_done() {
    let mv = Workflow::merge()
        .check_transition("review", "merged", Actor::Session)
        .unwrap();
    assert_eq!(check_gates(mv, &[target("G1", Done)], false), Ok(()));
}

#[test]
fn ignore_gates_skips_the_check() {
    let mv = Workflow::merge()
        .check_transition("review", "merged", Actor::Owner)
        .unwrap();
    assert_eq!(check_gates(mv, &[target("G1", Open)], true), Ok(()));
}

#[test]
fn open_gates_do_not_block_moves_that_do_not_enter_done() {
    let wf = Workflow::deferrable();
    let finish = [target("G1", Open)];
    for (from, to) in [
        ("todo", "doing"),
        ("doing", "review"),
        ("review", "doing"),
        ("todo", "deferred"),
        ("deferred", "todo"),
    ] {
        let mv = wf.check_transition(from, to, Actor::Session).unwrap();
        assert_eq!(check_gates(mv, &finish, false), Ok(()), "{from} -> {to}");
    }
    let in_place = wf.check_transition("done", "done", Actor::Owner).unwrap();
    assert_eq!(check_gates(in_place, &finish, false), Ok(()));
}

#[test]
fn forced_entry_into_done_still_checks_gates() {
    let mv = Workflow::deferrable()
        .check_transition("todo", "done", Actor::OwnerForce)
        .unwrap();
    assert!(check_gates(mv, &[target("G1", Open)], false).is_err());
}

#[test]
fn a_decision_gate_needs_a_done_card_with_a_valid_decision() {
    let cases = [
        (
            "done with a valid decision",
            decision_target("D1", Done, true),
            true,
        ),
        (
            "done without a valid decision (superseded or reopened)",
            decision_target("D1", Done, false),
            false,
        ),
        (
            "open, decision flag ignored",
            decision_target("D1", Open, true),
            false,
        ),
        ("active", decision_target("D1", Active, true), false),
        ("parked", decision_target("D1", Parked, true), false),
    ];
    for (name, gate, satisfied) in cases {
        assert_eq!(gate.satisfies_gate(), satisfied, "{name}");
        let expected: Vec<String> = if satisfied {
            vec![]
        } else {
            vec!["D1".to_owned()]
        };
        assert_eq!(open_gates(&[gate]), expected, "{name}");
    }
}

#[test]
fn merging_does_not_satisfy_a_decision_gate() {
    for valid in [false, true] {
        let mut gate = decision_target("D1", Open, valid);
        gate.merged = true;
        assert!(!gate.satisfies_gate(), "valid {valid}");
    }
}

#[test]
fn ignore_gates_skips_an_open_decision_gate() {
    let mv = Workflow::merge()
        .check_transition("review", "merged", Actor::Session)
        .unwrap();
    assert_eq!(
        check_gates(mv, &[decision_target("D1", Done, false)], true),
        Ok(())
    );
}

#[test]
fn an_open_decision_gate_blocks_entering_done() {
    let mv = Workflow::merge()
        .check_transition("review", "merged", Actor::Session)
        .unwrap();
    let finish = [decision_target("D1", Done, false), target("G1", Done)];
    assert_eq!(
        check_gates(mv, &finish, false),
        Err(GateOpen {
            cards: vec!["D1".to_owned()]
        })
    );
}

#[test]
fn start_links_to_decision_cards_use_closed_only() {
    // A start dependency on a done decision card is closed whether or not its decision
    // is still valid.
    assert_eq!(
        readiness(card(Open), &[decision_target("D1", Done, false)]),
        Readiness::Ready
    );
}

// ---- only a ready card can be claimed ----

#[test]
fn entering_active_requires_ready() {
    let mv = Workflow::merge()
        .check_transition("todo", "doing", Actor::Session)
        .unwrap();
    assert_eq!(check_ready(mv, &Readiness::Ready, Actor::Session), Ok(()));
    let err = check_ready(mv, &wait(&["X1"]), Actor::Session).unwrap_err();
    assert_eq!(
        err,
        NotReady {
            readiness: wait(&["X1"])
        }
    );
    assert_eq!(err.code(), "not_ready");
}

#[test]
fn force_skips_the_ready_check() {
    let mv = Workflow::merge()
        .check_transition("todo", "doing", Actor::OwnerForce)
        .unwrap();
    assert_eq!(check_ready(mv, &wait(&["X1"]), Actor::OwnerForce), Ok(()));
}

#[test]
fn moves_that_do_not_enter_active_skip_the_ready_check() {
    let wf = Workflow::deferrable();
    for (from, to) in [
        ("doing", "review"),
        ("review", "doing"),
        ("review", "done"),
        ("todo", "deferred"),
        ("deferred", "todo"),
    ] {
        let mv = wf.check_transition(from, to, Actor::Session).unwrap();
        assert_eq!(
            check_ready(mv, &wait(&["X1"]), Actor::Session),
            Ok(()),
            "{from} -> {to}"
        );
    }
    let in_place = Move::InPlace;
    assert_eq!(
        check_ready(in_place, &wait(&["X1"]), Actor::Session),
        Ok(())
    );
}

#[test]
fn owner_without_force_cannot_start_a_card_that_is_not_ready() {
    let enter_active = Move::Change {
        from: Open,
        to: Active,
    };
    for r in [
        Readiness::Closed,
        Readiness::Later,
        Readiness::Doing,
        wait(&["X1"]),
    ] {
        assert_eq!(
            check_ready(enter_active, &r, Actor::Owner),
            Err(NotReady {
                readiness: r.clone()
            }),
            "{}",
            r.as_str()
        );
    }
}

#[test]
fn parked_or_done_cards_entering_active_are_not_ready() {
    // A custom workflow may list parked -> active or done -> active for the owner.
    for (from, r) in [(Parked, Readiness::Later), (Done, Readiness::Closed)] {
        let mv = Move::Change { from, to: Active };
        assert_eq!(
            check_ready(mv, &r, Actor::Owner),
            Err(NotReady {
                readiness: r.clone()
            })
        );
        assert_eq!(check_ready(mv, &r, Actor::OwnerForce), Ok(()));
    }
}

#[test]
fn a_session_cannot_skip_the_ready_check() {
    let mv = Move::Change {
        from: Open,
        to: Active,
    };
    assert!(check_ready(mv, &wait(&["X1"]), Actor::Session).is_err());
}

// ---- same answers as the two legacy plan pages ----
//
// Ports of the readiness functions of two legacy plan pages: one with states
// todo/doing/review/done/deferred whose cards may be merged into another, and one with
// states todo/doing/review/merged. Every combination of a card and two start dependencies
// is compared with the core answer.

#[derive(Debug, PartialEq)]
enum LegacyKind {
    Doing,
    Later,
    Wait(Vec<String>),
    Yes,
}

struct LegacyCard {
    state: &'static str,
    merged: bool,
}

fn db_page_ready_of(card: &LegacyCard, deps: &[(&str, LegacyCard)]) -> LegacyKind {
    let is_done = |c: &LegacyCard| c.state == "done" || c.merged;
    if card.state == "deferred" {
        return LegacyKind::Later;
    }
    if card.state == "doing" || card.state == "review" {
        return LegacyKind::Doing;
    }
    let left: Vec<String> = deps
        .iter()
        .filter(|(_, d)| !is_done(d))
        .map(|(code, _)| (*code).to_owned())
        .collect();
    if left.is_empty() {
        LegacyKind::Yes
    } else {
        LegacyKind::Wait(left)
    }
}

fn static_page_waiting(deps: &[(&str, &'static str)]) -> Vec<String> {
    deps.iter()
        .filter(|(_, state)| *state != "merged")
        .map(|(code, _)| (*code).to_owned())
        .collect()
}

fn to_legacy(r: Readiness) -> LegacyKind {
    match r {
        Readiness::Doing => LegacyKind::Doing,
        Readiness::Later => LegacyKind::Later,
        Readiness::Wait(codes) => LegacyKind::Wait(codes),
        Readiness::Ready => LegacyKind::Yes,
        Readiness::Closed => panic!("closed cards are not compared"),
    }
}

#[test]
fn matches_the_database_page_for_every_open_card_and_two_deps() {
    let wf = Workflow::deferrable();
    let states = ["todo", "doing", "review", "done", "deferred"];
    let mut compared = 0;
    for card_state in states {
        for card_merged in [false, true] {
            // Deliberate difference: core answers `closed` for done and merged cards, which
            // the legacy function has no answer for, so those cards are not compared.
            if card_state == "done" || card_merged {
                continue;
            }
            for a_state in states {
                for a_merged in [false, true] {
                    for b_state in states {
                        for b_merged in [false, true] {
                            let legacy = db_page_ready_of(
                                &LegacyCard {
                                    state: card_state,
                                    merged: card_merged,
                                },
                                &[
                                    (
                                        "X2",
                                        LegacyCard {
                                            state: a_state,
                                            merged: a_merged,
                                        },
                                    ),
                                    (
                                        "X1",
                                        LegacyCard {
                                            state: b_state,
                                            merged: b_merged,
                                        },
                                    ),
                                ],
                            );
                            let core = readiness(
                                CardStatus {
                                    class: wf.class_of(card_state).unwrap(),
                                    merged: card_merged,
                                },
                                &[
                                    LinkTarget {
                                        code: "X2".to_owned(),
                                        class: wf.class_of(a_state).unwrap(),
                                        merged: a_merged,
                                        valid_decision: None,
                                    },
                                    LinkTarget {
                                        code: "X1".to_owned(),
                                        class: wf.class_of(b_state).unwrap(),
                                        merged: b_merged,
                                        valid_decision: None,
                                    },
                                ],
                            );
                            assert_eq!(
                                to_legacy(core),
                                legacy,
                                "card {card_state}, deps X2 {a_state}/{a_merged}, X1 {b_state}/{b_merged}"
                            );
                            compared += 1;
                        }
                    }
                }
            }
        }
    }
    assert_eq!(compared, 4 * 100);
}

#[test]
fn matches_the_static_page_for_every_unstarted_card_and_two_deps() {
    let wf = Workflow::merge();
    let states = ["todo", "doing", "review", "merged"];
    let mut compared = 0;
    for a in states {
        for b in states {
            let legacy = static_page_waiting(&[("X2", a), ("X1", b)]);
            let core = readiness(
                card(Open),
                &[
                    target("X2", wf.class_of(a).unwrap()),
                    target("X1", wf.class_of(b).unwrap()),
                ],
            );
            let expected = if legacy.is_empty() {
                Readiness::Ready
            } else {
                Readiness::Wait(legacy)
            };
            assert_eq!(core, expected, "deps X2 {a}, X1 {b}");
            compared += 1;
        }
    }
    assert_eq!(compared, 16);
}

#[test]
fn a_dependency_in_another_workflow_uses_its_own_classes() {
    // The card and its dependency follow different workflows; only the target's class
    // matters.
    let merge = Workflow::merge();
    let deferrable = Workflow::deferrable();
    let dep_done = target("X1", merge.class_of("merged").unwrap());
    let dep_parked = target("X2", deferrable.class_of("deferred").unwrap());
    let status = card(deferrable.class_of("todo").unwrap());
    assert_eq!(readiness(status, &[dep_done, dep_parked]), wait(&["X2"]));
}
