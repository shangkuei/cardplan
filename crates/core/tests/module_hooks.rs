use std::sync::{Arc, Mutex};

use cardplan_core::card::Card;
use cardplan_core::error::Error;
use cardplan_core::module::{
    CardChange, CardHead, CardModule, Decided, Effect, HookError, IndexRow, LinkGraph, ModuleField,
    ModuleSchema, ModuleType, Operation, PlanSettings, ReadSpec, Registry, Reject, Snapshot,
    Source, TypeConfig,
};
use cardplan_core::schema::{FieldType, Layer, ScalarType, SchemaDef, merge};
use cardplan_core::workflow::Workflow;
use serde_json::{Value, json};

fn types() -> TypeConfig {
    TypeConfig::parse(
        &json!({"types": {
            "code": {"preamble": "preamble", "behaviours": ["pr_on_review"]},
            "decide": {"preamble": "op_preamble", "behaviours": ["decision_on_done"]},
            "plain": {}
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
    op: Operation,
    source: Source,
    force: bool,
    pr_in_request: bool,
    links: LinkGraph,
}

impl Case {
    fn status() -> Case {
        Case {
            workflow: Workflow::deferrable(),
            types: types(),
            plan: None,
            op: Operation::Status,
            source: Source::Normal,
            force: false,
            pr_in_request: false,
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
        let snap = Snapshot {
            card: old,
            workflow: &self.workflow,
            types: &self.types,
            plan: self.plan.as_ref(),
            links: Some(&self.links),
        };
        let change = CardChange {
            op: self.op,
            source: self.source,
            force: self.force,
            pr_in_request: self.pr_in_request,
            old: CardHead::of(old),
            new: CardHead::of(&new),
        };
        registry.run(&snap, &change, new, data, gates)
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
        pr_in_request: true,
        ..Case::status()
    };
    case.run(&old, new).unwrap();
}

#[test]
fn clearing_the_pr_while_in_review_is_refused() {
    let old = card("code", "review", None, Some(12));
    let new = card("code", "review", None, None);
    let case = Case {
        pr_in_request: true,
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
    let head = CardHead::of(&card("decide", "review", None, None));
    assert_eq!(
        registry.reads(Operation::Status, &head),
        [ReadSpec::LinkTargets, ReadSpec::LinkSources]
    );
    assert_eq!(
        registry.reads(Operation::Content, &head),
        [
            ReadSpec::PlanSettings,
            ReadSpec::LinkTargets,
            ReadSpec::LinkReachable,
            ReadSpec::LinkSources
        ]
    );
    assert_eq!(
        registry.reads(Operation::Create, &head),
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
    fn check(&self, _: &Snapshot<'_>, _: &CardChange, _: &[&str]) -> Result<(), Reject> {
        self.note("check");
        if self.reject_check {
            Err(Reject::new(self.name, "probe"))
        } else {
            Ok(())
        }
    }
    fn on_change(
        &self,
        _: &Snapshot<'_>,
        _: &CardChange,
        _: &[&str],
    ) -> Result<Vec<Effect>, Reject> {
        self.note("on_change");
        Ok(self.effects.clone())
    }
    fn validate(&self, _: &Snapshot<'_>, card: &Card) -> Result<(), Reject> {
        self.note("validate");
        let seen = card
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
