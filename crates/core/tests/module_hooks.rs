use std::sync::{Arc, Mutex};

use cardplan_core::card::Card;
use cardplan_core::error::Error;
use cardplan_core::module::{
    Caller, CardModule, Decided, Effect, Group, HookError, IndexRow, LinkGraph, ModuleField,
    ModuleSchema, ModuleType, Operation, PlanDecision, PlanSettings, ReadSpec, RefReads, Registry,
    Reject, Source, TypeConfig, Write, WriteContext, Writer,
};
use cardplan_core::schema::{FieldType, Layer, ScalarType, SchemaDef, merge};
use cardplan_core::workflow::Workflow;
use serde_json::{Value, json};

const NOW: &str = "2026-12-22T08:00:00.000Z";

fn types() -> TypeConfig {
    TypeConfig::parse(
        &json!({"types": {
            "code": {"preamble": "preamble", "behaviours": ["pr_on_review"]},
            "decide": {"preamble": "op_preamble", "behaviours": ["decision_on_done"]},
            "plain": {"modules": ["alpha", "beta", "extra", "noschema"]},
            "bare": {}
        }}),
        &[],
    )
    .unwrap()
}

fn card(type_name: &str, state: &str, note: Option<&str>, pr: Option<u64>) -> Card {
    let mut card = Card::new(7, "C7", "Pick a store");
    let mut workflow = json!({"_v": 1, "state": state});
    if let Some(note) = note {
        workflow["note"] = json!(note);
    }
    if let Some(pr) = pr {
        workflow["pr"] = json!(pr);
    }
    card.fields.insert(
        "plan".into(),
        json!({"_v": 1, "project_id": 1, "plan_id": 1}),
    );
    card.fields
        .insert("type".into(), json!({"_v": 1, "name": type_name}));
    card.fields.insert("workflow".into(), workflow);
    card.fields.insert("lifecycle".into(), json!({"_v": 1}));
    card
}

struct Case {
    workflow: Workflow,
    types: TypeConfig,
    plan: Option<PlanSettings>,
    decisions: Option<Vec<PlanDecision>>,
    groups: Option<Vec<Group>>,
    op: Operation,
    source: Source,
    force: bool,
    sent: &'static [&'static str],
    links: LinkGraph,
}

impl Case {
    fn status() -> Case {
        Case {
            workflow: Workflow::deferrable(),
            types: types(),
            plan: None,
            decisions: None,
            groups: None,
            op: Operation::Status,
            source: Source::Normal,
            force: false,
            sent: &[],
            links: LinkGraph::default(),
        }
    }

    fn run_with(
        &self,
        registry: &Registry,
        old: &Card,
        new: Card,
        data: &[&cardplan_core::schema::DataSchema],
        gates: impl FnOnce() -> Result<(), Reject>,
    ) -> Result<Decided, HookError> {
        let write = Write {
            op: self.op,
            source: self.source,
            force: self.force,
            sent: self.sent,
            stored: old,
            writer: Writer {
                caller: Caller::Session,
                actor: "agent",
                now: NOW,
                write_id: "w1",
            },
            workflow: &self.workflow,
            stored_workflow: &self.workflow,
            types: &self.types,
            data,
            plan: self.plan.as_ref(),
            decisions: self.decisions.as_deref(),
            groups: self.groups.as_deref(),
            links: Some(&self.links),
            refs: &RefReads::default(),
        };
        registry.run(&write, new, gates)
    }

    fn run(&self, old: &Card, new: Card) -> Result<Decided, HookError> {
        let registry = Registry::new(vec![], &[]).unwrap();
        self.run_with(&registry, old, new, &[], || Ok(()))
    }
}

fn rejected(result: Result<Decided, HookError>) -> &'static str {
    match result {
        Err(HookError::Reject(r)) => r.code,
        other => panic!("expected a rejection, got {other:?}"),
    }
}

fn effects(result: Result<Decided, HookError>) -> Vec<Effect> {
    result.unwrap().effects
}

// --- pr_required ---

