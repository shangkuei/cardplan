//! Rules on workflow states and transitions, through the status writes they apply to.

use std::collections::BTreeMap;

use cardplan_core::card::Card;
use cardplan_core::module::{
    ADD_INBOX, Caller, CardModule, Effect, InboxKind, LinkGraph, RECORD_DECISION, REQUIRE_FIELD,
    RefReads, Registry, RegistryError, Reject, RuleIssue, TypeConfig, WriteContext, Writer,
    missing_fields,
};
use cardplan_core::status::{
    Auth, ClaimKeys, ImportedStatus, StatusDecision, StatusError, StatusInput, StatusRequest,
    decide, import,
};
use cardplan_core::workflow::{ANY_STATE, RuleDef, StateClass, StateDef, Workflow, WorkflowDef};
use serde_json::{Value, json};

fn rule(name: &str, settings: Value) -> RuleDef {
    RuleDef {
        rule: name.into(),
        settings: settings.as_object().unwrap().clone(),
    }
}

fn require(field: &str) -> RuleDef {
    rule(REQUIRE_FIELD, json!({"field": field}))
}

fn record() -> RuleDef {
    rule(RECORD_DECISION, json!({}))
}

fn def_with(change: impl FnOnce(&mut WorkflowDef)) -> Workflow {
    let mut def = Workflow::deferrable().to_def();
    change(&mut def);
    Workflow::new(def).unwrap()
}

fn on_state(key: &str, rule: RuleDef) -> Workflow {
    def_with(|def| {
        let mut states = def.states.iter_mut();
        states.find(|s| s.key == key).unwrap().rules.push(rule);
    })
}

fn on_move(from: &str, to: &str, rule: RuleDef) -> Workflow {
    def_with(|def| {
        let mut all = def.transitions.iter_mut();
        let t = all.find(|t| t.from == from && t.to == to).unwrap();
        t.rules.push(rule);
    })
}

fn card(state: &str, fields: Value) -> Card {
    let mut card = Card::new(1, "C1", "Pick a store");
    card.fields.insert(
        "plan".into(),
        json!({"_v": 1, "project_id": 1, "plan_id": 1}),
    );
    card.fields
        .insert("type".into(), json!({"_v": 1, "name": "plain"}));
    let mut workflow = json!({"_v": 1, "state": state});
    for (key, value) in fields.as_object().unwrap() {
        workflow[key] = value.clone();
    }
    card.fields.insert("workflow".into(), workflow);
    card
}

fn to(state: &str) -> StatusRequest {
    StatusRequest {
        to: Some(state.into()),
        ..stay()
    }
}

fn stay() -> StatusRequest {
    StatusRequest {
        to: None,
        note: None,
        pr: None,
        todo: vec![],
        ask: vec![],
        if_version: BTreeMap::from([("workflow".into(), 1)]),
        force: false,
        ignore_gates: false,
    }
}

fn forced(request: StatusRequest) -> StatusRequest {
    StatusRequest {
        force: true,
        ..request
    }
}

fn registry() -> Registry {
    Registry::new(vec![], &[]).unwrap()
}

