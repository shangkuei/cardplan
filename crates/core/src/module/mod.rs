mod builtin;
mod links;
mod refs;
mod registry;
mod run;
mod schema;
mod type_config;

use serde_json::{Map, Value};

use crate::card::Card;
use crate::schema::DataSchema;
use crate::workflow::{RuleDef, StateClass, StateDef, TransitionDef, Workflow};

pub(crate) use builtin::{NOTE_FIELD, PR_FIELD};
pub use links::{
    Blocked, Edge, Link, LinkEnd, LinkGraph, LinkKind, LinkedCard, blocks, gates_open, links_of,
};
pub use refs::{Ancestors, RefCard, RefReads, Referrers};
pub use registry::{BUILTIN_ORDER, Registry, RegistryError, RuleIssue, StoredSchema};
pub use run::{Decided, HookError};
pub use schema::{ModuleField, ModuleSchema, ModuleType, builtin_schema, write_builtin};
pub use type_config::{
    Behaviour, FinishLink, Preamble, SettingsIssue, TypeConfig, TypeDef, TypeUse,
};

/// The behaviour that requires a PR from the stage its `stage` setting names on: the
/// workflow's review states and the done class (`review`, when it is not set), or the done
/// class only (`done`).
pub const PR_ON_REVIEW: &str = "pr_on_review";
/// The behaviour that turns a finished card's note into a plan decision.
pub const DECISION_ON_DONE: &str = "decision_on_done";

/// The workflow rule that requires a card field, named by the setting `field`
/// (`<schema>.<field>`), to have a value; with `this_write`, the write itself must send it.
pub const REQUIRE_FIELD: &str = "require_field";
/// The workflow rule, on done states only, that turns a finished card's note into a plan
/// decision and reopens it when the card leaves the done class.
pub const RECORD_DECISION: &str = "record_decision";

/// Where a workflow rule is written.
#[derive(Debug, Clone, Copy)]
pub enum RulePlace<'a> {
    State(&'a StateDef),
    Transition(&'a TransitionDef),
}

/// A card module: a built-in schema, a behaviour-only module or a plugin.
/// Modules are pure: no clock, no randomness and no I/O.
///
/// The built-in modules serve every card. A plugin's write hooks run on the cards whose
/// type lists it in `modules` (the type the write leaves the card with).
pub trait CardModule: Send + Sync + 'static {
    /// The unique name; for a module with a schema, also its key in `fields`.
    fn name(&self) -> &'static str;

    /// The schema this module owns, or `None` for a behaviour-only module.
    fn schema(&self) -> Option<&ModuleSchema> {
        None
    }

    /// Whether a plugin's `check` and `validate` also run on cards of types that do not
    /// list it, to guard what other cards hold. There it sees no behaviours, and
    /// `on_change` is not called.
    fn every_type(&self) -> bool {
        false
    }

    /// The behaviours this module provides, which type settings can turn on.
    fn behaviours(&self) -> &'static [&'static str] {
        &[]
    }

    /// Checks the settings a type gives one of this module's behaviours. A module that
    /// takes none leaves this alone.
    fn check_settings(
        &self,
        _behaviour: &str,
        settings: &Map<String, Value>,
    ) -> Result<(), SettingsIssue> {
        known_settings(settings, &[])
    }

    /// The workflow rules this module provides; a plugin's are named `<plugin>.<name>`.
    /// `check` and `validate` run where one applies, though the card's type may not list
    /// the plugin.
    fn rules(&self) -> &'static [&'static str] {
        &[]
    }

    /// Checks one of this module's rules where a workflow puts it: its settings, and
    /// whether it may stand there. An issue with an empty key is about the rule itself.
    fn check_rule(
        &self,
        rule: &RuleDef,
        _place: RulePlace<'_>,
        _workflow: &Workflow,
    ) -> Result<(), SettingsIssue> {
        known_settings(&rule.settings, &[])
    }

    /// The `card_index` paths this module writes, each under `<name>.`. A plugin's are
    /// `<name>.<field>`, for a field of its schema.
    fn index_paths(&self) -> &'static [&'static str] {
        &[]
    }

    /// Extra data every write of this kind needs, whatever the card. A plugin may not
    /// ask for the link reads.
    fn reads(&self, _op: Operation) -> Vec<ReadSpec> {
        vec![]
    }

    /// A check on the candidate head, before the readiness checks and gates.
    fn check(&self, _ctx: &WriteContext<'_>) -> Result<(), Reject> {
        Ok(())
    }

    /// Further changes caused by this write.
    fn on_change(&self, _ctx: &WriteContext<'_>) -> Result<Vec<Effect>, Reject> {
        Ok(vec![])
    }

    /// Checks beyond types on the card about to be committed.
    fn validate(&self, _ctx: &WriteContext<'_>) -> Result<(), Reject> {
        Ok(())
    }

    /// The `card_index` rows for this module's value, only called when the
    /// card has a value for the module's schema: one for each value of each field in
    /// `index_paths`. The store reads a plugin's values from those fields itself, so a
    /// plugin does not override this.
    fn index_rows(&self, value: &Value) -> Vec<IndexRow> {
        let fields = self.index_paths().iter().filter_map(|path| {
            let field = path.strip_prefix(self.name())?.strip_prefix('.')?;
            Some((*path, value.get(field)?))
        });
        fields.flat_map(|(path, v)| value_rows(path, v)).collect()
    }

    /// A computed display value for read views; it cannot refuse a write. A plugin's is
    /// asked for on cards of the types `check` runs on.
    fn decorate(&self, _view: &ReadView<'_>) -> Option<Value> {
        None
    }
}

