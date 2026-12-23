use std::collections::BTreeMap;

use cardplan_core::card::Card;
use cardplan_core::error::{Error, FieldReason};
use cardplan_core::module::{
    Caller, CardModule, Effect, InboxKind, IndexRow, LinkEnd, LinkGraph, LinkKind, LinkedCard,
    Operation, PlanSettings, ReadSpec, RefReads, Registry, TypeConfig, Writer,
};
use cardplan_core::schema::{DataSchema, Layer, SchemaDef, merge};
use cardplan_core::status::{
    Auth, ClaimKeys, StatusDecision, StatusError, StatusInput, StatusRequest, decide, plan_reads,
};
use cardplan_core::workflow::{StateClass, Workflow};
use serde_json::{Value, json};

use LinkKind::{Finish, Start};

const NOW: &str = "2026-12-11T08:00:00.000Z";
const EARLIER: &str = "2026-12-10T08:00:00.000Z";

fn types() -> TypeConfig {
    TypeConfig::parse(
        &json!({"types": {
            "code": {},
            "decide": {},
            "plain": {}
        }}),
        &[],
    )
    .unwrap()
}

/// Card 1 in plan 10, of type `ty`, in `state`.
fn card(ty: &str, state: &str) -> Card {
    let mut card = Card::new(1, "C1", "Pick a store");
    card.fields.insert(
        "plan".into(),
        json!({"_v": 1, "project_id": 1, "plan_id": 10}),
    );
    card.fields
        .insert("type".into(), json!({"_v": 1, "name": ty}));
    card.fields
        .insert("workflow".into(), json!({"_v": 1, "state": state}));
    card.fields.insert("lifecycle".into(), json!({"_v": 1}));
    card.fields
        .insert("links".into(), json!({"_v": 1, "items": []}));
    card
}

fn set(card: &mut Card, schema: &str, field: &str, value: Value) {
    card.fields.get_mut(schema).unwrap()[field] = value;
}

/// An active card claimed with the claim whose hash is `held`.
fn claimed(ty: &str, state: &str) -> Card {
    let mut card = card(ty, state);
    set(&mut card, "workflow", "claim_hash", json!("held"));
    set(&mut card, "workflow", "claimed_at", json!(EARLIER));
    card
}

fn link(card: &mut Card, to: i64, kind: LinkKind) {
    let items = card.fields["links"]["items"].as_array_mut().unwrap();
    items.push(json!({"to": to, "kind": kind.as_str()}));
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

struct World {
    card: Option<Card>,
    workflow: Workflow,
    types: TypeConfig,
    links: LinkGraph,
    auth: Auth,
    caller: Caller,
    keys: ClaimKeys,
    data: Vec<DataSchema>,
}

impl World {
    fn new(card: Card) -> World {
        let workflow = match card.fields["type"]["name"].as_str() {
            Some("code") => Workflow::merge_pr(),
            Some("decide") => Workflow::deferrable_decide(),
            _ => Workflow::deferrable(),
        };
        World {
            card: Some(card),
            workflow,
            types: types(),
            links: LinkGraph::default(),
            auth: session(),
            caller: Caller::Session,
            keys: ClaimKeys {
                presented: Some("held".into()),
                issue_id: "claim-new".into(),
                issue_hash: "fresh".into(),
            },
            data: vec![],
        }
    }

    fn owner(mut self) -> World {
        self.caller = Caller::Owner;
        self.keys.presented = None;
        self
    }

    fn ends(mut self, ends: Vec<LinkEnd>) -> World {
        self.links.ends = ends;
        self
    }

    fn run(&self, request: &StatusRequest) -> Result<StatusDecision, StatusError> {
        self.run_in(&Registry::new(vec![], &[]).unwrap(), None, request)
    }

    fn run_in(
        &self,
        registry: &Registry,
        plan: Option<&PlanSettings>,
        request: &StatusRequest,
    ) -> Result<StatusDecision, StatusError> {
        let data: Vec<&DataSchema> = self.data.iter().collect();
        let input = StatusInput {
            auth: &self.auth,
            writer: Writer {
                caller: self.caller,
                actor: "agent",
                now: NOW,
                write_id: "w1",
            },
            card: self.card.as_ref(),
            workflow: &self.workflow,
            types: &self.types,
            links: &self.links,
            refs: &RefReads::default(),
            plan,
            decisions: None,
            groups: None,
            data: &data,
            claims: &self.keys,
        };
        decide(registry, &input, request)
    }

    fn code(&self, request: &StatusRequest) -> &'static str {
        match self.run(request) {
            Err(e) => e.code(),
            Ok(d) => panic!("expected a refusal, got {d:?}"),
        }
    }
}