#[test]
fn entering_review_without_a_pr_is_refused() {
    let old = card("code", "doing", None, None);
    let new = card("code", "review", None, None);
    assert_eq!(rejected(Case::status().run(&old, new)), "pr_required");
}

#[test]
fn entering_review_with_a_pr_is_accepted() {
    let old = card("code", "doing", None, None);
    let new = card("code", "review", None, Some(12));
    let case = Case {
        sent: &["workflow.pr"],
        ..Case::status()
    };
    case.run(&old, new).unwrap();
}

#[test]
fn clearing_the_pr_while_in_review_is_refused() {
    let old = card("code", "review", None, Some(12));
    let new = card("code", "review", None, None);
    let case = Case {
        sent: &["workflow.pr"],
        ..Case::status()
    };
    assert_eq!(rejected(case.run(&old, new)), "pr_required");
}

#[test]
fn a_note_in_review_without_a_pr_is_not_checked() {
    let old = card("code", "review", None, None);
    let new = card("code", "review", Some("waiting"), None);
    Case::status().run(&old, new).unwrap();
}

#[test]
fn pr_required_applies_only_to_types_with_the_behaviour() {
    let old = card("plain", "doing", None, None);
    let new = card("plain", "review", None, None);
    Case::status().run(&old, new).unwrap();
}

#[test]
fn a_pr_is_required_from_the_stage_on_in_every_workflow() {
    let run = |workflow: &Workflow, on: Value, from: &str, to: &str| {
        let types = json!({"types": {"code": {"behaviours": [on]}}});
        let case = Case {
            workflow: workflow.clone(),
            types: TypeConfig::parse(&types, &[]).unwrap(),
            ..Case::status()
        };
        case.run(
            &card("code", from, None, None),
            card("code", to, None, None),
        )
    };
    let at = |stage: &str| json!({"name": "pr_on_review", "settings": {"stage": stage}});
    for workflow in [Workflow::merge(), Workflow::deferrable()] {
        let done = workflow.done_state();
        for on in [json!("pr_on_review"), at("review")] {
            run(&workflow, on.clone(), "todo", "doing").unwrap();
            let entering = run(&workflow, on.clone(), "doing", "review");
            assert_eq!(rejected(entering), "pr_required");
            // A card already in review without a PR, by force or a changed type.
            let finishing = run(&workflow, on, "review", done);
            assert_eq!(rejected(finishing), "pr_required");
        }
        run(&workflow, at("done"), "doing", "review").unwrap();
        let finishing = run(&workflow, at("done"), "review", done);
        assert_eq!(rejected(finishing), "pr_required");
    }

    // The mark decides, not the name `review`.
    let marking = |marked: &str| {
        let mut def = Workflow::merge().to_def();
        for s in &mut def.states {
            s.review = s.key == marked;
        }
        Workflow::new(def).unwrap()
    };
    let other = marking("doing");
    let entering = run(&other, json!("pr_on_review"), "todo", "doing");
    assert_eq!(rejected(entering), "pr_required");
    for workflow in [other, marking("none")] {
        run(&workflow, json!("pr_on_review"), "doing", "review").unwrap();
        let finishing = run(&workflow, json!("pr_on_review"), "review", "merged");
        assert_eq!(rejected(finishing), "pr_required");
    }
}

#[test]
fn pr_required_is_skipped_by_force_import_and_other_operations() {
    let old = card("code", "doing", None, None);
    for case in [
        Case {
            force: true,
            ..Case::status()
        },
        Case {
            source: Source::Import,
            ..Case::status()
        },
        Case {
            op: Operation::Content,
            plan: Some(PlanSettings::default()),
            ..Case::status()
        },
        Case {
            op: Operation::Archive,
            ..Case::status()
        },
    ] {
        case.run(&old, card("code", "review", None, None)).unwrap();
    }
}

// --- decision_on_done ---

