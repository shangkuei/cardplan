use cardplan_core::module::{
    BUILTIN_ORDER, CardModule, ModuleField, ModuleSchema, ModuleType, Operation, ReadSpec,
    Registry, RegistryError, StoredSchema,
};
use cardplan_core::schema::{FieldType, ScalarType};

struct Plugin {
    name: &'static str,
    index_paths: &'static [&'static str],
}

impl CardModule for Plugin {
    fn name(&self) -> &'static str {
        self.name
    }
    fn index_paths(&self) -> &'static [&'static str] {
        self.index_paths
    }
}

/// A plugin that requires others.
struct Needs(&'static str, &'static [&'static str]);

impl CardModule for Needs {
    fn name(&self) -> &'static str {
        self.0
    }
    fn requires(&self) -> &'static [&'static str] {
        self.1
    }
}

fn needing(plugins: &[(&'static str, &'static [&'static str])]) -> Vec<Box<dyn CardModule>> {
    let boxed = |p: &(&'static str, _)| -> Box<dyn CardModule> { Box::new(Needs(p.0, p.1)) };
    plugins.iter().map(boxed).collect()
}

#[test]
fn a_required_plugin_comes_before_the_ones_that_require_it() {
    let plugins = needing(&[
        ("alpha", &["zeta", "links"]),
        ("beta", &[]),
        ("gamma", &["alpha"]),
        ("zeta", &["code"]),
    ]);
    let registry = Registry::new(plugins, &[]).unwrap();
    assert_eq!(registry.plugin_names(), ["beta", "zeta", "alpha", "gamma"]);
}

#[test]
fn refuses_a_required_module_that_is_missing() {
    let missing = |module: &str, requires: &str| RegistryError::RequirementMissing {
        module: module.into(),
        requires: requires.into(),
    };
    let plugins = needing(&[("alpha", &["beta", "nope"]), ("beta", &["none"])]);
    let err = Registry::new(plugins, &[]).err().unwrap();
    assert_eq!(err, [missing("alpha", "nope"), missing("beta", "none")]);
}

#[test]
fn refuses_requirements_that_form_a_cycle() {
    // `delta` and `echo` only touch the cycle.
    let plugins = needing(&[
        ("alpha", &["beta"]),
        ("beta", &["charlie", "echo"]),
        ("charlie", &["alpha"]),
        ("delta", &["alpha"]),
        ("echo", &[]),
    ]);
    let err = Registry::new(plugins, &[]).err().unwrap();
    let cycle = ["alpha", "beta", "charlie"].map(str::to_owned).to_vec();
    assert_eq!(err, [RegistryError::RequirementCycle(cycle)]);
    // Two circles, and `middle`, which only leads from one to the other.
    let plugins = needing(&[
        ("a", &["b"]),
        ("b", &["a"]),
        ("middle", &["a"]),
        ("x", &["middle", "y"]),
        ("y", &["x"]),
    ]);
    let err = Registry::new(plugins, &[]).err().unwrap();
    let circle = |a: &str, b: &str| RegistryError::RequirementCycle(vec![a.into(), b.into()]);
    assert_eq!(err, [circle("a", "b"), circle("x", "y")]);
    let err = Registry::new(needing(&[("alpha", &["alpha"])]), &[])
        .err()
        .unwrap();
    assert_eq!(err, [RegistryError::RequirementCycle(vec!["alpha".into()])]);
}

fn plugin(name: &'static str) -> Box<dyn CardModule> {
    Box::new(Plugin {
        name,
        index_paths: &[],
    })
}

#[test]
fn builtins_come_first_in_fixed_order_then_plugins_by_name() {
    let registry = Registry::new(vec![plugin("zeta"), plugin("alpha")], &[]).unwrap();
    let names: Vec<_> = registry.modules().map(|m| m.name()).collect();
    let mut expected: Vec<&str> = BUILTIN_ORDER.to_vec();
    expected.extend(["alpha", "zeta"]);
    assert_eq!(names, expected);
    assert_eq!(
        BUILTIN_ORDER,
        [
            "code",
            "plan",
            "type",
            "workflow",
            "lifecycle",
            "links",
            "audit",
            "decision"
        ]
    );
}

#[test]
fn refuses_duplicate_plugin_names() {
    let err = Registry::new(vec![plugin("extra"), plugin("extra")], &[])
        .err()
        .expect("refused");
    assert_eq!(err, [RegistryError::DuplicateName("extra".into())]);
}

#[test]
fn refuses_plugins_named_like_builtins_or_reserved_keys() {
    let err = Registry::new(
        vec![
            plugin("workflow"),
            plugin("links"),
            plugin("title"),
            plugin("_v"),
            plugin("Bad"),
        ],
        &[],
    )
    .err()
    .expect("refused");
    assert_eq!(
        err,
        [
            RegistryError::BadName("Bad".into()),
            RegistryError::BadName("_v".into()),
            RegistryError::ReservedName("links".into()),
            RegistryError::ReservedName("title".into()),
            RegistryError::ReservedName("workflow".into()),
        ]
    );
}

#[test]
fn refuses_a_plugin_named_like_a_data_schema() {
    let stored = [
        StoredSchema {
            name: "invoice",
            fields: vec!["amount"],
        },
        StoredSchema {
            name: "other",
            fields: vec![],
        },
    ];
    let err = Registry::new(vec![plugin("invoice")], &stored)
        .err()
        .expect("refused");
    assert_eq!(err, [RegistryError::SchemaNameClash("invoice".into())]);
}

#[test]
fn refuses_a_plugin_named_like_a_stored_field() {
    let stored = [
        StoredSchema {
            name: "invoice",
            fields: vec!["amount", "extra"],
        },
        StoredSchema {
            name: "receipt",
            fields: vec!["extra"],
        },
        StoredSchema {
            name: "other",
            fields: vec!["note"],
        },
    ];
    let err = Registry::new(vec![plugin("extra"), plugin("fine")], &stored)
        .err()
        .expect("refused");
    assert_eq!(
        err,
        [
            RegistryError::FieldNameClash {
                plugin: "extra".into(),
                schema: "invoice".into()
            },
            RegistryError::FieldNameClash {
                plugin: "extra".into(),
                schema: "receipt".into()
            },
        ]
    );
}

#[test]
fn a_schema_name_clash_is_reported_once_per_schema() {
    let stored = [
        StoredSchema {
            name: "invoice",
            fields: vec![],
        },
        StoredSchema {
            name: "invoice",
            fields: vec!["amount"],
        },
    ];
    let err = Registry::new(vec![plugin("invoice")], &stored)
        .err()
        .expect("refused");
    assert_eq!(err, [RegistryError::SchemaNameClash("invoice".into())]);
}

#[test]
fn plugin_names_lists_only_the_plugins() {
    let registry = Registry::new(vec![plugin("zeta"), plugin("alpha")], &[]).unwrap();
    assert_eq!(registry.plugin_names(), ["alpha", "zeta"]);
    assert!(
        Registry::new(vec![], &[])
            .unwrap()
            .plugin_names()
            .is_empty()
    );
}

struct Borrower;

impl CardModule for Borrower {
    fn name(&self) -> &'static str {
        "borrower"
    }
    fn schema(&self) -> Option<&cardplan_core::module::ModuleSchema> {
        cardplan_core::module::builtin_schema("audit")
    }
}

#[test]
fn refuses_a_plugin_that_owns_another_schema() {
    let err = Registry::new(vec![Box::new(Borrower)], &[])
        .err()
        .expect("refused");
    assert_eq!(err, [RegistryError::SchemaNotOwn("borrower".into())]);
}

#[test]
fn refuses_index_paths_outside_the_plugin_namespace() {
    let err = Registry::new(
        vec![Box::new(Plugin {
            name: "extra",
            index_paths: &["extra.ok", "plan.lane", "extra"],
        })],
        &[],
    )
    .err()
    .expect("refused");
    assert_eq!(
        err,
        [
            // It has no schema, so no field either.
            RegistryError::IndexPathNotAField {
                module: "extra".into(),
                path: "extra.ok".into()
            },
            RegistryError::IndexPathOutsideNamespace {
                module: "extra".into(),
                path: "plan.lane".into()
            },
            RegistryError::IndexPathOutsideNamespace {
                module: "extra".into(),
                path: "extra".into()
            },
        ]
    );
}

/// A plugin that asks for `spec` when a card is merged.
struct Reader(ReadSpec);

impl CardModule for Reader {
    fn name(&self) -> &'static str {
        "reader"
    }
    fn reads(&self, op: Operation) -> Vec<ReadSpec> {
        match op {
            Operation::Merge => vec![self.0],
            _ => vec![],
        }
    }
}

#[test]
fn a_plugin_may_read_the_plan_but_not_the_link_graph() {
    for spec in [ReadSpec::PlanSettings, ReadSpec::PlanDecisions] {
        assert!(Registry::new(vec![Box::new(Reader(spec))], &[]).is_ok());
    }
    for spec in [
        ReadSpec::LinkTargets,
        ReadSpec::LinkReachable,
        ReadSpec::LinkSources,
    ] {
        assert_eq!(
            Registry::new(vec![Box::new(Reader(spec))], &[]).err(),
            Some(vec![RegistryError::LinkRead("reader".into())])
        );
    }
}

#[test]
fn a_plugins_schema_must_be_versioned() {
    struct Loose;
    static LOOSE: ModuleSchema = ModuleSchema {
        name: "loose",
        versioned: false,
        fields: &[],
    };
    impl CardModule for Loose {
        fn name(&self) -> &'static str {
            "loose"
        }
        fn schema(&self) -> Option<&ModuleSchema> {
            Some(&LOOSE)
        }
    }
    assert_eq!(
        Registry::new(vec![Box::new(Loose)], &[]).err(),
        Some(vec![RegistryError::Unversioned("loose".into())])
    );
}

/// A plugin `mixed` with one field per name and type, and index paths.
struct Mixed(ModuleSchema, &'static [&'static str]);