fn session() -> Auth {
    Auth {
        token_valid: true,
        project_in_scope: true,
        plans: None,
    }
}

fn to(state: &str) -> StatusRequest {
    StatusRequest {
        to: Some(state.into()),
        ..note_only(None)
    }
}

fn note_only(note: Option<&str>) -> StatusRequest {
    StatusRequest {
        to: None,
        note: note.map(str::to_owned),
        pr: None,
        todo: vec![],
        ask: vec![],
        if_version: BTreeMap::from([("workflow".to_owned(), 1)]),
        force: false,
        ignore_gates: false,
    }
}

fn workflow(d: &StatusDecision) -> &Value {
    &d.card.fields["workflow"]
}

// --- token and scope ---

#[test]
fn an_invalid_token_is_refused_first() {
    let mut world = World::new(card("plain", "todo"));
    world.auth.token_valid = false;
    world.auth.project_in_scope = false;
    world.card = None;
    assert_eq!(world.code(&to("doing")), "token_invalid");
    assert_eq!(world.run(&to("doing")).unwrap_err().status(), 401);
}

#[test]
fn a_project_outside_the_token_is_out_of_scope() {
    let mut world = World::new(card("plain", "todo"));
    world.auth.project_in_scope = false;
    world.card = None;
    assert_eq!(world.code(&to("doing")), "out_of_scope");
    assert_eq!(world.run(&to("doing")).unwrap_err().status(), 403);
}

#[test]
fn a_plan_outside_a_plan_bound_session_is_out_of_scope() {
    let mut world = World::new(card("plain", "todo"));
    world.auth.plans = Some(vec![11]);
    assert_eq!(world.code(&to("doing")), "out_of_scope");
    world.auth.plans = Some(vec![11, 10]);
    world.run(&to("doing")).unwrap();
}

#[test]
fn a_plan_bound_session_gets_out_of_scope_for_a_missing_card() {
    let mut world = World::new(card("plain", "todo"));
    world.auth.plans = Some(vec![10]);
    world.card = None;
    assert_eq!(world.code(&to("doing")), "out_of_scope");
}

#[test]
fn a_session_may_not_force_or_ignore_gates() {
    let world = World::new(card("plain", "todo"));
    let forced = StatusRequest {
        force: true,
        ..to("doing")
    };
    assert_eq!(world.code(&forced), "out_of_scope");
    let ignoring = StatusRequest {
        ignore_gates: true,
        ..to("doing")
    };
    assert_eq!(world.code(&ignoring), "out_of_scope");
}

// --- card marks ---

#[test]
fn a_missing_card_is_not_found() {
    let mut world = World::new(card("plain", "todo"));
    world.card = None;
    assert_eq!(world.code(&to("doing")), "not_found");
    assert_eq!(world.run(&to("doing")).unwrap_err().status(), 404);
}

#[test]
fn an_archived_card_refuses_status_and_note_writes_before_other_checks() {
    let mut c = claimed("plain", "doing");
    set(&mut c, "lifecycle", "archived_at", json!(EARLIER));
    set(&mut c, "lifecycle", "merged_into", json!(2));
    let mut world = World::new(c);
    world.keys.presented = Some("other".into());
    let mut stale = note_only(Some("x"));
    stale.if_version.insert("workflow".into(), 9);
    assert_eq!(world.code(&stale), "card_archived");
    assert_eq!(world.code(&to("review")), "card_archived");
    assert_eq!(world.owner().code(&to("review")), "card_archived");
}

#[test]
fn a_merged_card_refuses_status_and_note_writes_before_the_claim() {
    let mut c = claimed("plain", "doing");
    set(&mut c, "lifecycle", "merged_into", json!(2));
    let mut world = World::new(c);
    world.keys.presented = Some("other".into());
    assert_eq!(world.code(&note_only(Some("x"))), "card_merged");
    let forced = StatusRequest {
        force: true,
        ..to("review")
    };
    assert_eq!(world.owner().code(&forced), "card_merged");
}