/// Runs `f` with the owner's input for `card` in `workflow`.
fn with_input<T>(workflow: &Workflow, card: &Card, f: impl FnOnce(&StatusInput<'_>) -> T) -> T {
    f(&StatusInput {
        auth: &Auth {
            token_valid: true,
            project_in_scope: true,
            plans: None,
        },
        writer: Writer {
            caller: Caller::Owner,
            actor: "owner",
            now: "2026-12-22T08:00:00.000Z",
            write_id: "w1",
        },
        card: Some(card),
        workflow,
        types: &TypeConfig::parse(&json!({"types": {"plain": {}, "decide": {}}}), &[]).unwrap(),
        links: &LinkGraph::default(),
        refs: &RefReads::default(),
        plan: None,
        decisions: None,
        groups: None,
        data: &[],
        claims: &ClaimKeys {
            presented: None,
            issue_id: "claim".into(),
            issue_hash: "hash".into(),
        },
    })
}

fn write(
    workflow: &Workflow,
    card: &Card,
    request: &StatusRequest,
) -> Result<StatusDecision, StatusError> {
    with_input(workflow, card, |input| decide(&registry(), input, request))
}

fn import_as(
    workflow: &Workflow,
    card: &Card,
    state: &str,
    note: &str,
) -> Result<StatusDecision, StatusError> {
    let status = ImportedStatus {
        to: state.into(),
        note: note.into(),
    };
    with_input(workflow, card, |input| import(&registry(), input, &status))
}

fn missing(result: Result<StatusDecision, StatusError>) -> String {
    match result {
        Err(e @ StatusError::Rejected(_)) => {
            assert_eq!((e.code(), e.status()), ("field_required", 422));
            let StatusError::Rejected(r) = e else {
                unreachable!()
            };
            r.detail.unwrap()
        }
        other => panic!("expected field_required, got {other:?}"),
    }
}

// --- require_field ---

#[test]
fn a_state_rule_holds_whichever_way_the_card_comes() {
    let workflow = def_with(|def| {
        def.states[2].rules.push(require("workflow.pr"));
        let mut short = def.transitions[1].clone();
        short.from = "todo".into();
        def.transitions.push(short);
    });
    for from in ["todo", "doing"] {
        let bare = card(from, json!({}));
        assert_eq!(
            missing(write(&workflow, &bare, &to("review"))),
            "workflow.pr"
        );
        let with_pr = StatusRequest {
            pr: Some(Some(12)),
            ..to("review")
        };
        write(&workflow, &bare, &with_pr).unwrap();
        write(&workflow, &card(from, json!({"pr": 12})), &to("review")).unwrap();
    }
    write(&workflow, &card("review", json!({})), &to("doing")).unwrap();
}

#[test]
fn staying_in_the_state_checks_only_the_fields_the_write_sends() {
    let workflow = on_state("review", require("workflow.pr"));
    let clear = StatusRequest {
        pr: Some(None),
        ..stay()
    };
    let note = StatusRequest {
        note: Some("waiting".into()),
        ..stay()
    };
    let same = card("review", json!({"pr": 12}));
    assert_eq!(missing(write(&workflow, &same, &clear)), "workflow.pr");
    write(&workflow, &card("review", json!({})), &note).unwrap();
}

#[test]
fn a_transition_rule_holds_only_on_its_own_transition() {
    let workflow = on_move("review", "doing", require("workflow.note"));
    let back = card("review", json!({"pr": 1}));
    assert_eq!(
        missing(write(&workflow, &back, &to("doing"))),
        "workflow.note"
    );
    write(&workflow, &card("todo", json!({})), &to("doing")).unwrap();
}

#[test]
fn a_transition_from_any_state_brings_its_rules_but_not_to_an_import() {
    let workflow = def_with(|def| {
        let mut drop = def.transitions[4].clone();
        drop.from = ANY_STATE.into();
        drop.rules.push(require("workflow.note"));
        def.transitions.push(drop);
    });
    let doing = card("doing", json!({}));
    assert_eq!(
        missing(write(&workflow, &doing, &to("deferred"))),
        "workflow.note"
    );
    // The transition that names the state takes its place, without its rules.
    write(&workflow, &card("todo", json!({})), &to("deferred")).unwrap();
    import_as(&workflow, &doing, "deferred", "").unwrap();
}

#[test]
fn this_write_wants_the_field_in_the_request() {
    let settings = json!({"field": "workflow.note", "this_write": true});
    let workflow = on_move("review", "doing", rule(REQUIRE_FIELD, settings));
    let old_note = card("review", json!({"note": "old"}));
    assert_eq!(
        missing(write(&workflow, &old_note, &to("doing"))),
        "workflow.note"
    );
    let with = |note: &str| StatusRequest {
        note: Some(note.into()),
        ..to("doing")
    };
    assert_eq!(
        missing(write(&workflow, &old_note, &with(" "))),
        "workflow.note"
    );
    write(&workflow, &old_note, &with("old")).unwrap();
}

#[test]
fn blank_text_and_empty_lists_do_not_count_as_a_value() {
    let workflow = on_state("doing", require("extra.v"));
    let holding = |value: Value| {
        let mut card = card("todo", json!({}));
        card.fields
            .insert("extra".into(), json!({"_v": 1, "v": value}));
        card
    };
    for empty in [json!(null), json!(""), json!("  "), json!([])] {
        assert_eq!(
            missing(write(&workflow, &holding(empty), &to("doing"))),
            "extra.v"
        );
    }
    assert_eq!(
        missing(write(&workflow, &card("todo", json!({})), &to("doing"))),
        "extra.v"
    );
    for value in [json!(0), json!(false), json!("x"), json!(["x"])] {
        write(&workflow, &holding(value), &to("doing")).unwrap();
    }
}

#[test]
fn force_and_import_skip_require_field() {
    let workflow = on_state("review", require("workflow.pr"));
    let card = card("doing", json!({}));
    write(&workflow, &card, &forced(to("review"))).unwrap();
    import_as(&workflow, &card, "review", "").unwrap();
}

// --- record_decision ---

#[test]
fn finishing_records_the_note_even_with_force_or_by_import() {
    let workflow = on_state("done", record());
    let recorded = Effect::RecordDecision {
        title: "Pick a store".into(),
        body: "SQLite".into(),
    };
    let ready = card("review", json!({"note": "SQLite"}));
    let done = write(&workflow, &ready, &to("done")).unwrap();
    assert_eq!(done.effects, std::slice::from_ref(&recorded));
    let done = write(
        &workflow,
        &card("todo", json!({"note": "SQLite"})),
        &forced(to("done")),
    );
    assert_eq!(done.unwrap().effects, std::slice::from_ref(&recorded));
    let done = import_as(&workflow, &card("todo", json!({})), "done", "SQLite");
    assert_eq!(done.unwrap().effects, [recorded]);

    let bare = card("review", json!({}));
    for result in [
        write(&workflow, &bare, &to("done")),
        write(&workflow, &bare, &forced(to("done"))),
        import_as(&workflow, &bare, "done", ""),
    ] {
        assert_eq!(result.unwrap_err().code(), "decision_empty");
    }
}

#[test]
fn a_recorded_decision_locks_the_note_and_reopens_on_leaving() {
    let workflow = on_state("done", record());
    let done = card("done", json!({"note": "SQLite"}));
    let edit = StatusRequest {
        note: Some("Postgres".into()),
        ..stay()
    };
    for request in [edit.clone(), forced(edit)] {
        let refused = write(&workflow, &done, &request).unwrap_err();
        assert_eq!(refused.code(), "decision_locked");
    }
    let back = write(&workflow, &done, &forced(to("review"))).unwrap();
    assert_eq!(back.effects, [Effect::ReopenDecisions]);
}

#[test]
fn a_move_between_done_states_keeps_the_decision() {
    let workflow = def_with(|def| {
        def.states[3].rules.push(record());
        let mut second = def.states[3].clone();
        second.key = "released".into();
        def.states.push(second);
    });
    registry().check_rules(&workflow).unwrap();
    let done = card("done", json!({"note": "SQLite"}));
    let moved = write(&workflow, &done, &forced(to("released"))).unwrap();
    assert_eq!(moved.effects, []);
}

// --- checking a workflow's rules ---

fn issues(registry: &Registry, workflow: &Workflow) -> Vec<(String, String)> {
    let found = registry.check_rules(workflow).unwrap_err();
    found
        .into_iter()
        .map(|RuleIssue { path, detail }| (path, detail))
        .collect()
}

#[test]
fn rules_must_be_known_and_take_their_settings() {
    let good = def_with(|def| {
        def.states[2].rules = vec![require("workflow.pr"), require("extra.reviewer")];
        def.states[3].rules = vec![record()];
        def.transitions[2].rules = vec![rule(
            REQUIRE_FIELD,
            json!({"field": "workflow.note", "this_write": true}),
        )];
    });
    registry().check_rules(&good).unwrap();

    let field = "expected a card field a write can fill in";
    for (settings, key, detail) in [
        (json!({}), "field", field),
        (json!({"field": 3}), "field", field),
        (json!({"field": "pr"}), "field", field),
        (json!({"field": "a.b.c"}), "field", field),
        (json!({"field": "workflow.nope"}), "field", field),
        (json!({"field": "workflow.claim_hash"}), "field", field),
        (json!({"field": "lifecycle.merged_into"}), "field", field),
        (json!({"field": "decision.note"}), "field", field),
        (json!({"field": "title.x"}), "field", field),
        (
            json!({"field": "workflow.pr", "a/b": 1}),
            "a~1b",
            "not a known setting",
        ),
        (
            json!({"field": "workflow.pr", "this_write": 1}),
            "this_write",
            "expected true or false",
        ),
        (
            json!({"field": "extra.v", "this_write": true}),
            "this_write",
            "a status write cannot send this field",
        ),
    ] {
        let workflow = on_state("review", rule(REQUIRE_FIELD, settings));
        assert_eq!(
            issues(&registry(), &workflow),
            [(format!("/states/2/rules/0/{key}"), detail.to_owned())]
        );
    }
    let unknown = on_move("doing", "review", rule("fly", json!({})));
    assert_eq!(
        issues(&registry(), &unknown),
        [(
            "/transitions/1/rules/0/rule".to_owned(),
            "no module provides this rule".to_owned()
        )]
    );
}

#[test]
fn record_decision_stands_on_every_done_state_and_nowhere_else() {
    let only = "only a done state takes this rule";
    let every = "every done state of the workflow needs this rule";
    let at = |path: &str, detail: &str| vec![(path.to_owned(), detail.to_owned())];
    assert_eq!(
        issues(&registry(), &on_state("review", record())),
        at("/states/2/rules/0", only)
    );
    assert_eq!(
        issues(&registry(), &on_move("review", "done", record())),
        at("/transitions/3/rules/0", only)
    );
    let partial = def_with(|def| {
        def.states[3].rules.push(record());
        def.states.push(StateDef {
            key: "released".into(),
            label: "released".into(),
            class: StateClass::Done,
            rules: vec![],
        });
    });
    assert_eq!(
        issues(&registry(), &partial),
        at("/states/3/rules/0", every)
    );
}

#[test]
fn a_rule_is_written_as_its_name_next_to_its_settings() {
    let written = json!({"rule": "require_field", "field": "workflow.pr"});
    assert_eq!(RuleDef::from_json(&written), Some(require("workflow.pr")));
    for bad in [json!("record_decision"), json!({}), json!({"rule": 1})] {
        assert_eq!(RuleDef::from_json(&bad), None);
    }
}

// --- the built-in workflows with rules ---

#[test]
fn the_rules_of_the_builtins_are_valid() {
    for workflow in Workflow::builtins() {
        registry().check_rules(&workflow).unwrap();
    }
}

#[test]
fn the_pr_workflows_need_a_pr_from_review_on_and_the_decide_one_a_note() {
    for (workflow, done) in [
        (Workflow::merge_pr(), "merged"),
        (Workflow::deferrable_pr(), "done"),
    ] {
        for (from, to_) in [("doing", "review"), ("review", done)] {
            let result = write(&workflow, &card(from, json!({})), &to(to_));
            assert_eq!(missing(result), "workflow.pr");
            write(&workflow, &card(from, json!({"pr": 1})), &to(to_)).unwrap();
        }
        write(&workflow, &card("todo", json!({})), &to("doing")).unwrap();
    }
    let decide = Workflow::deferrable_decide();
    let result = write(&decide, &card("review", json!({})), &to("done"));
    assert_eq!(result.unwrap_err().code(), "decision_empty");
}

// --- add_inbox ---

fn inbox(kind: &str, text: &str) -> RuleDef {
    rule(ADD_INBOX, json!({"kind": kind, "text": text}))
}

#[test]
fn moving_there_adds_the_inbox_items_even_with_force_but_not_by_import() {
    let mut both = on_state("review", inbox("ask", "Look at it")).to_def();
    let mut all = both.transitions.iter_mut();
    let step = all.find(|t| t.from == "doing" && t.to == "review").unwrap();
    step.rules.push(inbox("todo", "Tell the team"));
    let workflow = Workflow::new(both).unwrap();
    let item = |kind, text: &str| Effect::AddInbox {
        kind,
        text: text.into(),
    };
    let ask = item(InboxKind::Ask, "Look at it");
    let doing = card("doing", json!({}));

    let request = StatusRequest {
        todo: vec!["mine".into()],
        ..to("review")
    };
    // The rules' items come before the write's own.
    let decided = write(&workflow, &doing, &request).unwrap();
    let told = item(InboxKind::Todo, "Tell the team");
    let mine = item(InboxKind::Todo, "mine");
    assert_eq!(decided.effects, [ask.clone(), told.clone(), mine]);

    let decided = write(&workflow, &doing, &forced(to("review"))).unwrap();
    assert_eq!(decided.effects, [ask.clone(), told]);
    // Force comes by no transition of the workflow here, so only the state's rule holds.
    let decided = write(&workflow, &card("todo", json!({})), &forced(to("review"))).unwrap();
    assert_eq!(decided.effects, [ask]);

    let note = StatusRequest {
        note: Some("waiting".into()),
        ..stay()
    };
    let stays = write(&workflow, &card("review", json!({})), &note).unwrap();
    assert!(stays.effects.is_empty());
    let imported = import_as(&workflow, &doing, "review", "").unwrap();
    assert!(imported.effects.is_empty());
}

#[test]
fn add_inbox_takes_a_kind_and_a_text_of_a_notes_length() {
    let ok = on_state("review", inbox("todo", &"字".repeat(200)));
    registry().check_rules(&ok).unwrap();
    let text = "expected text of 1 to 200 characters";
    for (settings, key, detail) in [
        (json!({"text": "x"}), "kind", "expected todo or ask"),
        (
            json!({"kind": "note", "text": "x"}),
            "kind",
            "expected todo or ask",
        ),
        (json!({"kind": "ask"}), "text", text),
        (json!({"kind": "ask", "text": "  "}), "text", text),
        (
            json!({"kind": "ask", "text": "x".repeat(201)}),
            "text",
            text,
        ),
        (
            json!({"kind": "ask", "text": "x", "to": "owner"}),
            "to",
            "not a known setting",
        ),
    ] {
        let workflow = on_state("review", rule(ADD_INBOX, settings));
        assert_eq!(
            issues(&registry(), &workflow),
            [(format!("/states/2/rules/0/{key}"), detail.to_owned())]
        );
    }
}

// --- rules of plugins ---

/// A plugin that provides `rules` and refuses every write one of them applies to.
struct Guard(&'static [&'static str]);

