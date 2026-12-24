//! Store traits and types.

use serde_json::Value;
use std::collections::BTreeMap;
use std::future::Future;

macro_rules! q {
    ($name:literal) => {
        sqlx::query(include_str!(concat!(
            "../../../../queries/sqlite/",
            $name,
            ".sql"
        )))
    };
}

pub mod index;
pub mod sqlite;
mod sqlite_write;
pub mod write;

pub use index::{IndexRow, index_rows};
pub use sqlite::{SqliteRead, SqliteStore};
pub use sqlite_write::constraint_of;
pub use write::*;

/// How long the server, and the benchmark that stands in for it, wait for the database
/// lock.
pub const BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// The stored columns of a card plus the derived ones.
#[derive(Clone, Debug, PartialEq)]
pub struct CardHead {
    /// Card id.
    pub id: i64,
    /// Card code, unique in its project.
    pub code: String,
    /// Title.
    pub title: String,
    /// Version of the title.
    pub title_v: i64,
    /// All fields, grouped by schema.
    pub fields: Value,
    /// Derived: project.
    pub project_id: i64,
    /// Derived: plan.
    pub plan_id: i64,
    /// Derived: type name.
    pub type_name: String,
    /// Derived: workflow state.
    pub state: String,
    /// Class of the state in the card's workflow; `None` when the state is not in it.
    pub class: Option<String>,
    /// Whether the card's workflow records a decision when it is done.
    pub decides: bool,
    /// Derived: archived.
    pub archived: bool,
}

/// A link edge between two cards.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Edge {
    /// Source card id.
    pub from: i64,
    /// Target card id.
    pub to: i64,
    /// `start` or `finish`.
    pub kind: String,
}

/// A stored project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectRow {
    /// Project id.
    pub id: i64,
    /// Slug, unique.
    pub slug: String,
    /// Display name.
    pub name: String,
    /// Repository, `owner/name`.
    pub repo: Option<String>,
    /// Creation time.
    pub created_at: String,
}

/// Workflow names by card type; [`DEFAULT`] names the one of every other type.
pub type WorkflowNames = BTreeMap<String, String>;

/// The key of [`WorkflowNames`] for the types with no key of their own.
pub const DEFAULT: &str = "default";

/// A stored plan with the slug of its project and the names of its workflows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanRow {
    /// Plan id.
    pub id: i64,
    /// Project slug.
    pub project: String,
    /// Plan slug, unique in its project.
    pub slug: String,
    /// Title.
    pub title: String,
    /// The workflow of each type, [`DEFAULT`] always included.
    pub workflows: WorkflowNames,
    /// `active` or `archived`.
    pub status: String,
    /// Version of the plan's settings.
    pub version: i64,
    /// Creation time.
    pub created_at: String,
    /// Last change to the plan's settings.
    pub updated_at: String,
}

/// A plan with everything a plan read shows besides its cards.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanDetail {
    /// The plan.
    pub row: PlanRow,
    /// Id of its project.
    pub project_id: i64,
    /// Kicker line.
    pub kicker: Option<String>,
    /// Lede (markdown).
    pub lede: Option<String>,
    /// Revision label.
    pub revision: Option<String>,
    /// Board heading of the lanes.
    pub lane_label: String,
    /// Shared opening text for types that use `preamble`.
    pub preamble: Option<String>,
    /// Shared opening text for types that use `op_preamble`.
    pub op_preamble: Option<String>,
    /// Lanes in board order.
    pub lanes: Vec<Section>,
    /// Phases in board order.
    pub phases: Vec<Section>,
    /// Header links as `(label, url)`, in order.
    pub links: Vec<(String, String)>,
    /// Milestones in the order they were added.
    pub milestones: Vec<MilestoneRow>,
    /// Decisions that are not superseded, in order.
    pub decisions: Vec<DecisionRow>,
}

/// A lane or phase of a plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    /// Key, unique in the plan.
    pub key: String,
    /// Title.
    pub title: String,
    /// Note.
    pub note: Option<String>,
}

/// A milestone of a plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MilestoneRow {
    /// Code, unique in the plan.
    pub code: String,
    /// Title.
    pub title: String,
    /// Body.
    pub body: Option<String>,
    /// Lane key.
    pub lane: Option<String>,
    /// Ids of the cards it waits on, ascending.
    pub deps: Vec<i64>,
}