// --- claims ---

#[test]
fn a_session_without_the_matching_claim_gets_already_claimed() {
    let mut world = World::new(claimed("plain", "doing"));
    world.keys.presented = Some("other".into());
    assert_eq!(world.code(&to("review")), "already_claimed");
    assert_eq!(world.run(&to("review")).unwrap_err().status(), 409);
    world.keys.presented = None;
    assert_eq!(world.code(&note_only(Some("x"))), "already_claimed");
}

#[test]
fn an_active_card_without_a_claim_matches_no_claim() {
    let mut world = World::new(card("plain", "doing"));
    world.keys.presented = None;
    assert_eq!(world.code(&to("review")), "already_claimed");
}

#[test]
fn the_claim_is_checked_before_the_version() {
    let mut world = World::new(claimed("plain", "doing"));
    world.keys.presented = Some("other".into());
    let mut stale = to("review");
    stale.if_version.insert("workflow".into(), 9);
    assert_eq!(world.code(&stale), "already_claimed");
}

#[test]
fn a_session_may_not_write_in_place_on_an_unclaimed_card() {
    let world = World::new(card("plain", "todo"));
    assert_eq!(world.code(&note_only(Some("x"))), "bad_transition");
    assert_eq!(world.code(&to("todo")), "bad_transition");
    let pr = StatusRequest {
        pr: Some(Some(3)),
        ..note_only(None)
    };
    assert_eq!(world.code(&pr), "bad_transition");
    let todo = StatusRequest {
        todo: vec!["check".into()],
        ..note_only(None)
    };
    assert_eq!(world.code(&todo), "bad_transition");
}

#[test]
fn a_session_may_defer_and_restore_an_unclaimed_card() {
    let world = World::new(card("plain", "todo"));
    let d = world.run(&to("deferred")).unwrap();
    assert_eq!(workflow(&d)["state"], "deferred");
    assert_eq!(d.claim_id, None);
    let world = World::new(card("plain", "deferred"));
    let d = world.run(&to("todo")).unwrap();
    assert_eq!(workflow(&d)["state"], "todo");
}

#[test]
fn entering_the_active_class_issues_a_claim() {
    let world = World::new(card("plain", "todo"));
    let d = world.run(&to("doing")).unwrap();
    assert_eq!(d.claim_id.as_deref(), Some("claim-new"));
    assert_eq!(d.claim_hash.as_deref(), Some("fresh"));
    assert_eq!(workflow(&d)["claim_hash"], "fresh");
    assert_eq!(workflow(&d)["claimed_at"], NOW);
}

#[test]
fn moves_and_notes_inside_the_active_class_keep_the_claim() {
    let world = World::new(claimed("plain", "doing"));
    for request in [to("review"), note_only(Some("halfway"))] {
        let d = world.run(&request).unwrap();
        assert_eq!(d.claim_id, None);
        assert_eq!(d.claim_hash, None);
        assert_eq!(workflow(&d)["claim_hash"], "held");
        assert_eq!(workflow(&d)["claimed_at"], EARLIER);
    }
}

#[test]
fn leaving_the_active_class_clears_the_claim() {
    let world = World::new(claimed("plain", "review"));
    let d = world.run(&to("done")).unwrap();
    assert!(workflow(&d).get("claim_hash").is_none());
    assert!(workflow(&d).get("claimed_at").is_none());
    assert_eq!(d.claim_id, None);
}

#[test]
fn the_owner_needs_no_claim_and_keeps_it_without_force() {
    let world = World::new(claimed("plain", "doing")).owner();
    let d = world.run(&to("review")).unwrap();
    assert_eq!(workflow(&d)["claim_hash"], "held");
    assert_eq!(d.claim_id, None);
}

#[test]
fn the_owner_takes_over_an_active_card_with_force() {
    let world = World::new(claimed("plain", "doing")).owner();
    for request in [to("review"), note_only(Some("mine now"))] {
        let forced = StatusRequest {
            force: true,
            ..request
        };
        let d = world.run(&forced).unwrap();
        assert_eq!(d.claim_id.as_deref(), Some("claim-new"));
        assert_eq!(workflow(&d)["claim_hash"], "fresh");
        assert_eq!(workflow(&d)["claimed_at"], NOW);
    }
}