impl CardModule for Guard {
    fn name(&self) -> &'static str {
        "guard"
    }
    fn rules(&self) -> &'static [&'static str] {
        self.0
    }
    fn check(&self, ctx: &WriteContext<'_>) -> Result<(), Reject> {
        match ctx.rules.first() {
            None => Ok(()),
            Some(r) => Err(Reject::new("guard", "guard.guarded").with_detail(r.rule.as_str())),
        }
    }
}

#[test]
fn a_plugin_names_its_rules_after_itself() {
    let build = |rules| Registry::new(vec![Box::new(Guard(rules))], &[]);
    assert!(build(&["guard.stop"]).is_ok());
    for bad in ["stop", "require_field", "guard.", "guard.a.b", "other.stop"] {
        let rules: &'static [&'static str] = Box::leak(Box::new([bad]));
        assert_eq!(
            build(rules).err().unwrap(),
            [RegistryError::RuleOutsideNamespace {
                module: "guard".into(),
                rule: bad.into()
            }]
        );
    }
}

#[test]
fn a_plugin_sees_only_its_own_rules_for_the_write() {
    let guarded = Registry::new(vec![Box::new(Guard(&["guard.stop"]))], &[]).unwrap();
    let workflow = def_with(|def| {
        def.states[2].rules = vec![require("workflow.pr"), rule("guard.stop", json!({}))];
    });
    guarded.check_rules(&workflow).unwrap();
    let code = |from: &str, target: &str| {
        let card = card(from, json!({"pr": 1}));
        let result = with_input(&workflow, &card, |i| decide(&guarded, i, &to(target)));
        result.map(|_| ()).map_err(|e| e.code())
    };
    assert_eq!(code("todo", "doing"), Ok(()));
    assert_eq!(code("doing", "review"), Err("guard.guarded"));
}

