use cardplan_core::workflow::{
    Actor, Move, StateClass, StateDef, TransitionDef, TransitionError, Workflow, WorkflowDef,
    WorkflowError,
};

fn state(key: &str, class: StateClass) -> StateDef {
    StateDef {
        key: key.to_owned(),
        label: key.to_owned(),
        class,
        review: false,
    }
}

fn transition(from: &str, to: &str, session_ok: bool) -> TransitionDef {
    TransitionDef {
        from: from.to_owned(),
        to: to.to_owned(),
        session_ok,
    }
}

fn minimal_def() -> WorkflowDef {
    WorkflowDef {
        name: "custom".to_owned(),
        states: vec![
            state("todo", StateClass::Open),
            state("doing", StateClass::Active),
            state("done", StateClass::Done),
        ],
        initial: "todo".to_owned(),
        transitions: vec![
            transition("todo", "doing", true),
            transition("doing", "done", false),
        ],
    }
}

// ---- built-in workflows ----

#[test]
fn merge_workflow_has_its_states_classes_and_labels_in_order() {
    let wf = Workflow::merge();
    let got: Vec<(&str, &str, StateClass)> = wf
        .states()
        .iter()
        .map(|s| (s.key.as_str(), s.label.as_str(), s.class))
        .collect();
    assert_eq!(wf.name(), "merge");
    assert_eq!(
        got,
        vec![
            ("todo", "還沒開", StateClass::Open),
            ("doing", "進行中", StateClass::Active),
            ("review", "審查中", StateClass::Active),
            ("merged", "已合併", StateClass::Done),
        ]
    );
    assert_eq!(wf.initial(), "todo");
    assert_eq!(wf.done_state(), "merged");
}

#[test]
fn deferrable_workflow_has_its_states_classes_and_labels_in_order() {
    let wf = Workflow::deferrable();
    let got: Vec<(&str, &str, StateClass)> = wf
        .states()
        .iter()
        .map(|s| (s.key.as_str(), s.label.as_str(), s.class))
        .collect();
    assert_eq!(wf.name(), "deferrable");
    assert_eq!(
        got,
        vec![
            ("todo", "還沒開", StateClass::Open),
            ("doing", "進行中", StateClass::Active),
            ("review", "審查中", StateClass::Active),
            ("done", "完成", StateClass::Done),
            ("deferred", "延後", StateClass::Parked),
        ]
    );
    assert_eq!(wf.initial(), "todo");
    assert_eq!(wf.done_state(), "done");
}

#[test]
fn builtins_are_merge_then_deferrable() {
    let names: Vec<String> = Workflow::builtins()
        .iter()
        .map(|w| w.name().to_owned())
        .collect();
    assert_eq!(names, ["merge", "deferrable"]);
}

#[test]
fn builtin_definitions_round_trip_through_validation() {
    for wf in Workflow::builtins() {
        let again = Workflow::new(wf.to_def()).expect("built-in definition is valid");
        assert_eq!(again, wf);
    }
}

#[test]
fn class_of_reports_each_state_and_none_for_unknown() {
    let wf = Workflow::deferrable();
    assert_eq!(wf.class_of("deferred"), Some(StateClass::Parked));
    assert_eq!(wf.class_of("review"), Some(StateClass::Active));
    assert_eq!(wf.class_of("merged"), None);
}

#[test]
fn state_class_names_round_trip() {
    for class in [
        StateClass::Open,
        StateClass::Active,
        StateClass::Done,
        StateClass::Parked,
    ] {
        assert_eq!(StateClass::parse(class.as_str()), Some(class));
    }
    assert_eq!(StateClass::Parked.as_str(), "parked");
    assert_eq!(StateClass::parse("closed"), None);
}

// ---- allowed transitions: every (from, to) pair, per actor ----

const MERGE_TABLE: &[(&str, &str)] = &[
    ("todo", "doing"),
    ("doing", "review"),
    ("review", "doing"),
    ("review", "merged"),
];