#[test]
fn the_owner_claims_when_entering_the_active_class() {
    let world = World::new(card("plain", "todo")).owner();
    let d = world.run(&to("doing")).unwrap();
    assert_eq!(d.claim_id.as_deref(), Some("claim-new"));
}

#[test]
fn a_session_gets_field_invalid_for_an_unknown_target_on_an_unclaimed_card() {
    let world = World::new(card("plain", "todo"));
    assert_eq!(world.code(&to("shipped")), "field_invalid");
}

#[test]
fn a_session_may_not_finish_an_unclaimed_card_even_when_the_table_allows_it() {
    let mut def = Workflow::deferrable().to_def();
    def.transitions
        .push(cardplan_core::workflow::TransitionDef {
            from: "todo".into(),
            to: "done".into(),
            by: vec![Caller::Session, Caller::Owner],
            rules: vec![],
        });
    let mut world = World::new(card("plain", "todo"));
    world.workflow = Workflow::new(def).unwrap();
    assert_eq!(world.code(&to("done")), "bad_transition");
    let owner = World {
        workflow: world.workflow.clone(),
        ..World::new(card("plain", "todo")).owner()
    };
    owner.run(&to("done")).unwrap();
}

/// A plugin that refuses with codes that end like the core's own.
struct Refuser(&'static str);

impl CardModule for Refuser {
    fn name(&self) -> &'static str {
        "refuser"
    }
    fn every_type(&self) -> bool {
        true
    }
    fn check(
        &self,
        _: &cardplan_core::module::WriteContext<'_>,
    ) -> Result<(), cardplan_core::module::Reject> {
        Err(cardplan_core::module::Reject::new("refuser", self.0))
    }
}

#[test]
fn a_plugins_refusal_is_not_taken_for_the_cores() {
    let world = World::new(claimed("plain", "doing"));
    for code in ["refuser.not_ready", "refuser.gate_open", "refuser.conflict"] {
        let registry = Registry::new(vec![Box::new(Refuser(code))], &[]).unwrap();
        match world.run_in(&registry, None, &to("review")) {
            Err(e @ StatusError::Rejected(_)) => assert_eq!((e.code(), e.status()), (code, 422)),
            other => panic!("expected the plugin's refusal, got {other:?}"),
        }
    }
}

// --- ifVersion ---

#[test]
fn a_stale_version_is_a_conflict() {
    let world = World::new(claimed("plain", "doing"));
    let mut stale = to("review");
    stale.if_version.insert("workflow".into(), 2);
    assert_eq!(world.code(&stale), "version_conflict");
    assert_eq!(world.run(&stale).unwrap_err().status(), 409);
}

#[test]
fn the_version_is_compared_even_when_nothing_changes() {
    let world = World::new(claimed("plain", "doing"));
    let mut stale = to("doing");
    stale.if_version.insert("workflow".into(), 2);
    assert_eq!(world.code(&stale), "version_conflict");
}

#[test]
fn a_missing_or_unknown_version_key_is_refused() {
    let world = World::new(claimed("plain", "doing"));
    let mut missing = to("review");
    missing.if_version.clear();
    assert_eq!(world.code(&missing), "if_version_missing");
    assert_eq!(world.run(&missing).unwrap_err().status(), 400);
    let mut unknown = to("review");
    unknown.if_version.insert("wrokflow".into(), 1);
    assert_eq!(world.code(&unknown), "if_version_unknown");
}

#[test]
fn the_version_is_checked_before_the_transition() {
    let world = World::new(claimed("plain", "doing"));
    let mut stale = to("done");
    stale.if_version.insert("workflow".into(), 2);
    assert_eq!(world.code(&stale), "version_conflict");
}

// --- transitions ---

#[test]
fn a_move_outside_the_table_is_a_bad_transition() {
    let world = World::new(claimed("plain", "doing"));
    assert_eq!(world.code(&to("done")), "bad_transition");
    assert_eq!(world.run(&to("done")).unwrap_err().status(), 422);
    assert_eq!(world.owner().code(&to("done")), "bad_transition");
}

#[test]
fn force_skips_the_transition_table() {
    let world = World::new(claimed("plain", "doing")).owner();
    let forced = StatusRequest {
        force: true,
        ..to("done")
    };
    assert_eq!(workflow(&world.run(&forced).unwrap())["state"], "done");
}