#[test]
fn finishing_a_decision_card_records_its_note() {
    let old = card("decide", "review", Some("SQLite"), None);
    let new = card("decide", "done", Some("SQLite"), None);
    assert_eq!(
        effects(Case::status().run(&old, new)),
        [Effect::RecordDecision {
            title: "Pick a store".into(),
            body: "SQLite".into()
        }]
    );
}

#[test]
fn finishing_with_a_blank_note_is_refused_even_with_force() {
    let old = card("decide", "review", None, None);
    for note in [None, Some("  \n")] {
        let new = card("decide", "done", note, None);
        let case = Case {
            force: true,
            ..Case::status()
        };
        assert_eq!(rejected(case.run(&old, new)), "decision_empty");
    }
}

#[test]
fn reopening_a_decision_card_reopens_its_decisions() {
    let old = card("decide", "done", Some("SQLite"), None);
    let new = card("decide", "review", Some("SQLite"), None);
    let case = Case {
        force: true,
        ..Case::status()
    };
    assert_eq!(effects(case.run(&old, new)), [Effect::ReopenDecisions]);
}

#[test]
fn a_finished_decision_note_is_locked() {
    let old = card("decide", "done", Some("SQLite"), None);
    let new = card("decide", "done", Some("Postgres"), None);
    let case = Case {
        force: true,
        ..Case::status()
    };
    assert_eq!(rejected(case.run(&old, new)), "decision_locked");
    let same = card("decide", "done", Some("SQLite"), None);
    assert!(effects(Case::status().run(&old, same)).is_empty());
}

#[test]
fn importing_a_finished_decision_records_it() {
    let old = card("decide", "todo", None, None);
    let new = card("decide", "done", Some("SQLite"), None);
    let case = Case {
        source: Source::Import,
        ..Case::status()
    };
    assert_eq!(effects(case.run(&old, new)).len(), 1);
}

#[test]
fn cards_without_the_behaviour_record_nothing() {
    let old = card("plain", "review", None, None);
    let new = card("plain", "done", None, None);
    assert!(effects(Case::status().run(&old, new)).is_empty());
}

// --- built-in validation ---

#[test]
fn unknown_type_and_lane_are_refused() {
    let old = card("code", "todo", None, None);
    let case = Case {
        op: Operation::Content,
        plan: Some(PlanSettings {
            lanes: vec!["core".into()],
            phases: vec![],
        }),
        ..Case::status()
    };
    assert_eq!(
        rejected(case.run(&old, card("nope", "todo", None, None))),
        "field_invalid"
    );
    let mut new = card("code", "todo", None, None);
    new.fields["plan"]["lane"] = json!("web");
    assert_eq!(rejected(case.run(&old, new)), "field_invalid");
    let mut new = card("code", "todo", None, None);
    new.fields["plan"]["lane"] = json!("core");
    let decided = case.run(&old, new).unwrap();
    assert_eq!(
        decided.index_rows,
        [IndexRow {
            path: "plan.lane".into(),
            value: json!("core")
        }]
    );
}

#[test]
fn creating_checks_every_value_and_records_a_finished_decision() {
    // On create the stored card has no fields.
    let old = Card::new(7, "C7", "");
    let case = Case {
        op: Operation::Create,
        plan: Some(PlanSettings {
            lanes: vec!["core".into()],
            phases: vec!["m0".into()],
        }),
        ..Case::status()
    };
    let mut new = card("decide", "done", Some("SQLite"), None);
    new.fields["plan"]["phase"] = json!("m1");
    assert_eq!(rejected(case.run(&old, new)), "field_invalid");
    let mut new = card("decide", "done", Some("SQLite"), None);
    new.fields["plan"]["phase"] = json!("m0");
    assert_eq!(
        effects(case.run(&old, new)),
        [Effect::RecordDecision {
            title: "Pick a store".into(),
            body: "SQLite".into()
        }]
    );
}