/// A decision of a plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecisionRow {
    /// Title.
    pub title: String,
    /// Body.
    pub body: String,
    /// When it was decided.
    pub decided_at: Option<String>,
    /// Free text reference, for decisions without a source card.
    pub reference: Option<String>,
    /// Id of the card it came from.
    pub card: Option<i64>,
    /// Whether its source card was reopened (the decision is not valid meanwhile).
    pub reopened: bool,
}

/// A decision of a plan as its decision listing shows it, superseded ones included.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanDecision {
    /// Row id.
    pub id: i64,
    /// Number in the plan, from 1.
    pub ord: i64,
    /// Title.
    pub title: String,
    /// Body.
    pub body: String,
    /// When it was decided.
    pub decided_at: Option<String>,
    /// Free text reference.
    pub reference: Option<String>,
    /// Id of the card it came from; `None` for a decision added on its own.
    pub card: Option<i64>,
    /// Whether its source card was reopened.
    pub reopened: bool,
    /// The id of the decision that supersedes it.
    pub superseded_by: Option<i64>,
    /// The source card's code and plan, when the card is in the plan's project.
    pub card_head: Option<(String, i64)>,
}

/// A card a plan row names: its id, and its code and plan when it is a card of the
/// plan's project.
pub type CardRow = (i64, Option<(String, i64)>);

/// A milestone of a plan as its milestone listing shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanMilestone {
    /// Row id.
    pub id: i64,
    /// Code, unique in the plan.
    pub code: String,
    /// Title.
    pub title: String,
    /// Description.
    pub body: Option<String>,
    /// Lane key.
    pub lane: Option<String>,
    /// The cards it waits on, by card id.
    pub deps: Vec<CardRow>,
}

/// A finding (test result) of a plan as its finding listing shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanFinding {
    /// Row id.
    pub id: i64,
    /// Number in the plan, from 1.
    pub ord: i64,
    /// What was tested.
    pub item: String,
    /// `pass`, `fail` or `new`.
    pub result: String,
    /// What the owner wrote about it.
    pub said: Option<String>,
    /// The card it belongs to.
    pub card: Option<CardRow>,
}

/// A named group of cards, such as a cycle, shared by the projects it is open to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardGroup {
    /// Row id.
    pub id: i64,
    /// What kind of group it is, such as `cycle`; the core gives it no meaning.
    pub dimension: String,
    /// Key, unique in the dimension.
    pub key: String,
    /// Title.
    pub title: String,
    /// Description.
    pub body: Option<String>,
    /// Place among the groups of its dimension.
    pub ord: i64,
    /// First day, as `YYYY-MM-DD`.
    pub starts_on: Option<String>,
    /// Last day, as `YYYY-MM-DD`.
    pub ends_on: Option<String>,
    /// When it was closed; `None` while it is open.
    pub closed_at: Option<String>,
    /// Version, raised by every edit that changes it.
    pub version: i64,
    /// The projects it is open to, `(id, slug)` by slug.
    pub projects: Vec<(i64, String)>,
}

/// An event as a single card read lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardEvent {
    /// Event id; ids grow in commit order.
    pub id: i64,
    /// Event kind, such as `status`.
    pub kind: String,
    /// When it was written.
    pub created_at: String,
    /// Who wrote it.
    pub actor: String,
    /// The channel it came through, such as `api`.
    pub via: String,
    /// State before a status change.
    pub from_state: Option<String>,
    /// State after a status change.
    pub to_state: Option<String>,
    /// The write's note.
    pub note: Option<String>,
    /// The PR number the write set.
    pub pr: Option<i64>,
    /// The operation its payload names, such as `archive`.
    pub op: Option<String>,
}

/// An event as the overview lists it, with the slugs and card it belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecentEvent {
    /// Event id; ids grow in commit order.
    pub id: i64,
    /// Event kind, such as `status`.
    pub kind: String,
    /// When it was written.
    pub created_at: String,
    /// Who wrote it.
    pub actor: String,
    /// The channel it came through, such as `api`.
    pub via: String,
    /// Project slug, when the event belongs to a project.
    pub project: Option<String>,
    /// Plan slug, when the event belongs to a plan.
    pub plan: Option<String>,
    /// Card code, when the event belongs to a card.
    pub code: Option<String>,
    /// Card title.
    pub title: Option<String>,
    /// State before a status change.
    pub from_state: Option<String>,
    /// State after a status change.
    pub to_state: Option<String>,
    /// The write's note.
    pub note: Option<String>,
}

