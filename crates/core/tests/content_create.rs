use std::collections::BTreeMap;

use cardplan_core::content::{ContentError, CreateInput, CreateRequest, create};
use cardplan_core::error::{Error, FieldReason};
use cardplan_core::module::{
    Caller, IndexRow, LinkEnd, LinkGraph, PlanSettings, RefReads, Registry, TypeConfig, Writer,
};
use cardplan_core::schema::{DataSchema, Layer, SchemaDef, merge};
use cardplan_core::workflow::{PlanWorkflows, StateClass, Workflow};
use serde_json::{Map, Value, json};

fn types() -> TypeConfig {
    TypeConfig::parse(
        &json!({"types": {
            "code": {"schemas": ["extra"], "finish_targets": ["decide"]},
            "decide": {},
            "plain": {}
        }}),
        &[],
    )
    .unwrap()
}

fn extra() -> DataSchema {
    let def = SchemaDef::parse(
        &json!({"properties": {
            "model": {"type": "string", "x-indexed": true},
            "n": {"type": "integer"}
        }}),
        Layer::Project,
        &[],
    )
    .unwrap();
    merge("extra", Some(&def), None).unwrap()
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

struct World {
    owner: bool,
    workflows: PlanWorkflows,
    types: TypeConfig,
    plan: PlanSettings,
    links: LinkGraph,
    schemas: Vec<DataSchema>,
}

impl World {
    fn new() -> World {
        World {
            owner: true,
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
                ends: vec![end(7, "plain", "todo"), end(8, "decide", "todo")],
                ..LinkGraph::default()
            },
            schemas: vec![extra()],
        }
    }

    fn run(&self, fields: Value) -> Result<cardplan_core::content::ContentDecision, ContentError> {
        self.run_as("N1", fields)
    }

    fn run_as(
        &self,
        code: &str,
        fields: Value,
    ) -> Result<cardplan_core::content::ContentDecision, ContentError> {
        let Value::Object(fields) = fields else {
            panic!("fields must be an object")
        };
        let request = CreateRequest {
            code: code.into(),
            title: "New card".into(),
            fields,
        };
        let input = CreateInput {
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
            project_id: 1,
            plan_id: 10,
            workflows: &self.workflows,
            types: &self.types,
            plan: &self.plan,
            decisions: None,
            groups: None,
            links: &self.links,
            refs: &RefReads::default(),
            schemas: &self.schemas,
        };
        create(&Registry::new(vec![], &[]).unwrap(), &input, &request)
    }

    fn refused(&self, fields: Value) -> (&'static str, Option<String>) {
        match self.run(fields) {
            Ok(d) => panic!("expected a refusal, got {d:?}"),
            Err(ContentError::Invalid(Error::FieldInvalid(errors))) => {
                ("field_invalid", errors.first().map(|e| e.path.clone()))
            }
            Err(ContentError::Rejected(r)) => (r.code, r.detail.clone()),
            Err(e) => (e.code(), None),
        }
    }
}

fn reason(result: Result<cardplan_core::content::ContentDecision, ContentError>) -> FieldReason {
    match result {
        Err(ContentError::Invalid(Error::FieldInvalid(errors))) => errors[0].reason.clone(),
        other => panic!("expected field_invalid, got {other:?}"),
    }
}

#[test]
fn the_code_module_refuses_a_bad_code() {
    for bad in ["", "n1", "1N", "N-1"] {
        match World::new().run_as(bad, json!({"type": {"name": "plain"}})) {
            Err(ContentError::Rejected(r)) => assert_eq!(
                (r.module, r.code, r.detail.as_deref()),
                ("code", "field_invalid", Some("/code")),
                "{bad:?}"
            ),
            other => panic!("{bad:?}: {other:?}"),
        }
    }
}

#[test]
fn a_new_card_names_its_code_only_at_the_top_level() {
    let result = World::new().run(json!({
        "type": {"name": "plain"}, "code": {"value": "N2"}
    }));
    assert_eq!(reason(result), FieldReason::ServerManaged);
}