const DEFERRABLE_TABLE: &[(&str, &str)] = &[
    ("todo", "doing"),
    ("doing", "review"),
    ("review", "doing"),
    ("review", "done"),
    ("todo", "deferred"),
    ("deferred", "todo"),
];

fn check_whole_table(wf: &Workflow, table: &[(&str, &str)]) {
    let keys: Vec<String> = wf.states().iter().map(|s| s.key.clone()).collect();
    for from in &keys {
        for to in &keys {
            for actor in [Actor::Session, Actor::Owner, Actor::OwnerForce] {
                let got = wf.check_transition(from, to, actor);
                let expected = if from == to {
                    Ok(Move::InPlace)
                } else if actor == Actor::OwnerForce
                    || table.contains(&(from.as_str(), to.as_str()))
                {
                    Ok(Move::Change {
                        from: wf.class_of(from).unwrap(),
                        to: wf.class_of(to).unwrap(),
                    })
                } else {
                    Err(TransitionError::BadTransition {
                        from: from.clone(),
                        to: to.clone(),
                    })
                };
                assert_eq!(got, expected, "{} {from} -> {to} as {actor:?}", wf.name());
            }
        }
    }
}

#[test]
fn merge_transitions_match_the_table_for_session_owner_and_force() {
    check_whole_table(&Workflow::merge(), MERGE_TABLE);
}

#[test]
fn deferrable_transitions_match_the_table_for_session_owner_and_force() {
    check_whole_table(&Workflow::deferrable(), DEFERRABLE_TABLE);
}

#[test]
fn builtin_transitions_are_all_open_to_sessions() {
    for wf in Workflow::builtins() {
        assert!(
            wf.transitions().iter().all(|t| t.session_ok),
            "{}",
            wf.name()
        );
    }
}

#[test]
fn unknown_target_state_is_field_invalid_even_with_force() {
    let wf = Workflow::merge();
    for actor in [Actor::Session, Actor::Owner, Actor::OwnerForce] {
        let err = wf.check_transition("todo", "done", actor).unwrap_err();
        assert_eq!(err, TransitionError::UnknownState("done".to_owned()));
        assert_eq!(err.code(), "field_invalid");
    }
}

#[test]
fn unknown_current_state_is_field_invalid() {
    let err = Workflow::merge()
        .check_transition("deferred", "todo", Actor::OwnerForce)
        .unwrap_err();
    assert_eq!(err, TransitionError::UnknownState("deferred".to_owned()));
}

#[test]
fn bad_transition_has_its_error_code() {
    let err = Workflow::merge()
        .check_transition("todo", "merged", Actor::Session)
        .unwrap_err();
    assert_eq!(err.code(), "bad_transition");
}

#[test]
fn a_transition_closed_to_sessions_needs_force_even_for_the_owner() {
    let wf = Workflow::new(minimal_def()).unwrap();
    for actor in [Actor::Session, Actor::Owner] {
        assert_eq!(
            wf.check_transition("doing", "done", actor),
            Err(TransitionError::BadTransition {
                from: "doing".to_owned(),
                to: "done".to_owned()
            }),
            "{actor:?}"
        );
    }
    assert_eq!(
        wf.check_transition("doing", "done", Actor::OwnerForce),
        Ok(Move::Change {
            from: StateClass::Active,
            to: StateClass::Done
        })
    );
}

// ---- validating a workflow described as data ----

#[test]
fn minimal_custom_workflow_is_valid() {
    let wf = Workflow::new(minimal_def()).unwrap();
    assert_eq!(wf.name(), "custom");
    assert_eq!(wf.done_state(), "done");
}

#[test]
fn rejects_an_empty_name() {
    let mut def = minimal_def();
    def.name = String::new();
    assert_eq!(Workflow::new(def), Err(WorkflowError::EmptyName));
}