impl Mixed {
    fn new(fields: &[(&'static str, ModuleType)], paths: &'static [&'static str]) -> Mixed {
        let fields = fields.iter().map(|(name, ty)| ModuleField {
            name,
            ty: *ty,
            nullable: true,
            server_managed: false,
            max_length: None,
        });
        let schema = ModuleSchema {
            name: "mixed",
            versioned: true,
            fields: Vec::leak(fields.collect()),
        };
        Mixed(schema, paths)
    }
}

impl CardModule for Mixed {
    fn name(&self) -> &'static str {
        "mixed"
    }
    fn schema(&self) -> Option<&ModuleSchema> {
        Some(&self.0)
    }
    fn index_paths(&self) -> &'static [&'static str] {
        self.1
    }
}

const TEXT: ModuleType = ModuleType::Plain(FieldType::Scalar(ScalarType::String));

#[test]
fn an_index_path_names_a_field_of_the_schema() {
    let register = |paths| {
        let plugin = Mixed::new(&[("key", TEXT)], paths);
        Registry::new(vec![Box::new(plugin)], &[]).err()
    };
    assert_eq!(register(&["mixed.key"]), None);
    assert_eq!(
        register(&["mixed.nope"]),
        Some(vec![RegistryError::IndexPathNotAField {
            module: "mixed".into(),
            path: "mixed.nope".into()
        }])
    );
}

#[test]
fn a_plugins_fields_have_plain_types_and_names_a_path_can_hold() {
    let fields = [
        ("key", TEXT),
        // The path `mixed.sub.key` would name the field `sub.key` of no one group.
        ("sub.key", TEXT),
        ("Key", TEXT),
        ("_v", TEXT),
        ("list", ModuleType::LinkItems),
    ];
    let plugin = Mixed::new(&fields, &[]);
    assert_eq!(
        Registry::new(vec![Box::new(plugin)], &[]).err(),
        Some(
            ["sub.key", "Key", "_v", "list"]
                .map(|field| RegistryError::BadField {
                    module: "mixed".into(),
                    field: field.into()
                })
                .to_vec()
        )
    );
}
