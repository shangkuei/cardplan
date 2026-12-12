//! Store traits and types.

use serde_json::Value;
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
    /// Class of the state in the plan's workflow; `None` when the state is not in it.
    pub class: Option<String>,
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

/// A stored plan with the slug of its project and the name of its workflow.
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
    /// Workflow name.
    pub workflow: String,
    /// `active` or `archived`.
    pub status: String,
    /// Version of the plan's settings.
    pub version: i64,
    /// Creation time.
    pub created_at: String,
    /// Last change to the plan's settings.
    pub updated_at: String,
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
    /// 503: the write lock did not come free within the busy timeout, or no pooled connection
    /// was ready within the pool's acquire timeout.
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
    /// The workflow of the plan `plan`.
    fn workflow(&self, plan: i64) -> impl Future<Output = Result<WorkflowRows, StoreError>> + Send;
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
    /// The lane keys of the plan `plan`, in board order.
    fn lanes(&self, plan: i64) -> impl Future<Output = Result<Vec<String>, StoreError>> + Send;
    /// Every inbox item not handled yet in an active plan: newest write first, and the
    /// items of one write in their order.
    fn inbox(&self) -> impl Future<Output = Result<Vec<InboxRow>, StoreError>> + Send;
    /// The card's reservations that are not released, as `(namespace, value)`, by
    /// namespace and then in the order they were reserved.
    fn reserved(
        &self,
        card: i64,
    ) -> impl Future<Output = Result<Vec<(String, String)>, StoreError>> + Send;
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
    /// clears the pending-rebuild mark. `indexed` gives a card's x-indexed paths.
    fn rebuild_index(
        &self,
        indexed: &(dyn Fn(&CardHead) -> Vec<String> + Sync),
    ) -> impl Future<Output = Result<(), StoreError>> + Send;
}