#[test]
fn an_unknown_state_is_field_invalid_even_with_force() {
    let world = World::new(claimed("plain", "doing"));
    assert_eq!(world.code(&to("shipped")), "field_invalid");
    let forced = StatusRequest {
        force: true,
        ..to("shipped")
    };
    match World::new(claimed("plain", "doing")).owner().run(&forced) {
        Err(StatusError::Invalid(Error::FieldInvalid(errors))) => {
            assert_eq!(errors[0].path, "/to");
            assert_eq!(errors[0].reason, FieldReason::NotInEnum);
        }
        other => panic!("expected field_invalid, got {other:?}"),
    }
}

// --- fields ---

#[test]
fn omitted_fields_keep_their_values() {
    let mut c = claimed("code", "doing");
    set(&mut c, "workflow", "note", json!("started"));
    set(&mut c, "workflow", "pr", json!(7));
    let d = World::new(c).run(&to("review")).unwrap();
    assert_eq!(workflow(&d)["note"], "started");
    assert_eq!(workflow(&d)["pr"], 7);
}

#[test]
fn null_clears_the_pr_and_an_empty_note_clears_the_note() {
    let mut c = claimed("plain", "doing");
    set(&mut c, "workflow", "note", json!("started"));
    set(&mut c, "workflow", "pr", json!(7));
    let request = StatusRequest {
        pr: Some(None),
        ..note_only(Some(""))
    };
    let d = World::new(c).run(&request).unwrap();
    assert!(workflow(&d).get("pr").is_none());
    assert_eq!(workflow(&d)["note"], "");
}

#[test]
fn a_note_is_limited_to_200_characters() {
    let world = World::new(claimed("plain", "doing"));
    let long = "字".repeat(200);
    world.run(&note_only(Some(&long))).unwrap();
    let too_long = "字".repeat(201);
    match world.run(&note_only(Some(&too_long))) {
        Err(StatusError::Invalid(Error::FieldInvalid(errors))) => {
            assert_eq!(errors[0].path, "/note");
            assert_eq!(errors[0].reason, FieldReason::TooLong { max: 200 });
        }
        other => panic!("expected field_invalid, got {other:?}"),
    }
}

// --- field_required ---

#[test]
fn entering_review_without_a_pr_is_refused() {
    let world = World::new(claimed("code", "doing"));
    assert_eq!(world.code(&to("review")), "field_required");
    let with_pr = StatusRequest {
        pr: Some(Some(12)),
        ..to("review")
    };
    assert_eq!(workflow(&world.run(&with_pr).unwrap())["pr"], 12);
}

#[test]
fn clearing_the_pr_in_review_is_refused() {
    let mut c = claimed("code", "review");
    set(&mut c, "workflow", "pr", json!(12));
    let world = World::new(c);
    let clear = StatusRequest {
        pr: Some(None),
        ..note_only(None)
    };
    assert_eq!(world.code(&clear), "field_required");
    let clear_and_stay = StatusRequest {
        pr: Some(None),
        ..to("review")
    };
    assert_eq!(world.code(&clear_and_stay), "field_required");
}

#[test]
fn a_note_alone_does_not_check_the_pr() {
    let world = World::new(claimed("code", "review"));
    world.run(&note_only(Some("waiting"))).unwrap();
}

#[test]
fn force_skips_the_pr() {
    let world = World::new(claimed("code", "doing")).owner();
    let forced = StatusRequest {
        force: true,
        ..to("review")
    };
    world.run(&forced).unwrap();
}

#[test]
fn a_missing_pr_comes_before_the_gates() {
    // A plan whose code cards can move from todo straight to review.
    let mut world = World::new(card("code", "todo")).owner();
    let mut def = Workflow::merge_pr().to_def();
    def.transitions
        .push(cardplan_core::workflow::TransitionDef {
            from: "todo".into(),
            to: "review".into(),
            by: vec![Caller::Session, Caller::Owner],
            rules: vec![],
        });
    world.workflow = Workflow::new(def).unwrap();
    let mut c = world.card.take().unwrap();
    link(&mut c, 2, Start);
    world.card = Some(c);
    let world = world.ends(vec![end(2, "plain", "todo")]);
    assert_eq!(world.code(&to("review")), "field_required");
}

// --- readiness ---