/// An inbox item not handled yet, with its card and the event it came with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InboxRow {
    /// Item id.
    pub id: i64,
    /// `todo` or `ask`.
    pub kind: String,
    /// Text.
    pub text: String,
    /// Creation time.
    pub created_at: String,
    /// Card code.
    pub code: String,
    /// Card title.
    pub title: String,
    /// Project slug.
    pub project: String,
    /// Plan slug.
    pub plan: String,
    /// The card's pull request, when it holds a whole number.
    pub pr: Option<i64>,
    /// The note of the write that added the item.
    pub note: Option<String>,
}

/// A reserved number with its card, as listings show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReservationRow {
    /// Namespace.
    pub namespace: String,
    /// The number as written.
    pub value: String,
    /// Project slug of its card.
    pub project: String,
    /// Plan slug of its card.
    pub plan: String,
    /// Card code.
    pub code: String,
    /// When it was reserved.
    pub reserved_at: String,
    /// When it was released; `None` while live.
    pub released_at: Option<String>,
}

/// The schema definitions of a project, read together.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectSchemas {
    /// Every plan of the project as `(id, slug)`.
    pub plans: Vec<(i64, String)>,
    /// Every stored definition, project layer first.
    pub rows: Vec<SchemaRow>,
}

/// Failures that are not answers to the request.
#[derive(Debug)]
pub enum StoreError {
    /// 503: no pooled connection was ready within the pool's acquire timeout, the store's
    /// write turn did not come within the busy timeout, or SQLite's write lock (held by
    /// another process) did not come free within the busy timeout. The two busy-timeout
    /// waits are separate and follow the pool's acquire wait.
    Busy,
    /// 500: anything else.
    Internal(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy => f.write_str("busy"),
            Self::Internal(m) => write!(f, "internal: {m}"),
        }
    }
}

impl std::error::Error for StoreError {}

/// Opens the read transaction of one request.
pub trait Reads: Send + Sync {
    /// The reads of one request.
    type Read: ReadStore;
    /// Starts a read: every query on it sees the same state of the store, the one its
    /// first query found, whatever commits meanwhile. A request opens one and runs all its
    /// reads on it.
    fn read(&self) -> impl Future<Output = Result<Self::Read, StoreError>> + Send;
}