/// A plugin whose rule asks for `0`.
struct Asks(Effect);

impl CardModule for Asks {
    fn name(&self) -> &'static str {
        "asks"
    }
    fn rules(&self) -> &'static [&'static str] {
        &["asks.tell"]
    }
    fn on_change(&self, _: &WriteContext<'_>) -> Result<Vec<Effect>, Reject> {
        Ok(vec![self.0.clone()])
    }
}

#[test]
fn a_plugins_rule_takes_effect_on_a_card_whose_type_does_not_list_it() {
    let workflow = on_state("review", rule("asks.tell", json!({})));
    let run = |effect: &Effect, target: &str| {
        let plugin = Box::new(Asks(effect.clone()));
        let registry = Registry::new(vec![plugin], &[]).unwrap();
        let card = card("doing", json!({}));
        let forced = forced(to(target));
        with_input(&workflow, &card, |i| decide(&registry, i, &forced)).map(|d| d.effects)
    };
    let tell = Effect::AddInbox {
        kind: InboxKind::Ask,
        text: "Look".into(),
    };
    assert_eq!(run(&tell, "review").unwrap(), std::slice::from_ref(&tell));
    // No rule applies there, and the type does not list the plugin.
    assert!(run(&tell, "todo").unwrap().is_empty());
    // The card holds none of the plugin's fields.
    let own = Effect::SetOwnFields(json!({"told": true}));
    let refused = run(&own, "review");
    assert!(matches!(refused, Err(StatusError::Bug(ref m)) if m.contains("does not list it")));
}