#[test]
fn claiming_a_card_that_is_not_ready_is_refused() {
    let mut c = card("plain", "todo");
    link(&mut c, 2, Start);
    link(&mut c, 3, Start);
    let world = World::new(c).ends(vec![end(2, "plain", "done"), end(3, "plain", "doing")]);
    match world.run(&to("doing")) {
        Err(e @ StatusError::NotReady { .. }) => {
            assert_eq!(e.code(), "not_ready");
            assert_eq!(e.status(), 422);
            let StatusError::NotReady { cards } = e else {
                unreachable!()
            };
            assert_eq!(
                cards,
                vec![LinkedCard {
                    card: 3,
                    state: "doing".into(),
                    kind: Some(Start)
                }]
            );
        }
        other => panic!("expected not_ready, got {other:?}"),
    }
}

#[test]
fn a_merged_start_dependency_counts_as_closed() {
    let mut c = card("plain", "todo");
    link(&mut c, 2, Start);
    let mut merged = end(2, "plain", "todo");
    merged.merged = true;
    World::new(c).ends(vec![merged]).run(&to("doing")).unwrap();
}

#[test]
fn finish_links_do_not_block_claiming() {
    let mut c = card("plain", "todo");
    link(&mut c, 2, Finish);
    World::new(c)
        .ends(vec![end(2, "plain", "todo")])
        .run(&to("doing"))
        .unwrap();
}

#[test]
fn force_skips_not_ready() {
    let mut c = card("plain", "todo");
    link(&mut c, 2, Start);
    let world = World::new(c).ends(vec![end(2, "plain", "todo")]).owner();
    assert_eq!(world.code(&to("doing")), "not_ready");
    let forced = StatusRequest {
        force: true,
        ..to("doing")
    };
    world.run(&forced).unwrap();
}

#[test]
fn a_missing_link_end_is_an_implementation_error() {
    let mut c = card("plain", "todo");
    link(&mut c, 2, Start);
    let world = World::new(c);
    assert!(matches!(world.run(&to("doing")), Err(StatusError::Bug(_))));
    assert_eq!(world.run(&to("doing")).unwrap_err().status(), 500);
}

// --- gates ---

fn gated() -> World {
    let mut c = claimed("plain", "review");
    link(&mut c, 2, Finish);
    link(&mut c, 3, Finish);
    World::new(c).ends(vec![end(2, "decide", "done"), end(3, "decide", "review")])
}

#[test]
fn an_open_gate_refuses_the_done_state() {
    match gated().run(&to("done")) {
        Err(StatusError::GateOpen { cards }) => {
            assert_eq!(
                cards,
                vec![LinkedCard {
                    card: 3,
                    state: "review".into(),
                    kind: Some(Finish)
                }]
            );
        }
        other => panic!("expected gate_open, got {other:?}"),
    }
    assert_eq!(gated().code(&to("done")), "gate_open");
}

#[test]
fn a_decision_gate_needs_a_valid_decision() {
    let mut c = claimed("plain", "review");
    link(&mut c, 2, Finish);
    let mut reopened = end(2, "decide", "done");
    reopened.valid_decision = Some(false);
    let world = World::new(c).ends(vec![reopened]);
    assert_eq!(world.code(&to("done")), "gate_open");
}

#[test]
fn force_alone_does_not_skip_the_gates() {
    let world = gated().owner();
    let forced = StatusRequest {
        force: true,
        ..to("done")
    };
    assert_eq!(world.code(&forced), "gate_open");
}

#[test]
fn ignore_gates_skips_them_and_records_the_skipped_cards() {
    let world = gated().owner();
    let request = StatusRequest {
        ignore_gates: true,
        ..to("done")
    };
    let d = world.run(&request).unwrap();
    let event = d.event.unwrap();
    assert!(event.ignore_gates);
    assert!(!event.force);
    assert_eq!(event.skipped_gates.len(), 1);
    assert_eq!(event.skipped_gates[0].card, 3);
}

#[test]
fn gates_do_not_apply_outside_the_done_state() {
    gated().run(&note_only(Some("almost"))).unwrap();
    gated().run(&to("doing")).unwrap();
}

// --- decision cards ---

#[test]
fn finishing_a_decision_card_needs_a_note() {
    let world = World::new(claimed("decide", "review"));
    assert_eq!(world.code(&to("done")), "decision_empty");
    let blank = StatusRequest {
        note: Some("  ".into()),
        ..to("done")
    };
    assert_eq!(world.code(&blank), "decision_empty");
}