#[test]
fn values_the_write_leaves_alone_are_not_rechecked() {
    // The plan dropped the lane and the settings dropped the type since.
    let mut old = card("gone", "todo", None, None);
    old.fields["plan"]["lane"] = json!("web");
    let mut new = old.clone();
    new.title = "Renamed".into();
    let case = Case {
        op: Operation::Content,
        plan: Some(PlanSettings {
            lanes: vec!["core".into()],
            phases: vec![],
        }),
        ..Case::status()
    };
    case.run(&old, new).unwrap();
}

#[test]
fn data_schemas_validate_the_final_draft() {
    let def = SchemaDef::parse(
        &json!({"properties": {"model": {"type": "string"}}, "required": ["model"]}),
        Layer::Project,
        &[],
    )
    .unwrap();
    let extra = merge("extra", Some(&def), None).unwrap();
    let old = card("plain", "todo", None, None);
    let registry = Registry::new(vec![], &[]).unwrap();
    let result = Case::status().run_with(
        &registry,
        &old,
        card("plain", "todo", None, None),
        &[&extra],
        || Ok(()),
    );
    assert!(matches!(
        result,
        Err(HookError::Invalid(Error::FieldInvalid(_)))
    ));
}

#[test]
fn indexed_data_fields_get_one_row_per_value() {
    let def = SchemaDef::parse(
        &json!({"properties": {
            "model": {"type": "string", "x-indexed": true},
            "tags": {"type": "array", "items": {"type": "string"}, "x-indexed": true},
            "plain": {"type": "string"}
        }}),
        Layer::Project,
        &[],
    )
    .unwrap();
    let extra = merge("extra", Some(&def), None).unwrap();
    let old = card("plain", "todo", None, None);
    let mut new = card("plain", "todo", None, None);
    new.write_data_schema(
        "extra",
        &json!({"model": "m", "tags": ["a", "b", "a"], "plain": "p"}),
    )
    .unwrap();
    let registry = Registry::new(vec![], &[]).unwrap();
    let decided = Case::status()
        .run_with(&registry, &old, new, &[&extra], || Ok(()))
        .unwrap();
    let rows: Vec<(String, Value)> = decided
        .index_rows
        .into_iter()
        .map(|r| (r.path, r.value))
        .collect();
    assert_eq!(
        rows,
        [
            ("extra.model".to_owned(), json!("m")),
            ("extra.tags".to_owned(), json!("a")),
            ("extra.tags".to_owned(), json!("b")),
        ],
        "repeated values give one row"
    );
}

#[test]
fn modules_ask_for_bounded_reads() {
    let registry = Registry::new(vec![], &[]).unwrap();
    assert_eq!(
        registry.reads(Operation::Status),
        [ReadSpec::LinkTargets, ReadSpec::LinkSources]
    );
    assert_eq!(
        registry.reads(Operation::Content),
        [
            ReadSpec::PlanSettings,
            ReadSpec::LinkTargets,
            ReadSpec::LinkReachable,
            ReadSpec::LinkSources
        ]
    );
    assert_eq!(
        registry.reads(Operation::Create),
        [
            ReadSpec::PlanSettings,
            ReadSpec::LinkTargets,
            ReadSpec::LinkReachable
        ]
    );
}

// --- hook order and module rules ---

static EXTRA: ModuleSchema = ModuleSchema {
    name: "extra",
    versioned: true,
    fields: &[ModuleField {
        name: "count",
        ty: ModuleType::Plain(FieldType::Scalar(ScalarType::Integer)),
        nullable: true,
        server_managed: false,
        max_length: None,
    }],
};

type Log = Arc<Mutex<Vec<String>>>;

#[derive(Default)]
struct Probe {
    name: &'static str,
    log: Log,
    reject_check: bool,
    effects: Vec<Effect>,
    index: Vec<IndexRow>,
    every_type: bool,
}

impl Probe {
    fn note(&self, hook: &str) {
        self.log
            .lock()
            .unwrap()
            .push(format!("{hook}:{}", self.name));
    }
}

