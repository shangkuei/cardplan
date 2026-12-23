mod builtin;
mod links;
mod refs;
mod registry;
mod roles;
mod run;
mod schema;
mod type_config;

use serde_json::{Map, Value};

use crate::card::Card;
pub use crate::schema::valid_name;
use crate::schema::{DataSchema, FieldType, Role};
use crate::workflow::{RuleDef, StateClass, StateDef, TransitionDef, Workflow};

pub use builtin::missing_fields;
pub(crate) use builtin::{NOTE_FIELD, PR_FIELD};
pub use links::{
    Blocked, Edge, Link, LinkEnd, LinkGraph, LinkKind, LinkedCard, blocks, gates_open, links_of,
};
pub use refs::{Ancestors, RefCard, RefReads, Referrers};
pub use registry::{BUILTIN_ORDER, Registry, RegistryError, RuleIssue, StoredSchema};
pub use run::{Decided, HookError};
pub use schema::{ModuleField, ModuleSchema, ModuleType, builtin_schema, write_builtin};
pub use type_config::{
    FinishLink, HandledBy, Preamble, SettingsIssue, TypeConfig, TypeDef, TypeUse,
};

/// The workflow rule that requires a card field, named by the setting `field`
/// (`<schema>.<field>`), to have a value; with `this_write`, the write itself must send it.
pub const REQUIRE_FIELD: &str = "require_field";
/// The workflow rule, on done states only, that turns a finished card's note into a plan
/// decision and reopens it when the card leaves the done class.
pub const RECORD_DECISION: &str = "record_decision";
/// The workflow rule that adds an inbox item, of the setting `kind` (`todo` or `ask`) and
/// with the setting `text`, when a card moves there. An import adds none.
pub const ADD_INBOX: &str = "add_inbox";

/// Where a workflow rule is written.
#[derive(Debug, Clone, Copy)]
pub enum RulePlace<'a> {
    State(&'a StateDef),
    Transition(&'a TransitionDef),
}

/// A card module: a built-in schema, a module with rules only or a plugin.
/// Modules are pure: no clock, no randomness and no I/O.
///
/// The built-in modules serve every card. A plugin's write hooks run on the cards whose
/// type lists it in `modules` (the type the write leaves the card with), and where one
/// of its workflow rules applies.
pub trait CardModule: Send + Sync + 'static {
    /// The unique name; for a module with a schema, also its key in `fields`.
    fn name(&self) -> &'static str;

    /// The schema this module owns, or `None` for a module with rules only.
    fn schema(&self) -> Option<&ModuleSchema> {
        None
    }

    /// The modules whose fields or work this one builds on. A plugin's hooks run after those
    /// of the plugins it requires, and type settings that list it must list them too when they
    /// are written. Settings stored before the plugin came to require another are not
    /// checked again, so its hooks may then run without the other's. So may the hooks that
    /// `every_type` or a workflow rule runs on a card whose type does not list it. Built-in
    /// modules are always there; a plugin may name them for the record.
    fn requires(&self) -> &'static [&'static str] {
        &[]
    }

    /// The roles a plugin defines, each named `<plugin>.<name>`, with the type of the fields
    /// that may have it. A role keeps its type for good, as data schemas may hold it.
    fn roles(&self) -> &'static [(&'static str, FieldType)] {
        &[]
    }

    /// The roles this module gives its own fields, as (role, field), each once: built-in
    /// roles or ones a plugin defines. In one type, a role has one provider: a module or a
    /// data schema field with `x-role`.
    fn provides(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }

    /// The roles a plugin reads with [`WriteContext::role`], whoever provides them. Type
    /// settings that list it are refused when nothing in the type does. A data schema may
    /// still give a role up later, and settings stored before the plugin came to need a role
    /// are not checked again, so the role can be without a value then, as it can where
    /// `every_type` or a workflow rule runs its hooks on a card whose type does not list
    /// the plugin.
    fn needs(&self) -> &'static [&'static str] {
        &[]
    }

    /// Whether a plugin's `check` and `validate` also run on cards of types that do not
    /// list it, to guard what other cards hold. `on_change` is not called there, unless
    /// one of the module's rules applies.
    fn every_type(&self) -> bool {
        false
    }

    /// The workflow rules this module provides; a plugin's are named `<plugin>.<name>`.
    /// `check`, `on_change` and `validate` run where one applies, though the card's type
    /// may not list the plugin. That type gives the card none of the plugin's fields: any
    /// it holds were left behind and don't count, and setting them there is an error of the
    /// plugin. See [`WriteContext::lists`].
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

    /// Whether `validate` refuses every status write that takes a done card out of the done
    /// class, going by the references `refs` that a status write reads. `prime` leaves such
    /// moves out of those it offers; it reads ancestors only, no referrers.
    fn stays_done(&self, _refs: &RefReads) -> bool {
        false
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
    /// asked for on cards whose type lists it, or on every card with [`CardModule::every_type`].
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
    /// An inbox item tied to this write's event: 1 to [`NOTE_MAX_LENGTH`] characters. The
    /// hooks also run on an edit or a status write that changes nothing, and an item
    /// makes that one write an event, so a module that tells of a change compares the card
    /// with the stored one.
    AddInbox { kind: InboxKind, text: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboxKind {
    Todo,
    Ask,
}

/// The kind and text of an [`Effect::AddInbox`].
pub type InboxItem = (InboxKind, String);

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

/// A write as a module's hooks see it. Every module gets the same values except `rules`,
/// and every hook the same except `card`.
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
    /// This module's workflow rules for this write. Only a status write has any:
    /// the rules of the state it leaves the card in, entered or not, then those of the
    /// transition it takes. An import takes no transition.
    pub rules: &'a [&'a RuleDef],
    /// `data`, then the roles the card's modules provide.
    pub(crate) roles: &'a [&'a DataSchema],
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

/// `value` with its whole floats as integers, where they fit.
fn whole(value: Value) -> Value {
    match value {
        Value::Array(items) => items.into_iter().map(whole).collect(),
        Value::Number(ref n) if n.is_f64() => match n.as_f64() {
            Some(f) if f.fract() == 0.0 && f >= -(2f64.powi(63)) && f < 2f64.powi(63) => {
                Value::from(f as i64)
            }
            _ => value,
        },
        _ => value,
    }
}

impl<'a> WriteContext<'a> {
    /// Whether the stored card was in a done state.
    pub fn was_done(&self) -> bool {
        done(self.old, self.stored_workflow)
    }

    /// Whether the write leaves the card in a done state.
    pub fn is_done(&self) -> bool {
        done(self.new, self.workflow)
    }

    /// The value `card` (this write's `stored` or `card`) has for `role`, whichever field
    /// of its new type provides it, so `stored` may show no value when the write changes
    /// the type. `None` when that is empty, when nothing provides the role, and for a name
    /// that is no role. Whole numbers come as integers, however they are stored (`9.0` as
    /// `9`), so `as_i64` reads any that fits.
    pub fn role(&self, card: &Card, role: &str) -> Option<Value> {
        card.roles(self.roles)
            .remove(&Role::parse(role)?)
            .map(whole)
    }

    /// Whether the card's type, as the write leaves it, lists the plugin `name`.
    pub fn lists(&self, name: &str) -> bool {
        let def = self
            .new
            .type_name
            .as_deref()
            .and_then(|t| self.types.get(t));
        def.is_some_and(|d| d.uses(name))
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
    /// A plugin's is `<plugin>.<name>`.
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