#[test]
fn finishing_a_decision_card_records_its_note_as_one_decision() {
    let world = World::new(claimed("decide", "review"));
    let request = StatusRequest {
        note: Some("Use SQLite".into()),
        ..to("done")
    };
    let d = world.run(&request).unwrap();
    assert_eq!(
        d.effects,
        vec![Effect::RecordDecision {
            title: "Pick a store".into(),
            body: "Use SQLite".into()
        }]
    );
}

#[test]
fn a_finished_decision_note_is_locked_even_with_force() {
    let mut c = card("decide", "done");
    set(&mut c, "workflow", "note", json!("Use SQLite"));
    let world = World::new(c).owner();
    let request = StatusRequest {
        force: true,
        ignore_gates: true,
        ..note_only(Some("Use PostgreSQL"))
    };
    assert_eq!(world.code(&request), "decision_locked");
    let same = StatusRequest {
        force: true,
        ..to("done")
    };
    world.run(&same).unwrap();
}

#[test]
fn reopening_a_decision_card_reopens_its_decision() {
    let mut c = card("decide", "done");
    set(&mut c, "workflow", "note", json!("Use SQLite"));
    let world = World::new(c).owner();
    let request = StatusRequest {
        force: true,
        ..to("review")
    };
    let d = world.run(&request).unwrap();
    assert_eq!(d.effects, vec![Effect::ReopenDecisions]);
}

#[test]
fn the_gates_come_before_the_decision_content() {
    let mut c = claimed("decide", "review");
    link(&mut c, 2, Finish);
    let world = World::new(c).ends(vec![end(2, "plain", "todo")]);
    assert_eq!(world.code(&to("done")), "gate_open");
}

// --- leaving the done class next to archived cards ---

#[test]
fn leaving_done_with_a_link_to_an_archived_unfinished_card_is_refused() {
    let mut c = card("plain", "done");
    link(&mut c, 2, Start);
    let mut gone = end(2, "plain", "todo");
    gone.archived = true;
    let world = World::new(c).ends(vec![gone]).owner();
    let request = StatusRequest {
        force: true,
        ..to("review")
    };
    assert_eq!(world.code(&request), "card_archived");
}

#[test]
fn leaving_done_checks_finish_links_and_allows_closed_archived_targets() {
    let forced = StatusRequest {
        force: true,
        ..to("review")
    };
    let mut c = card("plain", "done");
    link(&mut c, 2, Finish);
    let mut gone = end(2, "plain", "todo");
    gone.archived = true;
    let world = World::new(c.clone()).ends(vec![gone.clone()]).owner();
    assert_eq!(world.code(&forced), "card_archived");
    let mut finished = end(2, "plain", "done");
    finished.archived = true;
    World::new(c)
        .ends(vec![finished])
        .owner()
        .run(&forced)
        .unwrap();
}

// --- inbox, versions and events ---

#[test]
fn todo_and_ask_become_inbox_items_in_order() {
    let world = World::new(claimed("plain", "doing"));
    let request = StatusRequest {
        todo: vec!["Check on a phone".into(), "Tag a release".into()],
        ask: vec!["Which region?".into()],
        ..to("review")
    };
    let d = world.run(&request).unwrap();
    assert_eq!(
        d.effects,
        vec![
            Effect::AddInbox {
                kind: InboxKind::Todo,
                text: "Check on a phone".into()
            },
            Effect::AddInbox {
                kind: InboxKind::Todo,
                text: "Tag a release".into()
            },
            Effect::AddInbox {
                kind: InboxKind::Ask,
                text: "Which region?".into()
            },
        ]
    );
}

#[test]
fn a_write_reports_the_versions_it_bumped_and_its_event() {
    let world = World::new(claimed("code", "doing"));
    let request = StatusRequest {
        pr: Some(Some(12)),
        note: Some("PR #12".into()),
        ..to("review")
    };
    let d = world.run(&request).unwrap();
    assert_eq!(d.versions, BTreeMap::from([("workflow".to_owned(), 2)]));
    assert_eq!(workflow(&d)["_v"], 2);
    let event = d.event.unwrap();
    assert_eq!(event.from_state, "doing");
    assert_eq!(event.to_state, "review");
    assert_eq!(event.note.as_deref(), Some("PR #12"));
    assert_eq!(event.pr, Some(12));
    assert!(!event.force);
    assert!(event.skipped_gates.is_empty());
}