#[test]
fn rejects_an_empty_state_key() {
    let mut def = minimal_def();
    def.states.push(state("", StateClass::Parked));
    assert_eq!(Workflow::new(def), Err(WorkflowError::EmptyStateKey));
}

#[test]
fn rejects_a_duplicate_state_key() {
    let mut def = minimal_def();
    def.states.push(state("doing", StateClass::Active));
    assert_eq!(
        Workflow::new(def),
        Err(WorkflowError::DuplicateState("doing".to_owned()))
    );
}

#[test]
fn rejects_an_unknown_initial_state() {
    let mut def = minimal_def();
    def.initial = "start".to_owned();
    assert_eq!(
        Workflow::new(def),
        Err(WorkflowError::UnknownInitial("start".to_owned()))
    );
}

#[test]
fn rejects_an_initial_state_outside_the_open_class() {
    let mut def = minimal_def();
    def.initial = "doing".to_owned();
    assert_eq!(
        Workflow::new(def),
        Err(WorkflowError::InitialNotOpen("doing".to_owned()))
    );
}

#[test]
fn rejects_a_workflow_without_a_done_state() {
    let mut def = minimal_def();
    def.states.retain(|s| s.key != "done");
    def.transitions.retain(|t| t.to != "done");
    assert_eq!(Workflow::new(def), Err(WorkflowError::NoDoneState));
}

#[test]
fn accepts_several_done_states_and_lists_them_in_order() {
    let mut def = minimal_def();
    def.states.insert(1, state("dropped", StateClass::Done));
    def.states.push(state("shipped", StateClass::Done));
    let wf = Workflow::new(def).unwrap();
    assert_eq!(
        wf.done_states().collect::<Vec<_>>(),
        ["dropped", "done", "shipped"]
    );
    assert_eq!(wf.done_state(), "dropped");
}

#[test]
fn builtins_have_a_single_done_state() {
    assert_eq!(
        Workflow::merge().done_states().collect::<Vec<_>>(),
        ["merged"]
    );
    assert_eq!(
        Workflow::deferrable().done_states().collect::<Vec<_>>(),
        ["done"]
    );
}

#[test]
fn rejects_a_transition_to_an_unknown_state() {
    let mut def = minimal_def();
    def.transitions.push(transition("doing", "gone", true));
    assert_eq!(
        Workflow::new(def),
        Err(WorkflowError::UnknownTransitionState("gone".to_owned()))
    );
}

#[test]
fn rejects_a_transition_from_an_unknown_state() {
    let mut def = minimal_def();
    def.transitions.push(transition("gone", "doing", true));
    assert_eq!(
        Workflow::new(def),
        Err(WorkflowError::UnknownTransitionState("gone".to_owned()))
    );
}

#[test]
fn rejects_a_transition_to_the_same_state() {
    let mut def = minimal_def();
    def.transitions.push(transition("doing", "doing", true));
    assert_eq!(
        Workflow::new(def),
        Err(WorkflowError::SelfTransition("doing".to_owned()))
    );
}

#[test]
fn rejects_a_duplicate_transition() {
    let mut def = minimal_def();
    def.transitions.push(transition("todo", "doing", false));
    assert_eq!(
        Workflow::new(def),
        Err(WorkflowError::DuplicateTransition {
            from: "todo".to_owned(),
            to: "doing".to_owned()
        })
    );
}

#[test]
fn a_workflow_marks_its_review_states_and_only_active_ones() {
    for workflow in Workflow::builtins() {
        let keys = workflow.states().iter().map(|s| s.key.as_str());
        let review: Vec<_> = keys.filter(|k| workflow.in_review(k)).collect();
        assert_eq!(review, ["review"]);
        assert!(!workflow.in_review("nowhere"));
    }
    for key in ["todo", "merged"] {
        let mut def = Workflow::merge().to_def();
        def.states.iter_mut().find(|s| s.key == key).unwrap().review = true;
        assert_eq!(
            Workflow::new(def).unwrap_err(),
            WorkflowError::ReviewNotActive(key.into())
        );
    }
}