impl CardModule for Probe {
    fn name(&self) -> &'static str {
        self.name
    }
    fn schema(&self) -> Option<&ModuleSchema> {
        (self.name == "extra").then_some(&EXTRA)
    }
    fn index_paths(&self) -> &'static [&'static str] {
        if self.name == "extra" {
            &["extra.count"]
        } else {
            &[]
        }
    }
    fn every_type(&self) -> bool {
        self.every_type
    }
    fn check(&self, _: &WriteContext<'_>) -> Result<(), Reject> {
        self.note("check");
        if self.reject_check {
            Err(Reject::new(self.name, "probe"))
        } else {
            Ok(())
        }
    }
    fn on_change(&self, _: &WriteContext<'_>) -> Result<Vec<Effect>, Reject> {
        self.note("on_change");
        Ok(self.effects.clone())
    }
    fn validate(&self, ctx: &WriteContext<'_>) -> Result<(), Reject> {
        self.note("validate");
        let seen = ctx
            .card
            .fields
            .get("extra")
            .and_then(|v| v.get("count"))
            .cloned();
        self.log
            .lock()
            .unwrap()
            .push(format!("saw:{}", seen.unwrap_or(Value::Null)));
        Ok(())
    }
    fn index_rows(&self, _: &Value) -> Vec<IndexRow> {
        self.note("index_rows");
        self.index.clone()
    }
}