#[test]
fn a_write_that_changes_nothing_has_no_event() {
    let mut c = claimed("plain", "doing");
    set(&mut c, "workflow", "note", json!("same"));
    let d = World::new(c).run(&note_only(Some("same"))).unwrap();
    assert!(d.event.is_none());
    assert!(d.versions.is_empty());
    assert!(d.effects.is_empty());
}

#[test]
fn an_inbox_item_alone_is_a_change() {
    let world = World::new(claimed("plain", "doing"));
    let request = StatusRequest {
        ask: vec!["Which region?".into()],
        ..note_only(None)
    };
    let d = world.run(&request).unwrap();
    assert!(d.event.is_some());
    assert!(d.versions.is_empty());
}

// --- plan_reads ---

#[test]
fn plan_reads_asks_for_the_link_ends_of_the_card() {
    let registry = Registry::new(vec![], &[]).unwrap();
    let mut c = card("plain", "todo");
    link(&mut c, 3, Start);
    link(&mut c, 2, Finish);
    link(&mut c, 3, Finish);
    let reads = plan_reads(&registry, Some(&c));
    assert_eq!(reads.cards, vec![2, 3]);
    assert!(reads.specs.contains(&ReadSpec::LinkTargets));
    assert!(reads.specs.contains(&ReadSpec::LinkSources));
}

#[test]
fn plan_reads_reads_nothing_for_a_missing_card() {
    let registry = Registry::new(vec![], &[]).unwrap();
    let reads = plan_reads(&registry, None);
    assert!(reads.cards.is_empty());
    assert!(reads.specs.is_empty());
}

#[test]
fn index_rows_cover_the_data_schemas_of_the_card() {
    let def = SchemaDef::parse(
        &json!({"properties": {"tags": {"type": "array", "items": {"type": "string"}, "x-indexed": true}}}),
        Layer::Project,
        &[],
    )
    .unwrap();
    let mut c = claimed("plain", "doing");
    c.fields
        .insert("extra".into(), json!({"_v": 1, "tags": ["db"]}));
    let mut world = World::new(c);
    world.data = vec![merge("extra", Some(&def), None).unwrap()];
    let d = world.run(&to("review")).unwrap();
    assert!(d.index_rows.contains(&IndexRow {
        path: "extra.tags".into(),
        value: json!("db"),
    }));
}

/// A plugin that reads `spec` on status writes.
struct PlanReader(ReadSpec);

impl CardModule for PlanReader {
    fn name(&self) -> &'static str {
        "reader"
    }
    fn reads(&self, op: Operation) -> Vec<ReadSpec> {
        if op == Operation::Status {
            vec![self.0]
        } else {
            vec![]
        }
    }
}

#[test]
fn plan_settings_a_module_asks_for_must_be_in_the_snapshot() {
    let registry = Registry::new(vec![Box::new(PlanReader(ReadSpec::PlanSettings))], &[]).unwrap();
    let world = World::new(claimed("plain", "doing"));
    let reads = plan_reads(&registry, world.card.as_ref());
    assert!(reads.specs.contains(&ReadSpec::PlanSettings));
    assert!(matches!(
        world.run_in(&registry, None, &to("review")),
        Err(StatusError::Bug(_))
    ));
    let settings = PlanSettings::default();
    world
        .run_in(&registry, Some(&settings), &to("review"))
        .unwrap();
}

#[test]
fn a_read_the_snapshot_cannot_hold_is_an_implementation_error() {
    let registry = Registry::new(vec![Box::new(PlanReader(ReadSpec::PlanDecisions))], &[]).unwrap();
    let world = World::new(claimed("plain", "doing"));
    let settings = PlanSettings::default();
    assert!(matches!(
        world.run_in(&registry, Some(&settings), &to("review")),
        Err(StatusError::Bug(_))
    ));
}

#[test]
fn a_stored_state_outside_the_workflow_is_an_implementation_error() {
    for world in [
        World::new(card("plain", "qa")),
        World::new(card("plain", "qa")).owner(),
    ] {
        assert!(matches!(world.run(&to("todo")), Err(StatusError::Bug(_))));
    }
}