/// The reads of one request (listings, boards, filters and prime), all in one read
/// transaction, opened with [`Reads::read`].
pub trait ReadStore: Send + Sync {
    /// Every project, by slug.
    fn projects(&self) -> impl Future<Output = Result<Vec<ProjectRow>, StoreError>> + Send;
    /// The plans of the project `project`, or of every project, by project and plan slug.
    fn plans(
        &self,
        project: Option<&str>,
    ) -> impl Future<Output = Result<Vec<PlanRow>, StoreError>> + Send;
    /// The plans and schema definitions of the project `project`, in one read; `None`
    /// when it does not exist.
    fn schemas(
        &self,
        project: &str,
    ) -> impl Future<Output = Result<Option<ProjectSchemas>, StoreError>> + Send;
    /// A card by project slug and code.
    fn card(
        &self,
        project: &str,
        code: &str,
    ) -> impl Future<Output = Result<Option<CardHead>, StoreError>> + Send;
    /// The cards of the plan `plan`, by id, in the state `state` and of the type `type_name`
    /// when given, that have every `(path, value)` row of `index` in the derived index.
    fn plan_cards(
        &self,
        plan: i64,
        state: Option<&str>,
        type_name: Option<&str>,
        index: &[(String, String)],
    ) -> impl Future<Output = Result<Vec<CardHead>, StoreError>> + Send;
    /// The cards of the project `project` with these ids, by id; ids with no card in it
    /// are left out.
    fn cards_by_ids(
        &self,
        project: i64,
        ids: &[i64],
    ) -> impl Future<Output = Result<Vec<CardHead>, StoreError>> + Send;
    /// Whether the card `card` has a decision that is neither superseded nor reopened.
    fn valid_decision(&self, card: i64) -> impl Future<Output = Result<bool, StoreError>> + Send;
    /// Link edges reachable from `from`, within its project.
    fn reachable(&self, from: i64) -> impl Future<Output = Result<Vec<Edge>, StoreError>> + Send;
    /// Link edges into `to` from cards of its project, by source id and kind.
    fn incoming(&self, to: i64) -> impl Future<Output = Result<Vec<Edge>, StoreError>> + Send;
    /// Every token with its bindings, by id. Hashes are never read back.
    fn tokens(&self) -> impl Future<Output = Result<Vec<TokenRow>, StoreError>> + Send;
    /// The token whose secret hashes to `hash`.
    fn token_by_hash(
        &self,
        hash: &[u8],
    ) -> impl Future<Output = Result<Option<TokenRow>, StoreError>> + Send;
    /// The card's rows in the derived index, sorted.
    fn index_of(
        &self,
        card_id: i64,
    ) -> impl Future<Output = Result<Vec<IndexRow>, StoreError>> + Send;
    /// The workflows of the plan `plan`.
    fn workflows(
        &self,
        plan: i64,
    ) -> impl Future<Output = Result<PlanWorkflowRows, StoreError>> + Send;
    /// The workflows the project `project` defines, by name.
    fn project_workflows(
        &self,
        project: i64,
    ) -> impl Future<Output = Result<Vec<WorkflowRows>, StoreError>> + Send;
    /// The plan's two shared opening texts, `(preamble, op_preamble)`.
    fn preambles(
        &self,
        plan: i64,
    ) -> impl Future<Output = Result<(Option<String>, Option<String>), StoreError>> + Send;
    /// The plan's valid decisions (neither superseded nor reopened) as `(title, body)`,
    /// in order.
    fn decisions(
        &self,
        plan: i64,
    ) -> impl Future<Output = Result<Vec<(String, String)>, StoreError>> + Send;
    /// The plan `plan` with its lanes, phases, links, milestones and decisions; `None`
    /// when there is no such plan.
    fn plan_detail(
        &self,
        plan: i64,
    ) -> impl Future<Output = Result<Option<PlanDetail>, StoreError>> + Send;
    /// Every decision of the plan `plan`, superseded ones included, by number.
    fn plan_decisions(
        &self,
        plan: i64,
    ) -> impl Future<Output = Result<Vec<PlanDecision>, StoreError>> + Send;
    /// Every milestone of the plan `plan`, in the order they were added.
    fn plan_milestones(
        &self,
        plan: i64,
    ) -> impl Future<Output = Result<Vec<PlanMilestone>, StoreError>> + Send;
    /// Every finding of the plan `plan`, by number.
    fn plan_findings(
        &self,
        plan: i64,
    ) -> impl Future<Output = Result<Vec<PlanFinding>, StoreError>> + Send;
    /// Every group with the projects it is open to, by dimension, order and id.
    fn groups(&self) -> impl Future<Output = Result<Vec<CardGroup>, StoreError>> + Send;
    /// The lane keys of the plan `plan`, in board order.
    fn lanes(&self, plan: i64) -> impl Future<Output = Result<Vec<String>, StoreError>> + Send;
    /// Every inbox item not handled yet in an active plan: newest write first, and the
    /// items of one write in their order.
    fn inbox(&self) -> impl Future<Output = Result<Vec<InboxRow>, StoreError>> + Send;
    /// The latest `limit` events of every project, newest first.
    fn recent_events(
        &self,
        limit: i64,
    ) -> impl Future<Output = Result<Vec<RecentEvent>, StoreError>> + Send;
    /// The latest `limit` events of the card `card`, newest first.
    fn card_events(
        &self,
        card: i64,
        limit: i64,
    ) -> impl Future<Output = Result<Vec<CardEvent>, StoreError>> + Send;
    /// The card's reservations that are not released, as `(namespace, value)`, by
    /// namespace and then in the order they were reserved.
    fn reserved(
        &self,
        card: i64,
    ) -> impl Future<Output = Result<Vec<(String, String)>, StoreError>> + Send;
    /// Every reserved number, released ones included, by namespace, then by when they
    /// were reserved and by number; only those of `namespace` and of the card `(project
    /// slug, code)` when given.
    fn reservations(
        &self,
        namespace: Option<&str>,
        card: Option<(&str, &str)>,
    ) -> impl Future<Output = Result<Vec<ReservationRow>, StoreError>> + Send;
}

/// Server-side maintenance.
pub trait AdminStore: Send + Sync {
    /// Applies pending migrations. Returns whether an index rebuild is pending.
    fn migrate(&self) -> impl Future<Output = Result<bool, StoreError>> + Send;
    /// Creates an owner token from the hash of its secret and returns its id.
    fn bootstrap_token(
        &self,
        actor: &str,
        hash: &[u8],
    ) -> impl Future<Output = Result<i64, StoreError>> + Send;
    /// Rebuilds the derived index of every card from its fields, in one transaction, and
    /// clears the pending-rebuild mark. `indexed` gives a card's x-indexed paths and
    /// those of the plugins its type lists.
    fn rebuild_index(
        &self,
        indexed: &(dyn Fn(&CardHead) -> Vec<String> + Sync),
    ) -> impl Future<Output = Result<(), StoreError>> + Send;
}