#[test]
fn hooks_run_in_the_fixed_order_on_the_final_draft() {
    let log: Log = Arc::default();
    let registry = Registry::new(
        vec![Box::new(Probe {
            name: "extra",
            log: log.clone(),
            effects: vec![Effect::SetOwnFields(json!({"count": 2}))],
            index: vec![IndexRow {
                path: "extra.count".into(),
                value: json!(2),
            }],
            ..Probe::default()
        })],
        &[],
    )
    .unwrap();
    let old = card("plain", "todo", None, None);
    let gate_log = log.clone();
    let decided = Case::status()
        .run_with(
            &registry,
            &old,
            card("plain", "todo", None, None),
            &[],
            move || {
                gate_log.lock().unwrap().push("gates".into());
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(
        *log.lock().unwrap(),
        [
            "check:extra",
            "gates",
            "on_change:extra",
            "validate:extra",
            "saw:2",
            "index_rows:extra"
        ]
    );
    assert_eq!(decided.card.fields["extra"], json!({"_v": 1, "count": 2}));
    assert!(
        decided.effects.is_empty(),
        "own fields are applied, not returned"
    );
    assert_eq!(
        decided.index_rows,
        [IndexRow {
            path: "extra.count".into(),
            value: json!(2)
        }]
    );
}

#[test]
fn checks_reject_before_gates_and_gates_before_on_change() {
    let old = card("code", "doing", None, None);
    let registry = Registry::new(vec![], &[]).unwrap();
    let gate = || Err(Reject::new("core", "gate_open"));
    // pr_required (a module check) comes before the gates.
    let result = Case::status().run_with(
        &registry,
        &old,
        card("code", "review", None, None),
        &[],
        gate,
    );
    assert_eq!(rejected(result), "pr_required");
    // The gates come before decision_empty (an on_change rejection).
    let old = card("decide", "review", None, None);
    let result = Case::status().run_with(
        &registry,
        &old,
        card("decide", "done", None, None),
        &[],
        gate,
    );
    assert_eq!(rejected(result), "gate_open");
}

#[test]
fn the_first_module_in_order_that_rejects_wins() {
    let log: Log = Arc::default();
    let probe = |name| -> Box<dyn CardModule> {
        Box::new(Probe {
            name,
            log: log.clone(),
            reject_check: true,
            ..Probe::default()
        })
    };
    let registry = Registry::new(vec![probe("beta"), probe("alpha")], &[]).unwrap();
    let old = card("plain", "todo", None, None);
    let result = Case::status().run_with(
        &registry,
        &old,
        card("plain", "todo", None, None),
        &[],
        || Ok(()),
    );
    match result {
        Err(HookError::Reject(r)) => assert_eq!(r.module, "alpha"),
        other => panic!("{other:?}"),
    }
}

fn bug(effects: Vec<Effect>, name: &'static str, op: Operation) -> HookError {
    let registry = Registry::new(
        vec![Box::new(Probe {
            name,
            effects,
            ..Probe::default()
        })],
        &[],
    )
    .unwrap();
    let old = card("plain", "todo", None, None);
    let case = Case {
        op,
        ..Case::status()
    };
    let result = case.run_with(
        &registry,
        &old,
        card("plain", "todo", None, None),
        &[],
        || Ok(()),
    );
    match result {
        Err(e @ HookError::Bug(_)) => e,
        other => panic!("expected an implementation error, got {other:?}"),
    }
}

#[test]
fn modules_cannot_step_outside_their_rights() {
    // A module without a schema has no fields to set.
    bug(
        vec![Effect::SetOwnFields(json!({"count": 1}))],
        "noschema",
        Operation::Status,
    );
    // Its own fields must match its schema.
    bug(
        vec![Effect::SetOwnFields(json!({"other": 1}))],
        "extra",
        Operation::Status,
    );
    // Decisions belong to the module providing decision_on_done.
    bug(
        vec![Effect::RecordDecision {
            title: "t".into(),
            body: "b".into(),
        }],
        "extra",
        Operation::Status,
    );
    bug(vec![Effect::ReopenDecisions], "extra", Operation::Status);
    // Inbox items only go with status writes.
    bug(
        vec![Effect::AddInbox {
            kind: cardplan_core::module::InboxKind::Ask,
            text: "?".into(),
        }],
        "extra",
        Operation::Content,
    );
}

#[test]
fn index_rows_must_use_declared_paths() {
    let registry = Registry::new(
        vec![Box::new(Probe {
            name: "extra",
            effects: vec![Effect::SetOwnFields(json!({"count": 1}))],
            index: vec![IndexRow {
                path: "plan.lane".into(),
                value: json!("x"),
            }],
            ..Probe::default()
        })],
        &[],
    )
    .unwrap();
    let old = card("plain", "todo", None, None);
    let result = Case::status().run_with(
        &registry,
        &old,
        card("plain", "todo", None, None),
        &[],
        || Ok(()),
    );
    assert!(matches!(result, Err(HookError::Bug(_))));
}

#[test]
fn inbox_items_pass_through_on_status_writes() {
    let effect = Effect::AddInbox {
        kind: cardplan_core::module::InboxKind::Todo,
        text: "deploy".into(),
    };
    let registry = Registry::new(
        vec![Box::new(Probe {
            name: "extra",
            effects: vec![effect.clone()],
            ..Probe::default()
        })],
        &[],
    )
    .unwrap();
    let old = card("plain", "todo", None, None);
    let decided = Case::status()
        .run_with(
            &registry,
            &old,
            card("plain", "todo", None, None),
            &[],
            || Ok(()),
        )
        .unwrap();
    assert_eq!(decided.effects, [effect]);
}

/// Keeps what `hook` saw of each hook's context.
struct Watcher(Log);

impl CardModule for Watcher {
    fn name(&self) -> &'static str {
        "watcher"
    }
    fn behaviours(&self) -> &'static [&'static str] {
        &["watch"]
    }
    fn reads(&self, _: Operation) -> Vec<ReadSpec> {
        vec![
            ReadSpec::PlanDecisions,
            ReadSpec::Groups { dimension: "cycle" },
        ]
    }
    fn check(&self, ctx: &WriteContext<'_>) -> Result<(), Reject> {
        self.see("check", ctx);
        Ok(())
    }
    fn on_change(&self, ctx: &WriteContext<'_>) -> Result<Vec<Effect>, Reject> {
        self.see("on_change", ctx);
        Ok(vec![])
    }
    fn validate(&self, ctx: &WriteContext<'_>) -> Result<(), Reject> {
        self.see("validate", ctx);
        Ok(())
    }
}

