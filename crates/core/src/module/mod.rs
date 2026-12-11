mod builtin;
mod registry;
mod run;
mod schema;
mod type_config;

use serde_json::Value;

use crate::card::Card;
use crate::workflow::Workflow;

pub use registry::{BUILTIN_ORDER, Registry, RegistryError};
pub use run::{Decided, HookError};
pub use schema::{ModuleField, ModuleSchema, builtin_schema, write_builtin};
pub use type_config::{Preamble, TypeConfig, TypeDef};

/// The behaviour that requires a PR before a card enters `review`.
pub const PR_ON_REVIEW: &str = "pr_on_review";
/// The behaviour that turns a finished card's note into a plan decision.
pub const DECISION_ON_DONE: &str = "decision_on_done";

/// A card module: a built-in schema, a behaviour-only module or a plugin.
/// Modules are pure: no clock, no randomness and no I/O.
pub trait CardModule: Send + Sync + 'static {
    /// The unique name; for a module with a schema, also its key in `fields`.
    fn name(&self) -> &'static str;

    /// The schema this module owns, or `None` for a behaviour-only module.
    fn schema(&self) -> Option<&ModuleSchema> {
        None
    }

    /// The behaviours this module provides, which type settings can turn on.
    fn behaviours(&self) -> &'static [&'static str] {
        &[]
    }

    /// The `card_index` paths this module writes, each under `<name>.`.
    fn index_paths(&self) -> &'static [&'static str] {
        &[]
    }

    /// Extra data this write needs beyond the base snapshot.
    fn reads(&self, _op: Operation, _card: &CardHead) -> Vec<ReadSpec> {
        vec![]
    }

    /// A check on the candidate head, before the readiness checks and gates.
    /// `active` holds the behaviours of this module the card's type turns on.
    fn check(
        &self,
        _snap: &Snapshot<'_>,
        _change: &CardChange,
        _active: &[&str],
    ) -> Result<(), Reject> {
        Ok(())
    }

    /// Further changes caused by this write.
    fn on_change(
        &self,
        _snap: &Snapshot<'_>,
        _change: &CardChange,
        _active: &[&str],
    ) -> Result<Vec<Effect>, Reject> {
        Ok(vec![])
    }

    /// Checks beyond types on the card about to be committed.
    fn validate(&self, _snap: &Snapshot<'_>, _card: &Card) -> Result<(), Reject> {
        Ok(())
    }

    /// The `card_index` rows for this module's value.
    fn index_rows(&self, _value: &Value) -> Vec<IndexRow> {
        vec![]
    }

    /// A computed display value for read views; it cannot refuse a write.
    fn decorate(&self, _view: &ReadView<'_>) -> Option<Value> {
        None
    }
}

/// A change a module asks for. The store turns these into writes.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Fields of the module's own schema, merged field by field.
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

/// Extra data a write may read, from a fixed menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadSpec {
    /// Cards in the same plan whose index value at `path` equals this card's.
    SiblingsByPath { path: &'static str },
    /// The plan's lanes, phases and milestones.
    PlanSettings,
    /// The plan's current decisions.
    PlanDecisions,
    /// The card's reserved codes.
    CardReservations,
    /// The card's open inbox items.
    CardInbox,
}

/// The kind of write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Create,
    Status,
    Content,
    Links,
    Archive,
    Unarchive,
    Merge,
    Unmerge,
    ChangeType,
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
    pub type_name: Option<String>,
    pub state: Option<String>,
    pub note: Option<String>,
    pub pr: Option<u64>,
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
            type_name: text("type", "name"),
            state: text("workflow", "state"),
            note: text("workflow", "note"),
            pr: get("workflow", "pr").and_then(Value::as_u64),
        }
    }
}

/// A write as the modules see it: the head before and after the request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardChange {
    pub op: Operation,
    pub source: Source,
    /// The owner's `--force`.
    pub force: bool,
    /// Whether the request carries `pr` (a number or `null`).
    pub pr_in_request: bool,
    pub old: CardHead,
    pub new: CardHead,
}

/// The plan's lanes and phases.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlanSettings {
    pub lanes: Vec<String>,
    pub phases: Vec<String>,
}

/// What a write reads before the modules run.
#[derive(Debug, Clone, Copy)]
pub struct Snapshot<'a> {
    /// The card as stored.
    pub card: &'a Card,
    /// The workflow of the card's plan.
    pub workflow: &'a Workflow,
    /// The effective type settings of the card's plan.
    pub types: &'a TypeConfig,
    /// Present when a module asked for [`ReadSpec::PlanSettings`].
    pub plan: Option<&'a PlanSettings>,
}

/// A refused write: the module that refused it and the API error code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reject {
    pub module: &'static str,
    pub code: &'static str,
    pub detail: Option<String>,
}

impl Reject {
    pub fn new(module: &'static str, code: &'static str) -> Reject {
        Reject {
            module,
            code,
            detail: None,
        }
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Reject {
        self.detail = Some(detail.into());
        self
    }
}

/// One `card_index` row.
#[derive(Debug, Clone, PartialEq)]
pub struct IndexRow {
    pub path: String,
    pub value: Value,
}

/// A card as read views show it.
#[derive(Debug, Clone, Copy)]
pub struct ReadView<'a> {
    pub card: &'a Card,
}

/// Module and type names: `[a-z][a-z0-9_]*`.
fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}