#[test]
fn only_the_owner_creates_cards() {
    let mut world = World::new();
    world.owner = false;
    let err = world.run(json!({"type": {"name": "plain"}})).unwrap_err();
    assert_eq!(err, ContentError::OutOfScope);
    assert_eq!(err.status(), 403);
}

#[test]
fn a_new_card_starts_in_the_initial_state_with_every_built_in_at_version_one() {
    let d = World::new()
        .run(json!({
            "plan": {"lane": "l1"},
            "type": {"name": "code"},
            "links": {"items": [{"to": 7, "kind": "start"}]},
            "extra": {"model": "m1", "n": 2}
        }))
        .unwrap();
    let f = &d.card.fields;
    assert_eq!(f["code"], json!({"_v": 1, "value": "N1"}));
    assert_eq!(
        f["plan"],
        json!({"_v": 1, "project_id": 1, "plan_id": 10, "lane": "l1"})
    );
    assert_eq!(f["type"], json!({"_v": 1, "name": "code"}));
    assert_eq!(f["workflow"], json!({"_v": 1, "state": "todo"}));
    assert_eq!(f["lifecycle"], json!({"_v": 1}));
    assert_eq!(
        f["links"],
        json!({"_v": 1, "items": [{"to": 7, "kind": "start"}]})
    );
    assert_eq!(f["extra"], json!({"_v": 1, "model": "m1", "n": 2}));
    assert!(f.get("audit").is_none());
    assert_eq!((d.card.code(), d.card.title.as_str()), ("N1", "New card"));
    assert!(d.card.versions().values().all(|v| *v == 1));
    for row in [
        ("plan.lane", json!("l1")),
        ("links.start", json!(7)),
        ("extra.model", json!("m1")),
    ] {
        assert!(
            d.index_rows.contains(&IndexRow {
                path: row.0.into(),
                value: row.1.clone()
            }),
            "{row:?} in {:?}",
            d.index_rows
        );
    }
}

#[test]
fn links_default_to_none() {
    let d = World::new()
        .run(json!({"type": {"name": "plain"}}))
        .unwrap();
    assert_eq!(d.card.fields["links"], json!({"_v": 1, "items": []}));
    assert_eq!(
        d.card.fields["plan"],
        json!({"_v": 1, "project_id": 1, "plan_id": 10})
    );
}

#[test]
fn workflow_lifecycle_and_audit_are_not_written_on_create() {
    let world = World::new();
    for (schema, value) in [
        ("workflow", json!({"state": "doing"})),
        ("lifecycle", json!({"merged_into": 7})),
        ("audit", json!({"created_by": "x"})),
    ] {
        let mut fields = Map::new();
        fields.insert("type".into(), json!({"name": "plain"}));
        fields.insert(schema.into(), value);
        let result = world.run(Value::Object(fields.clone()));
        assert_eq!(reason(result), FieldReason::ServerManaged, "{schema}");
        assert_eq!(
            world.refused(Value::Object(fields)),
            ("field_invalid", Some(format!("/fields/{schema}")))
        );
    }
}

#[test]
fn the_plan_the_card_belongs_to_is_not_written_by_the_request() {
    let world = World::new();
    let fields = json!({"type": {"name": "plain"}, "plan": {"plan_id": 11}});
    assert_eq!(
        world.refused(fields.clone()),
        ("field_invalid", Some("/fields/plan/plan_id".into()))
    );
    assert_eq!(reason(world.run(fields)), FieldReason::ServerManaged);
}

#[test]
fn the_type_is_required_and_must_exist() {
    let world = World::new();
    assert_eq!(
        world.refused(json!({})),
        ("field_invalid", Some("/fields/type/name".into()))
    );
    assert_eq!(
        world.refused(json!({"type": {"name": "nope"}})),
        ("field_invalid", Some("/fields/type/name".into()))
    );
    // The type is what is wrong, not the data it would apply.
    assert_eq!(
        world.refused(json!({"type": {"name": "nope"}, "extra": {"model": "m1"}})),
        ("field_invalid", Some("/fields/type/name".into()))
    );
}