impl Watcher {
    fn see(&self, hook: &str, ctx: &WriteContext<'_>) {
        let count = |c: &Card| c.live("extra").map(|v| v["count"].clone());
        let seen = json!({
            "hook": hook,
            "writer": [ctx.writer.actor, ctx.writer.now, ctx.writer.write_id],
            "session": ctx.writer.caller == Caller::Session,
            "count": [count(ctx.stored), count(ctx.card)],
            "states": [ctx.old.state, ctx.new.state],
            "data": ctx.data.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            "behaviours": ctx.behaviours.iter().map(|b| b.to_json()).collect::<Vec<_>>(),
            "loud": ctx.behaviour("watch").map(|b| b.settings["loud"].clone()),
            "decisions": ctx.decisions.unwrap().iter().map(|d| d.ord).collect::<Vec<_>>(),
            "groups": ctx.groups.unwrap().iter().map(|g| g.key.as_str()).collect::<Vec<_>>(),
        });
        self.0.lock().unwrap().push(seen.to_string());
    }
}

#[test]
fn every_write_hook_sees_the_same_context() {
    let log: Log = Arc::default();
    let setter = Probe {
        name: "extra",
        effects: vec![Effect::SetOwnFields(json!({"count": 3}))],
        ..Probe::default()
    };
    let registry =
        Registry::new(vec![Box::new(setter), Box::new(Watcher(log.clone()))], &[]).unwrap();
    let def = SchemaDef::parse(
        &json!({"properties": {"brief": {"type": "string"}}}),
        Layer::Project,
        &[],
    )
    .unwrap();
    let info = merge("info", Some(&def), None).unwrap();
    let mut old = card("code", "todo", None, None);
    old.fields
        .insert("extra".into(), json!({"_v": 1, "count": 1}));
    let mut new = card("code", "doing", None, None);
    new.fields
        .insert("extra".into(), json!({"_v": 2, "count": 2}));
    let case = Case {
        types: TypeConfig::parse(
            &json!({"types": {"code": {"modules": ["extra", "watcher"], "behaviours": [
                "pr_on_review", {"name": "watch", "settings": {"loud": true}}]}}}),
            &[],
        )
        .unwrap(),
        groups: Some(vec![Group {
            dimension: "cycle".into(),
            key: "w52".into(),
            closed: false,
        }]),
        decisions: Some(vec![PlanDecision {
            id: 9,
            ord: 4,
            title: "t".into(),
            body: "b".into(),
            card: None,
        }]),
        ..Case::status()
    };
    case.run_with(&registry, &old, new, &[&info], || Ok(()))
        .unwrap();
    let seen: Vec<Value> = log
        .lock()
        .unwrap()
        .iter()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    let expect = |hook: &str, count: i64| {
        json!({
            "hook": hook,
            "writer": ["agent", NOW, "w1"],
            "session": true,
            "count": [1, count],
            "states": ["todo", "doing"],
            "data": ["info"],
            "behaviours": [{"name": "watch", "settings": {"loud": true}}],
            "loud": true,
            "decisions": [4],
            "groups": ["w52"],
        })
    };
    // Only `validate` sees the fields `on_change` set.
    assert_eq!(
        seen,
        [
            expect("check", 2),
            expect("on_change", 2),
            expect("validate", 3)
        ]
    );
}

#[test]
fn a_read_the_write_lacks_is_an_implementation_error() {
    let registry = Registry::new(vec![Box::new(Watcher(Arc::default()))], &[]).unwrap();
    let old = card("plain", "todo", None, None);
    let result = Case::status().run_with(&registry, &old, old.clone(), &[], || Ok(()));
    assert!(matches!(result, Err(HookError::Bug(m)) if m.contains("PlanDecisions")));
    let case = Case {
        decisions: Some(vec![]),
        ..Case::status()
    };
    let result = case.run_with(&registry, &old, old.clone(), &[], || Ok(()));
    assert!(matches!(result, Err(HookError::Bug(m)) if m.contains("Groups")));
}

