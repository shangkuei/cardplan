//! Card references of plugins: the field type and the reads that follow it.

use cardplan_core::card::Card;
use cardplan_core::content::{ContentDecision, ContentError, CreateInput, CreateRequest, create};
use cardplan_core::error::{Error, FieldReason};
use cardplan_core::module::{
    Ancestors, Caller, CardModule, HookError, LinkGraph, ModuleField, ModuleSchema, ModuleType,
    Operation, PlanSettings, ReadSpec, RefCard, RefReads, Referrers, Registry, RegistryError,
    Reject, Source, TypeConfig, Write, WriteContext, Writer,
};
use cardplan_core::schema::{FieldType, ScalarType};
use cardplan_core::workflow::{StateClass, Workflow};
use serde_json::{Value, json};

const UP: ReadSpec = ReadSpec::AncestorsByPath { path: "tree.up" };
const DOWN: ReadSpec = ReadSpec::ReferrersByPath { path: "tree.up" };

const fn field(name: &'static str, ty: ModuleType) -> ModuleField {
    ModuleField {
        name,
        ty,
        nullable: true,
        server_managed: false,
        max_length: None,
    }
}

static TREE: ModuleSchema = ModuleSchema {
    name: "tree",
    versioned: true,
    fields: &[
        field("up", ModuleType::CardRef),
        field("side", ModuleType::CardRef),
        field(
            "note",
            ModuleType::Plain(FieldType::Scalar(ScalarType::String)),
        ),
    ],
};

/// A plugin with a card reference that asks for `.0` on every write and refuses a loop.
struct Tree(Vec<ReadSpec>);

impl CardModule for Tree {
    fn name(&self) -> &'static str {
        "tree"
    }
    fn schema(&self) -> Option<&ModuleSchema> {
        Some(&TREE)
    }
    fn index_paths(&self) -> &'static [&'static str] {
        &["tree.up", "tree.note"]
    }
    fn reads(&self, _op: Operation) -> Vec<ReadSpec> {
        self.0.clone()
    }
    fn check(&self, ctx: &WriteContext<'_>) -> Result<(), Reject> {
        match ctx
            .refs
            .ancestors("tree.up")
            .and_then(|a| a.cycle(ctx.card.id))
        {
            Some(path) => Err(Reject::new("tree", "tree.loop").with_path(path)),
            None => Ok(()),
        }
    }
}

fn registry(specs: &[ReadSpec]) -> Result<Registry, Vec<RegistryError>> {
    Registry::new(vec![Box::new(Tree(specs.to_vec()))], &[])
}

fn types() -> TypeConfig {
    TypeConfig::parse(&json!({"types": {"code": {"modules": ["tree"]}}}), &[]).unwrap()
}

const WRITER: Writer<'static> = Writer {
    caller: Caller::Owner,
    actor: "owner",
    now: "t",
    write_id: "w1",
};

fn new_card(tree: Value) -> Result<ContentDecision, ContentError> {
    let fields = json!({"type": {"name": "code"}, "tree": tree});
    let request = CreateRequest {
        code: "N1".into(),
        title: "New card".into(),
        fields: fields.as_object().unwrap().clone(),
    };
    let input = CreateInput {
        writer: WRITER,
        project_id: 1,
        plan_id: 10,
        workflows: &Workflow::deferrable().into(),
        types: &types(),
        plan: &PlanSettings::default(),
        decisions: None,
        groups: None,
        links: &LinkGraph::default(),
        refs: &RefReads::default(),
        schemas: &[],
    };
    create(&registry(&[]).unwrap(), &input, &request)
}

fn card(id: i64) -> RefCard {
    RefCard {
        id,
        state: "todo".into(),
        class: Some(StateClass::Open),
        archived: false,
        merged: false,
    }
}

fn above(ids: &[i64]) -> Ancestors {
    Ancestors {
        path: "tree.up".into(),
        cards: ids.iter().map(|id| card(*id)).collect(),
    }
}