#[test]
fn data_schemas_must_be_applied_by_the_type_and_valid() {
    let world = World::new();
    assert_eq!(
        world.refused(json!({"type": {"name": "plain"}, "extra": {"model": "m1"}})),
        ("field_invalid", Some("/fields/extra".into()))
    );
    assert_eq!(
        world.refused(json!({"type": {"name": "code"}, "extra": {"n": "two"}})),
        ("field_invalid", Some("/fields/extra/n".into()))
    );
    // A request may not set a version or name fields the schema lacks, even as null.
    assert_eq!(
        world.refused(json!({"type": {"name": "code"}, "extra": {"_v": 9, "model": "m"}})),
        ("field_invalid", Some("/fields/extra/_v".into()))
    );
    assert_eq!(
        world.refused(json!({"type": {"name": "code"}, "extra": {"bogus": null, "model": "m"}})),
        ("field_invalid", Some("/fields/extra/bogus".into()))
    );
    // An empty, null or all-null data schema value is no value.
    for extra in [json!(null), json!({}), json!({"model": null})] {
        let d = world
            .run(json!({"type": {"name": "code"}, "extra": extra}))
            .unwrap();
        assert!(d.card.fields.get("extra").is_none(), "{extra}");
        assert!(!d.versions.contains_key("extra"), "{extra}");
    }
    // Unknown keys are named by an escaped JSON Pointer.
    assert_eq!(
        world.refused(json!({"type": {"name": "code"}, "a/b": {}})),
        ("field_invalid", Some("/fields/a~1b".into()))
    );
}

#[test]
fn a_lane_must_be_one_of_the_plan() {
    assert_eq!(
        World::new().refused(json!({"type": {"name": "plain"}, "plan": {"lane": "l9"}})),
        ("field_invalid", Some("/fields/plan/lane".into()))
    );
}

#[test]
fn initial_links_follow_the_link_rules() {
    let mut world = World::new();
    let link = |to: i64, kind: &str| json!({"type": {"name": "code"}, "links": {"items": [{"to": to, "kind": kind}]}});
    assert_eq!(
        world.refused(link(99, "start")),
        ("field_invalid", Some("/fields/links/items/0/to".into()))
    );
    // finish links from `code` may only point at `decide` cards.
    assert_eq!(world.refused(link(7, "finish")).0, "link_target_invalid");
    world.run(link(8, "finish")).unwrap();
    assert_eq!(
        world.refused(json!({"type": {"name": "plain"}, "links": {"items": [
            {"to": 7, "kind": "start"}, {"to": 7, "kind": "start"}
        ]}})),
        ("conflict", Some("link_exists".into()))
    );
    world.links.ends[0].archived = true;
    world.links.ends[0].class = StateClass::Open;
    assert_eq!(world.refused(link(7, "start")).0, "card_archived");
}

#[test]
fn required_data_fields_must_be_sent() {
    let mut world = World::new();
    let def = SchemaDef::parse(
        &json!({"properties": {"model": {"type": "string"}}, "required": ["model"]}),
        Layer::Project,
        &[],
    )
    .unwrap();
    world.schemas = vec![merge("extra", Some(&def), None).unwrap()];
    for extra in [None, Some(json!({})), Some(json!({"model": null}))] {
        let mut fields = json!({"type": {"name": "code"}});
        if let Some(extra) = extra.clone() {
            fields["extra"] = extra;
        }
        assert_eq!(world.refused(fields).0, "field_invalid", "{extra:?}");
    }
    let d = world
        .run(json!({"type": {"name": "code"}, "extra": {"model": "m"}}))
        .unwrap();
    assert_eq!(d.card.fields["extra"]["model"], "m");
}

#[test]
fn a_new_card_follows_the_workflow_of_its_type() {
    let mut world = World::new();
    let mut def = Workflow::deferrable().to_def();
    def.name = "own".into();
    def.initial = "new".into();
    def.states[0].key = "new".into();
    def.transitions.clear();
    world.workflows.types = BTreeMap::from([("plain".into(), Workflow::new(def).unwrap())]);
    let state = |ty: &str| {
        let d = world.run(json!({"type": {"name": ty}})).unwrap();
        d.card.fields["workflow"]["state"].clone()
    };
    assert_eq!(state("plain"), "new");
    assert_eq!(state("code"), "todo");
}