#[test]
fn archiving_shows_the_data_schemas_without_checking_the_data() {
    let def = SchemaDef::parse(
        &json!({"properties": {"level": {"type": "string", "enum": ["low"], "x-indexed": true}}}),
        Layer::Project,
        &[],
    )
    .unwrap();
    let info = merge("info", Some(&def), None).unwrap();
    let mut old = card("plain", "todo", None, None);
    old.fields
        .insert("info".into(), json!({"_v": 1, "level": "gone"}));
    let registry = Registry::new(vec![], &[]).unwrap();
    let run = |op| {
        let case = Case {
            op,
            plan: Some(PlanSettings::default()),
            ..Case::status()
        };
        case.run_with(&registry, &old, old.clone(), &[&info], || Ok(()))
    };
    for op in [Operation::Archive, Operation::Unarchive] {
        assert!(!run(op).unwrap().index_rows.is_empty());
    }
    assert!(matches!(
        run(Operation::Content),
        Err(HookError::Invalid(_))
    ));
}

#[test]
fn a_plugin_runs_only_on_cards_whose_type_lists_it() {
    let run = |ty: &str, every_type: bool, stored: Option<Value>| {
        let log: Log = Arc::default();
        let probe = Probe {
            name: "extra",
            log: log.clone(),
            effects: vec![Effect::SetOwnFields(json!({"count": 2}))],
            index: vec![IndexRow {
                path: "extra.count".into(),
                value: json!(2),
            }],
            every_type,
            ..Probe::default()
        };
        let registry = Registry::new(vec![Box::new(probe)], &[]).unwrap();
        let mut old = card(ty, "todo", None, None);
        if let Some(value) = stored {
            old.fields.insert("extra".into(), value);
        }
        let decided = Case::status()
            .run_with(&registry, &old, old.clone(), &[], || Ok(()))
            .unwrap();
        let hooks: Vec<String> = log.lock().unwrap().clone();
        let count = decided.card.live("extra").map(|v| v["count"].clone());
        (hooks, count, decided.index_rows.len())
    };
    let (hooks, count, rows) = run("plain", false, None);
    assert_eq!(hooks.len(), 5, "{hooks:?}");
    assert_eq!((count, rows), (Some(json!(2)), 1));
    // The type does not list it; a card without a known type lists nothing.
    for ty in ["bare", "gone"] {
        assert_eq!(run(ty, false, None), (vec![], None, 0));
    }
    // One that guards every type checks the card and changes nothing on it.
    let guard = |seen: &str| {
        vec![
            "check:extra".into(),
            "validate:extra".into(),
            seen.to_owned(),
        ]
    };
    assert_eq!(run("bare", true, None), (guard("saw:null"), None, 0));
    let held = Some(json!({"_v": 1, "count": 1}));
    assert_eq!(run("bare", true, held), (guard("saw:1"), Some(json!(1)), 0));
}

#[test]
fn a_guard_sees_no_behaviours_on_a_type_that_does_not_list_it() {
    struct Guard(Log);
    impl CardModule for Guard {
        fn name(&self) -> &'static str {
            "guard"
        }
        fn behaviours(&self) -> &'static [&'static str] {
            &["watch"]
        }
        fn every_type(&self) -> bool {
            true
        }
        fn check(&self, ctx: &WriteContext<'_>) -> Result<(), Reject> {
            let on = ctx.behaviours.len();
            self.0.lock().unwrap().push(format!("{on}"));
            Ok(())
        }
    }
    let log: Log = Arc::default();
    let registry = Registry::new(vec![Box::new(Guard(log.clone()))], &[]).unwrap();
    // Settings stored before the plugin came may turn its behaviour on without listing it.
    let case = Case {
        types: TypeConfig::parse(
            &json!({"types": {
                "stale": {"behaviours": ["watch"]},
                "listed": {"modules": ["guard"], "behaviours": ["watch"]}
            }}),
            &[],
        )
        .unwrap(),
        ..Case::status()
    };
    for ty in ["stale", "listed"] {
        let old = card(ty, "todo", None, None);
        case.run_with(&registry, &old, old.clone(), &[], || Ok(()))
            .unwrap();
    }
    assert_eq!(*log.lock().unwrap(), ["0", "1"]);
}