#[test]
fn a_workflow_with_a_bad_rule_anywhere_stops_every_status_write() {
    let misspelt = json!({"field": "workflow.pr", "thisWrite": true});
    let partial = def_with(|def| {
        let mut second = def.states[3].clone();
        second.key = "released".into();
        def.states.push(second);
        def.states[3].rules.push(record());
    });
    for workflow in [
        on_state("review", rule("guard.stop", json!({}))),
        on_state("review", record()),
        on_move("review", "done", record()),
        on_state("done", rule(REQUIRE_FIELD, misspelt)),
        partial,
    ] {
        let doing = card("todo", json!({"note": "SQLite", "pr": 1}));
        for result in [
            write(&workflow, &doing, &to("doing")),
            write(&workflow, &doing, &forced(to("done"))),
            write(&workflow, &doing, &stay()),
            import_as(&workflow, &doing, "done", "SQLite"),
        ] {
            assert!(matches!(result, Err(StatusError::Bug(_))), "{result:?}");
        }
    }
}

// --- missing_fields ---

#[test]
fn missing_fields_names_what_a_move_still_needs() {
    let wf = on_state("doing", require("workflow.pr"));
    let missing = |wf: &Workflow, card: &Card, to: &str| missing_fields(wf, card, to);
    assert_eq!(
        missing(&wf, &card("todo", json!({})), "doing"),
        ["workflow.pr"]
    );
    let filled = card("todo", json!({"pr": 7}));
    assert!(missing(&wf, &filled, "doing").is_empty());
    assert!(missing(&wf, &card("doing", json!({})), "done").is_empty());

    // The write itself must send it, whatever the card holds.
    let sent = rule(
        REQUIRE_FIELD,
        json!({"field": "workflow.pr", "this_write": true}),
    );
    let wf = on_state("doing", sent);
    assert_eq!(missing(&wf, &filled, "doing"), ["workflow.pr"]);

    // A transition's rule counts only for that move, and a field is named once.
    let mut both = on_move("todo", "doing", require("workflow.pr")).to_def();
    let mut states = both.states.iter_mut();
    let doing = states.find(|s| s.key == "doing").unwrap();
    doing.rules.push(require("workflow.pr"));
    doing.rules.push(require("effort.level"));
    let both = Workflow::new(both).unwrap();
    assert_eq!(
        missing(&both, &card("todo", json!({})), "doing"),
        ["workflow.pr", "effort.level"]
    );
}

#[test]
fn missing_fields_asks_for_the_note_a_decision_records() {
    let wf = on_state("done", record());
    for note in [json!({}), json!({"note": "  "})] {
        assert_eq!(
            missing_fields(&wf, &card("doing", note), "done"),
            ["workflow.note"]
        );
    }
    assert!(missing_fields(&wf, &card("doing", json!({"note": "Use A."})), "done").is_empty());
    assert!(missing_fields(&wf, &card("done", json!({})), "done").is_empty());
}