/// A change a module asks for. The store turns these into writes.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Fields of the module's own schema, merged field by field. A card may hold no data
    /// of a plugin its type lists: the result must still have every field the schema
    /// requires, so a plugin that only stamps such data looks at the card first.
    SetOwnFields(Value),
    /// Records a decision and supersedes the card's current one.
    RecordDecision { title: String, body: String },
    /// Marks the card's current decisions as reopened.
    ReopenDecisions,
    /// An inbox item tied to this status write.
    AddInbox { kind: InboxKind, text: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboxKind {
    Todo,
    Ask,
}

/// Extra data a write may read, from a fixed menu. More kinds join as
/// modules need them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadSpec {
    /// The plan's lanes and phases.
    PlanSettings,
    /// The plan's current decisions.
    PlanDecisions,
    /// The groups of `dimension` open to the card's project.
    Groups { dimension: &'static str },
    /// The cards the card links to, before and after the write.
    LinkTargets,
    /// The edges reachable from the targets of the card's links.
    LinkReachable,
    /// The edges that point at the card, with their source cards.
    LinkSources,
    /// The cards reached by following the module's own card reference field `path`
    /// (`<name>.<field>`, one of its index paths) from the written card's value after the
    /// write, within the project.
    AncestorsByPath { path: &'static str },
    /// The other cards of the project, not archived and not merged, whose value at the module's
    /// own card reference field `path` is the written card.
    ReferrersByPath { path: &'static str },
}

impl ReadSpec {
    /// Whether the read is one of the link graph, which only the links module asks for:
    /// a write may leave out the parts its rules do not look at.
    pub(crate) fn is_link_graph(self) -> bool {
        matches!(
            self,
            ReadSpec::LinkTargets | ReadSpec::LinkReachable | ReadSpec::LinkSources
        )
    }

    /// The card reference field the read follows.
    pub(crate) fn ref_path(self) -> Option<&'static str> {
        match self {
            ReadSpec::AncestorsByPath { path } | ReadSpec::ReferrersByPath { path } => Some(path),
            _ => None,
        }
    }
}

/// The kind of write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Create,
    Status,
    Content,
    /// Adding or removing links on their own; the server's link writes run as `Content`.
    Links,
    Archive,
    Unarchive,
    Merge,
    Unmerge,
    ChangeType,
}

impl Operation {
    /// Every operation.
    pub(crate) const ALL: [Operation; 9] = [
        Operation::Create,
        Operation::Status,
        Operation::Content,
        Operation::Links,
        Operation::Archive,
        Operation::Unarchive,
        Operation::Merge,
        Operation::Unmerge,
        Operation::ChangeType,
    ];
}

/// Where a write comes from; both import paths are `Import`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Normal,
    Import,
}

/// The values of a card the checks look at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardHead {
    pub title: String,
    pub type_name: Option<String>,
    pub state: Option<String>,
    pub note: Option<String>,
    pub pr: Option<i64>,
}