/// A content write of card 1 through a plugin that asks for `specs`, given `refs`.
fn run(specs: &[ReadSpec], refs: &RefReads) -> Result<(), HookError> {
    let mut stored = Card::new(1, "C1", "t");
    stored
        .fields
        .insert("type".into(), json!({"_v": 1, "name": "code"}));
    let write = Write {
        op: Operation::Content,
        source: Source::Normal,
        force: false,
        sent: &[],
        stored: &stored,
        writer: WRITER,
        workflow: &Workflow::deferrable(),
        stored_workflow: &Workflow::deferrable(),
        types: &types(),
        data: &[],
        plan: Some(&PlanSettings::default()),
        decisions: None,
        groups: None,
        links: Some(&LinkGraph::default()),
        refs,
    };
    let registry = registry(specs).unwrap();
    registry.run(&write, stored.clone(), || Ok(())).map(|_| ())
}

#[test]
fn a_card_reference_holds_a_card_id_and_is_indexed() {
    let decided = new_card(json!({"up": 7, "side": null})).unwrap();
    assert_eq!(decided.card.fields["tree"], json!({"_v": 1, "up": 7}));
    let row = decided.index_rows.iter().find(|r| r.path == "tree.up");
    assert_eq!(row.unwrap().value, json!(7));

    for bad in [json!("E4"), json!(7.5), json!([7]), json!(true)] {
        match new_card(json!({ "up": bad })) {
            Err(ContentError::Invalid(Error::FieldInvalid(e))) => {
                assert_eq!(e[0].path, "/fields/tree/up");
                assert!(matches!(e[0].reason, FieldReason::WrongType { .. }));
            }
            other => panic!("expected field_invalid, got {other:?}"),
        }
    }
}

#[test]
fn a_plugin_follows_only_its_own_indexed_card_references() {
    assert!(registry(&[UP, DOWN]).is_ok());
    // Another module's path, a field that is no reference, one not indexed, no field.
    for path in ["lifecycle.merged_into", "tree.note", "tree.side", "tree.no"] {
        for spec in [
            ReadSpec::AncestorsByPath { path },
            ReadSpec::ReferrersByPath { path },
        ] {
            assert_eq!(
                registry(&[spec]).err(),
                Some(vec![RegistryError::RefRead {
                    module: "tree".into(),
                    path: path.into()
                }])
            );
        }
    }
}

#[test]
fn a_write_without_a_reference_read_a_plugin_asked_for_is_a_bug() {
    let up = RefReads {
        ancestors: vec![above(&[])],
        referrers: vec![],
    };
    let down = RefReads {
        ancestors: vec![],
        referrers: vec![Referrers {
            path: "tree.up".into(),
            cards: vec![],
        }],
    };
    assert_eq!(run(&[UP], &up), Ok(()));
    assert_eq!(run(&[DOWN], &down), Ok(()));
    for (spec, refs) in [(UP, &down), (DOWN, &up)] {
        assert!(matches!(run(&[spec], refs), Err(HookError::Bug(_))));
    }
    let none = RefReads::none(&[ReadSpec::PlanSettings, UP, DOWN]);
    assert_eq!(run(&[UP, DOWN], &none), Ok(()));
}

#[test]
fn a_loop_is_named_from_the_card_back_to_itself() {
    assert_eq!(above(&[]).cycle(1), None);
    assert_eq!(above(&[2, 3]).cycle(1), None);
    assert_eq!(above(&[1]).cycle(1), Some(vec![1, 1]));
    let refs = RefReads {
        ancestors: vec![above(&[2, 3, 1, 4])],
        referrers: vec![],
    };
    match run(&[UP], &refs) {
        Err(HookError::Reject(r)) => assert_eq!(r.path, [1, 2, 3, 1]),
        other => panic!("expected a refusal, got {other:?}"),
    }
}