impl CardHead {
    pub fn of(card: &Card) -> CardHead {
        let get = |schema: &str, field: &str| card.live(schema).and_then(|v| v.get(field));
        let text = |schema, field| {
            get(schema, field)
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        CardHead {
            title: card.title.clone(),
            type_name: text("type", "name"),
            state: text("workflow", "state"),
            note: text("workflow", "note"),
            pr: get("workflow", "pr").and_then(Value::as_i64),
        }
    }
}

/// Who sends a write. Web writes act as the owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    Owner,
    Session,
}

/// Who writes, when, and under which write id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Writer<'a> {
    pub caller: Caller,
    /// The display name the write's events record.
    pub actor: &'a str,
    /// The server time of the write, UTC with milliseconds.
    pub now: &'a str,
    pub write_id: &'a str,
}

/// A current decision of a plan: neither superseded nor reopened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanDecision {
    pub id: i64,
    /// Its number in the plan.
    pub ord: i64,
    pub title: String,
    pub body: String,
    /// The card it came from; `None` for a decision added on its own.
    pub card: Option<i64>,
}

/// A named group of cards, such as a cycle, that projects share.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// What kind of group it is; the core gives it no meaning.
    pub dimension: String,
    /// Unique in the dimension.
    pub key: String,
    pub closed: bool,
}

/// The plan's lanes and phases.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlanSettings {
    pub lanes: Vec<String>,
    pub phases: Vec<String>,
}

/// A write as [`Registry::run`] takes it, besides the candidate card.
#[derive(Debug, Clone, Copy)]
pub struct Write<'a> {
    pub op: Operation,
    pub source: Source,
    /// The owner's `--force`.
    pub force: bool,
    /// The card fields a status request sends, `null` included, as `<schema>.<field>`.
    pub sent: &'a [&'a str],
    /// The card as stored; on create, a card with no fields.
    pub stored: &'a Card,
    pub writer: Writer<'a>,
    /// The workflow of the card's type, as the write leaves it.
    pub workflow: &'a Workflow,
    /// The workflow of the stored card: another one when the write changes the type to one
    /// with its own.
    pub stored_workflow: &'a Workflow,
    /// The effective type settings of the card's plan.
    pub types: &'a TypeConfig,
    /// The merged data schemas the card's type applies.
    pub data: &'a [&'a DataSchema],
    /// Present when a module asked for [`ReadSpec::PlanSettings`].
    pub plan: Option<&'a PlanSettings>,
    /// Present when a module asked for [`ReadSpec::PlanDecisions`]: the decisions stored
    /// before the write, without the ones it records itself.
    pub decisions: Option<&'a [PlanDecision]>,
    /// Present when a module asked for [`ReadSpec::Groups`]: the groups open to the card's
    /// project, of the dimensions asked for and maybe others.
    pub groups: Option<&'a [Group]>,
    /// The links around the card, for the links module only: it holds what that module's
    /// rules need for this write, so it may be empty or partial.
    pub links: Option<&'a LinkGraph>,
    /// The card reference reads the modules asked for.
    pub refs: &'a RefReads,
}

/// A write as a module's hooks see it. Every module gets the same values except
/// `behaviours` and `rules`, and every hook the same except `card`.
#[derive(Debug, Clone, Copy)]
pub struct WriteContext<'a> {
    pub op: Operation,
    pub source: Source,
    /// The owner's `--force`.
    pub force: bool,
    /// The card fields a status request sends, `null` included, as `<schema>.<field>`.
    pub sent: &'a [&'a str],
    /// The card as stored; on create, a card with no fields.
    pub stored: &'a Card,
    /// The whole card with the request applied; in `validate`, the card about to be
    /// committed.
    pub card: &'a Card,
    /// The head of `stored`.
    pub old: &'a CardHead,
    /// The head of `card`.
    pub new: &'a CardHead,
    /// The behaviours of this module the card's type turns on, with their settings.
    pub behaviours: &'a [&'a Behaviour],
    /// This module's workflow rules for this write, besides the behaviours. Only a status
    /// write has any: the rules of the state it leaves the card in, entered or not, then
    /// those of the transition it takes. An import takes no transition.
    pub rules: &'a [&'a RuleDef],
    pub writer: Writer<'a>,
    /// The workflow of the card's type, as the write leaves it.
    pub workflow: &'a Workflow,
    /// The workflow of the stored card: another one when the write changes the type to one
    /// with its own.
    pub stored_workflow: &'a Workflow,
    /// The effective type settings of the card's plan.
    pub types: &'a TypeConfig,
    /// The merged data schemas the card's type applies.
    pub data: &'a [&'a DataSchema],
    /// Present when a module asked for [`ReadSpec::PlanSettings`].
    pub plan: Option<&'a PlanSettings>,
    /// Present when a module asked for [`ReadSpec::PlanDecisions`]: the decisions stored
    /// before the write, without the ones it records itself.
    pub decisions: Option<&'a [PlanDecision]>,
    /// Present when a module asked for [`ReadSpec::Groups`]: the groups open to the card's
    /// project, of the dimensions asked for and maybe others.
    pub groups: Option<&'a [Group]>,
    /// The links around the card, for the links module only: it holds what that module's
    /// rules need for this write, so it may be empty or partial.
    pub links: Option<&'a LinkGraph>,
    /// The card reference reads the modules asked for.
    pub refs: &'a RefReads,
}

impl<'a> WriteContext<'a> {
    /// This module's behaviour `name`, when the card's type turns it on.
    pub fn behaviour(&self, name: &str) -> Option<&'a Behaviour> {
        self.behaviours.iter().copied().find(|b| b.name == name)
    }

    /// Whether the stored card was in a done state.
    pub fn was_done(&self) -> bool {
        done(self.old, self.stored_workflow)
    }

    /// Whether the write leaves the card in a done state.
    pub fn is_done(&self) -> bool {
        done(self.new, self.workflow)
    }

    /// Whether the write moves the card to another state.
    pub fn moves(&self) -> bool {
        self.new.state != self.old.state
    }
}

fn done(head: &CardHead, workflow: &Workflow) -> bool {
    head.state.as_deref().and_then(|s| workflow.class_of(s)) == Some(StateClass::Done)
}

/// Refuses the first of `settings` whose key is not in `keys`.
pub fn known_settings(settings: &Map<String, Value>, keys: &[&str]) -> Result<(), SettingsIssue> {
    match settings.keys().find(|k| !keys.contains(&k.as_str())) {
        None => Ok(()),
        Some(key) => Err(SettingsIssue {
            key: key.clone(),
            detail: "not a known setting".into(),
        }),
    }
}

/// The most characters a workflow note, and each `todo` or `ask` item, may hold.
pub const NOTE_MAX_LENGTH: u64 = 200;

/// A refused write: the module that refused it and the API error code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reject {
    pub module: &'static str,
    pub code: &'static str,
    pub detail: Option<String>,
    /// The cards the refusal names, such as the sources of `still_depended`.
    pub cards: Vec<LinkedCard>,
    /// For `link_cycle`, the way round, starting and ending at the card.
    pub path: Vec<i64>,
}

impl Reject {
    pub fn new(module: &'static str, code: &'static str) -> Reject {
        Reject {
            module,
            code,
            detail: None,
            cards: vec![],
            path: vec![],
        }
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Reject {
        self.detail = Some(detail.into());
        self
    }

    pub fn with_cards(mut self, cards: Vec<LinkedCard>) -> Reject {
        self.cards = cards;
        self
    }

    pub fn with_path(mut self, path: Vec<i64>) -> Reject {
        self.path = path;
        self
    }
}

/// One `card_index` row.
#[derive(Debug, Clone, PartialEq)]
pub struct IndexRow {
    pub path: String,
    pub value: Value,
}

/// The rows of a field's value at `path`: one per distinct value of a list, none for
/// `null`.
fn value_rows(path: &str, value: &Value) -> Vec<IndexRow> {
    let values = match value {
        Value::Array(items) => items.as_slice(),
        Value::Null => &[],
        v => std::slice::from_ref(v),
    };
    let mut out: Vec<IndexRow> = Vec::new();
    for value in values {
        if !out.iter().any(|r| r.value == *value) {
            out.push(IndexRow {
                path: path.to_owned(),
                value: value.clone(),
            });
        }
    }
    out
}

/// A card as read views show it.
#[derive(Debug, Clone, Copy)]
pub struct ReadView<'a> {
    pub card: &'a Card,
}

/// Module and type names: `[a-z][a-z0-9_]*`.
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}
