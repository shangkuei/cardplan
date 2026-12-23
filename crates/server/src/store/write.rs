//! Write path types and the write store trait.

use super::{
    CardGroup, CardHead, Edge, PlanDecision, PlanDetail, PlanFinding, PlanMilestone, Section,
    StoreError, WorkflowNames,
};
use serde_json::Value;
use std::fmt;
use std::future::Future;

/// Who sends a write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    /// The token the request carried; `None` for web writes.
    pub token_id: Option<i64>,
    /// The channel: `cli`, `web`, `api`, `mcp`, `github` or `import`.
    pub via: String,
    /// Display name recorded on events.
    pub actor: String,
}

/// What a write targets, as named by its route.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Route {
    /// Project slug; `None` for global writes such as token management.
    pub project: Option<String>,
    /// Card code inside the project, for single-card writes.
    pub card: Option<String>,
    /// Plan slug inside the project, for writes into a plan such as adding a card.
    pub plan: Option<String>,
    /// Inbox item, for settling it; the write's project is the item's card's. Only
    /// owners and web writes reach items.
    pub inbox: Option<i64>,
    /// Reserved number, for releasing it; the write's project is its card's. Only owners
    /// and web writes reach numbers.
    pub reservation: Option<NumberKey>,
}

/// A reserved number as routes name it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NumberKey {
    /// Namespace, as stored.
    pub namespace: String,
    /// The number's comparison key, from `cardplan_core::reservation::normalize_key`.
    pub key: String,
}

/// A write as the store receives it: route and raw body, decoded by the logic only when
/// no receipt matches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WriteRequest {
    /// Client-chosen id (the Idempotency-Key header).
    pub write_id: String,
    /// The authenticated caller.
    pub identity: Identity,
    /// The route target.
    pub route: Route,
    /// SHA-256 of method, path with query and raw body.
    pub request_hash: Vec<u8>,
    /// The raw body.
    pub body: Vec<u8>,
}

/// The channel of an import's writes: the store keeps the audit pairs and event times
/// such a write carries, where any other write gets the write's own.
pub const IMPORT_VIA: &str = "import";

/// How far the caller reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// An owner token.
    Owner,
    /// A session token bound to projects or plans.
    Session,
    /// A web write (no token, owner identity).
    Web,
}

/// The authorization result, read after the write lock was taken.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Auth {
    /// Caller scope.
    pub scope: Scope,
    /// The route's project, when it names one.
    pub project_id: Option<i64>,
    /// For a session token, the plans of that project it is bound to; `None` when it
    /// reaches the whole project (and for owners and web writes).
    pub plans: Option<Vec<i64>>,
    /// Server time of this write, UTC with milliseconds.
    pub now: String,
}

/// One stored schema definition.
#[derive(Clone, Debug, PartialEq)]
pub struct SchemaRow {
    /// Schema name (`type` holds the type settings).
    pub name: String,
    /// `None` at project level.
    pub plan_id: Option<i64>,
    /// The definition.
    pub body: Value,
    /// Its version.
    pub version: i64,
}

/// A workflow state as stored, in display order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateRow {
    /// State key.
    pub key: String,
    /// UI label.
    pub label: String,
    /// `open`, `active`, `done` or `parked`.
    pub class: String,
    /// Whether new cards start here.
    pub initial: bool,
    /// Its rules, a JSON list.
    pub rules: String,
}

/// A workflow transition as stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransitionRow {
    /// From state, or `*` for any other state.
    pub from: String,
    /// To state.
    pub to: String,
    /// Whether a session may take it.
    pub session_ok: bool,
    /// Whether the owner may take it without force.
    pub owner_ok: bool,
    /// Its rules, a JSON list.
    pub rules: String,
}

/// The workflows of a plan as stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanWorkflowRows {
    /// The workflow of every type not in `types`.
    pub default: WorkflowRows,
    /// The types with a workflow of their own.
    pub types: Vec<(String, WorkflowRows)>,
}

/// A workflow as stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowRows {
    /// Workflow name, as clients give it.
    pub name: String,
    /// Its version; a built-in stays at 1.
    pub version: i64,
    /// States in display order.
    pub states: Vec<StateRow>,
    /// Transitions.
    pub transitions: Vec<TransitionRow>,
}

/// The route's inbox item, read after the write lock was taken.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InboxItem {
    /// Item id.
    pub id: i64,
    /// Its card.
    pub card_id: i64,
    /// The card's plan.
    pub plan_id: i64,
    /// When it was handled; `None` while open.
    pub handled_at: Option<String>,
}

/// The route's reserved number, read after the write lock was taken.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NumberItem {
    /// Namespace.
    pub namespace: String,
    /// The number as written.
    pub value: String,
    /// Its comparison key.
    pub key: String,
    /// The card it was reserved for.
    pub card_id: i64,
    /// That card's code.
    pub code: String,
    /// That card's plan.
    pub plan_id: i64,
    /// That card's project slug.
    pub project: String,
    /// When it was reserved.
    pub reserved_at: String,
    /// When it was released; `None` while live.
    pub released_at: Option<String>,
}

/// What the store reads before asking the logic for its read plan.
#[derive(Clone, Debug, PartialEq)]
pub struct Base {
    /// Authorization result.
    pub auth: Auth,
    /// The route's card, for single-card writes.
    pub card: Option<CardHead>,
    /// The route's plan id, for writes into a plan.
    pub plan: Option<i64>,
    /// Whether the route card's plan (or the route's plan, or the plan of the card of the
    /// route's inbox item or reserved number) is archived. Read after the receipt, so
    /// replays still answer; the logic refuses after its own scope checks.
    pub plan_archived: bool,
    /// Schema rows of the project and of the route card's plan (or the route's plan).
    pub schemas: Vec<SchemaRow>,
    /// The route's inbox item.
    pub inbox: Option<InboxItem>,
    /// The route's reserved number.
    pub reservation: Option<NumberItem>,
}

/// Extra reads the logic asks for. The store limits cards, reachable edges and plans to
/// the route's project; tokens and targets are read in any project. A session's plan
/// scope ([`Auth::plans`]) is the logic's to apply.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReadPlan {
    /// Card heads to load; ids that do not exist in the route's project are left out.
    pub cards: Vec<i64>,
    /// Card heads to load by code; codes that name no card of the route's project are
    /// left out.
    pub codes: Vec<String>,
    /// Whether to load the reachable link subgraph of the cards of [`ReadPlan::codes`]
    /// too, as for [`ReadPlan::reachable_from`], and the heads of the cards on it.
    pub codes_reachable: bool,
    /// Whether to check if the route card ever recorded a decision.
    pub decision_history: bool,
    /// Whether to load [`Snapshot::plan_history`] for the route's plan.
    pub plan_history: bool,
    /// Whether to load [`Snapshot::plan_reserved`] for the route's plan.
    pub plan_reserved: bool,
    /// Whether to load [`Snapshot::plan_recorded`] for the route's plan.
    pub plan_recorded: bool,
    /// Whether to load [`Snapshot::archived_plans`] for the route's project.
    pub archived_plans: bool,
    /// Reserved numbers whose holders to load into [`Snapshot::numbers`], in any project.
    pub numbers: Vec<NumberKey>,
    /// A card code of the route's project whose head to load, with the stored merges
    /// followed from it into [`Snapshot::merge_chain`].
    pub merge_code: Option<String>,
    /// Card references to follow into [`Snapshot::ref_chains`]: an index path that holds
    /// one card reference per card, and the first card, if there is one.
    pub ref_chains: Vec<(String, Option<RefStart>)>,
    /// Card references to follow back into [`Snapshot::referrers`]: an index path and the
    /// card its values name, or `None` for a new card.
    pub referrers: Vec<(String, Option<i64>)>,
    /// Cards whose reachable link subgraph to load; ids outside the route's project are
    /// left out.
    pub reachable_from: Vec<i64>,
    /// Cards whose incoming start and finish edges to load, with the heads of their
    /// sources; ids outside the route's project are left out.
    pub incoming: Vec<i64>,
    /// Plans of the route's project whose schema rows to load as well.
    pub plans: Vec<i64>,
    /// Whether to load the schema rows of the plans of every loaded card too.
    pub card_plans: bool,
    /// Whether to load the workflows of the route card's plan (or the route's plan).
    pub workflows: bool,
    /// Whether to load the workflows the route's project defines.
    pub project_workflows: bool,
    /// Cards of the route's project to place in [`Snapshot::placed_cards`].
    pub placed_cards: Option<PlacedCards>,
    /// Whether to load the lanes and phases of the route card's plan (or the route's plan).
    pub plan_settings: bool,
    /// Whether to check which loaded cards hold a valid decision.
    pub decisions: bool,
    /// Whether to load every decision of the route card's plan (or the route's plan) into
    /// [`Snapshot::plan_decisions`], the id the next inserted decision gets, and, for a
    /// route that names a plan, that plan with its settings into [`Snapshot::plan`].
    pub plan_decisions: bool,
    /// As [`ReadPlan::plan_decisions`], for the plan's milestones.
    pub plan_milestones: bool,
    /// As [`ReadPlan::plan_decisions`], for the plan's findings.
    pub plan_findings: bool,
    /// Whether to load the route's plan with its settings into [`Snapshot::plan`], and
    /// what its cards and milestones use into [`Snapshot::plan_use`]. Only this flag
    /// fills [`Snapshot::plan_use`]; [`ReadPlan::plan_decisions`],
    /// [`ReadPlan::plan_milestones`] and [`ReadPlan::plan_findings`] fill the plan alone.
    pub plan_edit: bool,
    /// Whether to load every group and the id the next inserted group gets.
    pub groups: bool,
    /// Tokens to load, in any project; unknown ids are left out.
    pub tokens: Vec<i64>,
    /// Project and plan slugs to resolve to ids, in any project.
    pub targets: Vec<Target>,
    /// Whether to read the id the next inserted token gets.
    pub next_token_id: bool,
    /// Whether to read the id the next inserted project gets.
    pub next_project_id: bool,
    /// Whether to load every plan of the route's project with its slug, and every schema
    /// row of the project, into [`Snapshot::plans`] and [`Snapshot::schemas`].
    pub project_plans: bool,
    /// Whether to load every card of the route's project, archived ones included.
    pub project_cards: bool,
    /// Whether to read the id the next inserted plan gets.
    pub next_plan_id: bool,
    /// Whether to read the id the next inserted card gets.
    pub next_card_id: bool,
    /// Whether to read the id the next inserted decision gets, without the route plan's
    /// decisions (as [`ReadPlan::plan_decisions`] reads them).
    pub next_decision_id: bool,
}

/// Which cards to place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlacedCards {
    /// Those of the route's plan.
    Plan,
    /// Those that follow the project's workflow of this name.
    Workflow(String),
}

/// Where a card stands in its workflow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlacedCard {
    /// Card id.
    pub id: i64,
    /// Its plan.
    pub plan_id: i64,
    /// Its type.
    pub type_name: String,
    /// Its state.
    pub state: String,
    /// The version of its `workflow` fields.
    pub version: i64,
}

/// The first card of a followed reference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefStart {
    /// A card id.
    Id(i64),
    /// The card that this stored card names in the index, by id.
    NamedBy(i64),
    /// A card code of the route's project.
    Code(String),
}

/// A token binding as clients name it: `project/*` or `project/plan`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Target {
    /// Project slug.
    pub project: String,
    /// Plan slug; `None` for the whole project.
    pub plan: Option<String>,
}

impl std::fmt::Display for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}/{}",
            self.project,
            self.plan.as_deref().unwrap_or("*")
        )
    }
}

/// A [`Target`] with the ids it resolved to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    /// What was asked for.
    pub target: Target,
    /// The project, when it exists.
    pub project_id: Option<i64>,
    /// The plan, when one was named and it exists in that project.
    pub plan_id: Option<i64>,
}

/// A stored token, without its hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenRow {
    /// Token id.
    pub id: i64,
    /// Display name recorded on events.
    pub actor: String,
    /// `owner` or `session`.
    pub scope: String,
    /// Expiry, UTC with milliseconds.
    pub expires_at: Option<String>,
    /// Revocation time.
    pub revoked_at: Option<String>,
    /// Creation time.
    pub created_at: String,
    /// Bindings, sorted.
    pub targets: Vec<Target>,
    /// Usable: not revoked, not expired, and bound to something when a session token.
    /// Inside a write, as of [`Auth::now`].
    pub valid: bool,
    /// Past its expiry (a malformed expiry counts as past). Inside a write, as of
    /// [`Auth::now`].
    pub expired: bool,
}

/// Everything the logic decides on.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    /// The base reads.
    pub base: Base,
    /// Card heads from the read plan.
    pub cards: Vec<CardHead>,
    /// Schema rows of the plans in the read plan. With [`ReadPlan::project_plans`] it holds
    /// every row of the project instead, project layer included, so a logic that asks for
    /// it reads these rows alone rather than chaining them after [`Base::schemas`].
    pub schemas: Vec<SchemaRow>,
    /// Edges reachable from the plan's start cards.
    pub edges: Vec<Edge>,
    /// When asked for, whether the route card ever recorded a decision.
    pub decision_history: bool,
    /// When asked for, the route plan's cards that have a status event or recorded a
    /// decision, by id. A change of workflow that moved a card (`state_map`) is no such
    /// event.
    pub plan_history: Vec<i64>,
    /// When asked for, the live reserved numbers `(card, namespace, value, key)` of the
    /// route plan's cards, in the order an export lists them.
    pub plan_reserved: Vec<(i64, String, String, String)>,
    /// When asked for, the route plan's cards that ever recorded a decision (in any
    /// plan), by id.
    pub plan_recorded: Vec<i64>,
    /// When asked for, the archived plans of the route's project, by id.
    pub archived_plans: Vec<i64>,
    /// The holders of [`ReadPlan::numbers`] that are taken, `(number, card, released)`.
    pub numbers: Vec<(NumberKey, i64, bool)>,
    /// Stored merges `(card, merged into)` followed from [`ReadPlan::merge_code`].
    pub merge_chain: Vec<(i64, i64)>,
    /// Whether the plan of the [`ReadPlan::merge_code`] card is archived.
    pub merge_plan_archived: bool,
    /// For each of [`ReadPlan::ref_chains`], its path and the ids of the cards reached in
    /// the route's project, first card first, up to the route's card or one already
    /// reached. Their heads are in [`Snapshot::cards`].
    pub ref_chains: Vec<(String, Vec<i64>)>,
    /// For each of [`ReadPlan::referrers`], its path and the ids of the cards of the
    /// project that name the card, archived and merged ones included. Their heads are in
    /// [`Snapshot::cards`].
    pub referrers: Vec<(String, Vec<i64>)>,
    /// Edges into the cards of [`ReadPlan::incoming`].
    pub incoming: Vec<Edge>,
    /// The workflows of the route card's plan (or the route's plan), when asked for.
    pub workflows: Option<PlanWorkflowRows>,
    /// The workflows the route's project defines, by name, when asked for.
    pub project_workflows: Vec<WorkflowRows>,
    /// The cards of [`ReadPlan::placed_cards`] by id, archived ones and those of archived
    /// plans included.
    pub placed_cards: Vec<PlacedCard>,
    /// The lane keys of the route card's plan (or the route's plan) in display order,
    /// when asked for.
    pub lanes: Vec<String>,
    /// The phase keys, as for [`Snapshot::lanes`].
    pub phases: Vec<String>,
    /// When asked for, the loaded cards (base and planned) that hold a decision that is
    /// neither superseded nor reopened, sorted.
    pub decided: Vec<i64>,
    /// Tokens from the read plan.
    pub tokens: Vec<TokenRow>,
    /// Targets from the read plan, in its order.
    pub targets: Vec<Resolved>,
    /// The id the next inserted token gets, when asked for.
    pub next_token_id: Option<i64>,
    /// The id the next inserted project gets, when asked for.
    pub next_project_id: Option<i64>,
    /// Every plan of the route's project as `(id, slug)`, when asked for.
    pub plans: Vec<(i64, String)>,
    /// The id the next inserted plan gets, when asked for.
    pub next_plan_id: Option<i64>,
    /// The id the next inserted card gets, when asked for.
    pub next_card_id: Option<i64>,
    /// The route's plan with its settings, when asked for.
    pub plan: Option<PlanDetail>,
    /// What the route plan's cards and milestones use, when asked for.
    pub plan_use: PlanUse,
    /// Every decision of the route card's plan (or the route's plan), superseded ones
    /// included, by number, when asked for.
    pub plan_decisions: Option<Vec<PlanDecision>>,
    /// The id the next inserted decision gets, when the plan's decisions were asked for.
    pub next_decision_id: Option<i64>,
    /// Every milestone of the route's plan, when asked for.
    pub plan_milestones: Vec<PlanMilestone>,
    /// The id the next inserted milestone gets, when the milestones were asked for.
    pub next_milestone_id: Option<i64>,
    /// Every finding of the route's plan, when asked for.
    pub plan_findings: Vec<PlanFinding>,
    /// The id the next inserted finding gets, when the findings were asked for.
    pub next_finding_id: Option<i64>,
    /// Every group with the projects it is open to, by dimension, order and id, when
    /// asked for.
    pub groups: Vec<CardGroup>,
    /// The id the next inserted group gets, when the groups were asked for.
    pub next_group_id: Option<i64>,
}

/// What a plan's cards (archived and merged included) and milestones use.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlanUse {
    /// The type and state of its cards, each pair once.
    pub states: Vec<(String, String)>,
    /// Lane keys named by a card's `plan.lane` or a milestone's lane, sorted.
    pub lanes: Vec<String>,
    /// Phase keys named by a card's `plan.phase`, sorted.
    pub phases: Vec<String>,
}

/// A plan's settings as an edit leaves them. Lists that are `None` stay as stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanSettings {
    /// Title.
    pub title: String,
    /// Kicker line.
    pub kicker: Option<String>,
    /// Lede.
    pub lede: Option<String>,
    /// Revision label.
    pub revision: Option<String>,
    /// Names of stored workflows by type.
    pub workflows: WorkflowNames,
    /// Board heading of the lanes.
    pub lane_label: String,
    /// Shared opening text for types that use `preamble`.
    pub preamble: Option<String>,
    /// Shared opening text for types that use `op_preamble`.
    pub op_preamble: Option<String>,
    /// Every lane in board order.
    pub lanes: Option<Vec<Section>>,
    /// Every phase in board order.
    pub phases: Option<Vec<Section>>,
    /// Every header link as `(label, url)`, in order.
    pub links: Option<Vec<(String, String)>>,
}

/// A card named by a change: stored, or inserted earlier in the same write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardRef {
    /// An existing card id.
    Id(i64),
    /// The n-th card inserted by this write, from 0.
    New(usize),
}

/// One business change, written as SQL by the store.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// Insert a card. `indexed` lists the indexed data and plugin field paths of its type. The
    /// store fills `audit` (imports keep the times and authors they carry). The card must
    /// belong to the route's project.
    InsertCard {
        /// Id, from [`Snapshot::next_card_id`], for an import that links its new cards
        /// to each other; `None` lets the store pick one.
        id: Option<i64>,
        /// Code.
        code: String,
        /// Title.
        title: String,
        /// All fields.
        fields: Value,
        /// Indexed data and plugin field paths.
        indexed: Vec<String>,
    },
    /// Replace a card's fields, and its title when given (with the new title version).
    /// The store fills `audit.updated_*` as for inserts (an import keeps carried values
    /// that differ from the stored ones) and keeps the stored `audit.created_*`.
    UpdateCard {
        /// Card id.
        id: i64,
        /// New title and title version.
        title: Option<(String, i64)>,
        /// All fields.
        fields: Value,
        /// Indexed data and plugin field paths.
        indexed: Vec<String>,
    },
    /// Append an event.
    Event(EventRow),
    /// Insert a project. Only owners and web writes may add projects; events of this
    /// write may name it.
    InsertProject {
        /// Id, from [`Snapshot::next_project_id`].
        id: i64,
        /// Slug, unique.
        slug: String,
        /// Display name.
        name: String,
        /// Repository, `owner/name`.
        repo: Option<String>,
    },
    /// Write one schema definition of the route's project: insert it at version 1, or
    /// replace the stored one whose version is one less.
    PutSchema {
        /// Plan layer; `None` for the project layer.
        plan_id: Option<i64>,
        /// Schema name.
        name: String,
        /// The definition.
        body: Value,
        /// Its new version.
        version: i64,
    },
    /// Rewrite the derived index rows of these cards from their stored fields, with these
    /// indexed data and plugin field paths.
    Reindex {
        /// Card ids.
        ids: Vec<i64>,
        /// Indexed data and plugin field paths.
        indexed: Vec<String>,
    },
    /// Adds a workflow to the route's project (owner only).
    InsertWorkflow(WorkflowRows),
    /// Replaces the states and transitions of the route project's workflow of this name,
    /// whose stored version is one less (owner only).
    EditWorkflow(WorkflowRows),
    /// Puts cards of the route's project in a state and raises their `workflow` version by
    /// one (owner only). Of their other fields only `audit` changes, as for any write.
    MoveCards {
        /// Card ids, each once.
        ids: Vec<i64>,
        /// The state.
        state: String,
    },
    /// Insert a plan into the route's project. Only owners and web writes may add plans.
    InsertPlan {
        /// Id, from [`Snapshot::next_plan_id`].
        id: i64,
        /// Slug, unique in the project.
        slug: String,
        /// Title.
        title: String,
        /// Names of stored workflows by type.
        workflows: WorkflowNames,
    },
    /// Rewrite the settings of the route project's plan `id` and raise its version by
    /// one. Owners only. Lanes and phases not in a given list are deleted, the rest are
    /// written in the list's order.
    EditPlan {
        /// Plan id.
        id: i64,
        /// The settings after the edit.
        settings: PlanSettings,
    },
    /// Insert a token. Only owners and web writes may manage tokens.
    InsertToken {
        /// Id, from [`Snapshot::next_token_id`].
        id: i64,
        /// Display name.
        actor: String,
        /// SHA-256 of the secret.
        hash: TokenHash,
        /// `owner` or `session`.
        scope: String,
        /// Expiry, UTC with milliseconds.
        expires_at: Option<String>,
    },
    /// Bind a token to a project, or to one of its plans.
    BindToken {
        /// Token id.
        token: i64,
        /// Project.
        project_id: i64,
        /// Plan; `None` for the whole project.
        plan_id: Option<i64>,
    },
    /// Revoke a token that is not revoked yet, at the write's server time.
    RevokeToken {
        /// Token id.
        id: i64,
    },
    /// Record a decision for a card: the next order in its plan, decided at the write's
    /// time; it supersedes the card's current decision and bumps the plan's version.
    RecordDecision {
        /// Card.
        card: i64,
        /// Title.
        title: String,
        /// Body.
        body: String,
        /// The decision time an import carries (its status event's); any other write's
        /// decision takes the write's time.
        at: Option<String>,
    },
    /// Add a decision with no source card to the route's plan, decided at the write's
    /// time, and bump the plan's version. Owners only.
    AddDecision {
        /// Id, from [`Snapshot::next_decision_id`].
        id: i64,
        /// Plan id.
        plan_id: i64,
        /// Number in the plan, unique.
        ord: i64,
        /// Title.
        title: String,
        /// Body.
        body: String,
        /// Free text reference.
        reference: Option<String>,
        /// Id of a decision of the plan with no source card, not superseded yet, that the
        /// new one supersedes.
        supersedes: Option<i64>,
    },
    /// Point the decision `id` of the route's plan, with no source card and not
    /// superseded yet, at another decision `by` of the same plan whose successors do not
    /// lead back to `id`, and bump the plan's version. Owners only.
    LinkDecision {
        /// Id of the superseded decision.
        id: i64,
        /// Plan id.
        plan_id: i64,
        /// Id of the decision that supersedes it.
        by: i64,
    },
    /// Insert (with `insert`) or rewrite the milestone `id` of the route's plan, replace
    /// the cards it waits on when `deps` is given, and bump the plan's version. Owners
    /// only.
    PutMilestone {
        /// Whether the milestone is new.
        insert: bool,
        /// Id; a new one from [`Snapshot::next_milestone_id`].
        id: i64,
        /// Plan id.
        plan_id: i64,
        /// Code, unique in the plan.
        code: String,
        /// Title.
        title: String,
        /// Description.
        body: Option<String>,
        /// Lane key of the plan.
        lane: Option<String>,
        /// Cards of the project it waits on, each once; `None` keeps the stored ones.
        deps: Option<Vec<i64>>,
    },
    /// Insert (with `insert`) or rewrite the finding `id` of the route's plan and bump the
    /// plan's version. Owners only.
    PutFinding {
        /// Whether the finding is new.
        insert: bool,
        /// Id; a new one from [`Snapshot::next_finding_id`].
        id: i64,
        /// Plan id.
        plan_id: i64,
        /// Number in the plan, unique; kept on a rewrite.
        ord: i64,
        /// What was tested.
        item: String,
        /// `pass`, `fail` or `new`.
        result: String,
        /// What the owner wrote.
        said: Option<String>,
        /// A card of the project, or none. An insert always sets it; on a rewrite, `None`
        /// keeps the stored one untouched.
        card: Option<Option<i64>>,
    },
    /// Insert (with `insert`, at version 1) or rewrite a group, raising its version, and
    /// replace the projects it is open to when `projects` is set. A rewrite must name the
    /// stored dimension and key. Owners only.
    PutGroup {
        /// Whether the group is new.
        insert: bool,
        /// Whether to write the group's projects.
        projects: bool,
        /// The group as the write leaves it; a new one has its id from
        /// [`Snapshot::next_group_id`].
        group: CardGroup,
    },
    /// Mark a card's current decision as reopened and, when there was one, bump the
    /// plan's version.
    ReopenDecisions {
        /// Card.
        card: i64,
    },
    /// Mark an open inbox item of the route's project handled at the write's server time.
    /// An item already handled is an internal error: the logic answers those without a
    /// change.
    HandleInbox {
        /// Item id.
        id: i64,
    },
    /// Reserve a number for a card of the route's project at the write's server time.
    /// Owners only. A number whose key its namespace holds already, live or released, is
    /// the `reservation_taken` conflict.
    Reserve {
        /// Card.
        card: i64,
        /// Namespace.
        namespace: String,
        /// The number as written.
        value: String,
        /// Its comparison key.
        key: String,
    },
    /// Release a live reserved number of the route's project at the write's server time.
    /// Owners only. A number already released is an internal error: the logic answers
    /// those without a change.
    Release {
        /// Namespace.
        namespace: String,
        /// Comparison key.
        key: String,
    },
    /// Add an inbox item to the n-th event of this write.
    Inbox {
        /// Index of the event among this write's events.
        event: usize,
        /// Card.
        card: CardRef,
        /// Order within the event.
        seq: i64,
        /// `todo` or `ask`.
        kind: String,
        /// Text.
        text: String,
    },
}

/// A domain event; ids, write id, identity and time are filled by the store.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EventRow {
    /// Order within the write.
    pub seq: i64,
    /// Event kind.
    pub kind: String,
    /// Project.
    pub project_id: Option<i64>,
    /// Plan.
    pub plan_id: Option<i64>,
    /// Card.
    pub card: Option<CardRef>,
    /// Schema versions after the write.
    pub versions: Option<Value>,
    /// Flags.
    pub flags: Option<Value>,
    /// Previous state.
    pub from_state: Option<String>,
    /// New state.
    pub to_state: Option<String>,
    /// Note.
    pub note: Option<String>,
    /// Pull request number.
    pub pr_number: Option<i64>,
    /// Structured detail.
    pub payload: Option<Value>,
    /// When it happened, UTC with milliseconds. Kept only for imports (identity `via`
    /// `import`), which carry the source's times; any other write records its own time.
    pub at: Option<String>,
}

/// An accepted decision: the changes and the response to store in the receipt.
#[derive(Clone, Debug, PartialEq)]
pub struct Decision {
    /// Changes in order.
    pub changes: Vec<Change>,
    /// Success status, 200..=299.
    pub status: u16,
    /// Response body.
    pub response: Value,
    /// Hash of a newly issued claim.
    pub claim_hash: Option<Vec<u8>>,
}

/// A refusal by the logic.
#[derive(Clone, Debug, PartialEq)]
pub struct Reject {
    /// HTTP status.
    pub status: u16,
    /// Error code.
    pub code: String,
    /// Detail.
    pub detail: Value,
}

/// The core decision functions the store calls inside its transaction. Pure: no I/O.
pub trait WriteLogic: Send + Sync {
    /// Which extra data to read, from the base reads and the request.
    fn plan_reads(&self, base: &Base, request: &WriteRequest) -> ReadPlan;
    /// Decide the changes, or refuse. A refusal must carry a 4xx status; any other status
    /// is a bug the store answers with an internal error, writing nothing.
    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject>;
}

/// The response key that carries a new token's secret. Receipts never store it.
pub const TOKEN_KEY: &str = "token";

/// The response key that carries a claim id. Receipts never store it.
pub const CLAIM_KEY: &str = "claimId";

/// What `Debug` shows in place of a secret.
const REDACTED: &str = "<redacted>";

/// SHA-256 of a token's secret. `Debug` leaves it out.
#[derive(Clone, PartialEq, Eq)]
pub struct TokenHash(pub Vec<u8>);

impl From<Vec<u8>> for TokenHash {
    fn from(hash: Vec<u8>) -> Self {
        Self(hash)
    }
}

impl fmt::Debug for TokenHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TokenHash({REDACTED})")
    }
}

/// `response` as `Debug` may show it: without the secrets the app layer adds at the top
/// level under [`TOKEN_KEY`] and [`CLAIM_KEY`].
fn redacted(response: &Value) -> Value {
    let mut shown = response.clone();
    for key in [TOKEN_KEY, CLAIM_KEY] {
        if let Some(secret) = shown.get_mut(key) {
            *secret = Value::from(REDACTED);
        }
    }
    shown
}

/// A stored receipt, returned on replay. `Debug` leaves out a claim id in the response.
#[derive(Clone, PartialEq)]
pub struct Receipt {
    /// Original status.
    pub status: u16,
    /// Original response.
    pub response: Value,
    /// Hash of the claim issued by the original write.
    pub claim_hash: Option<Vec<u8>>,
}

impl fmt::Debug for Receipt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            status,
            response,
            claim_hash,
        } = self;
        f.debug_struct("Receipt")
            .field("status", status)
            .field("response", &redacted(response))
            .field("claim_hash", claim_hash)
            .finish()
    }
}

/// A unique key a write ran into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Constraint {
    /// Project slug.
    ProjectSlugTaken,
    /// Plan slug in a project.
    PlanSlugTaken,
    /// Card code in a project.
    CardCodeTaken,
    /// Milestone code in a plan.
    MilestoneCodeTaken,
    /// Decision order in a plan.
    DecisionOrdTaken,
    /// Finding order in a plan.
    FindingOrdTaken,
    /// Group key in a dimension.
    GroupKeyTaken,
    /// Workflow name in a project.
    WorkflowNameTaken,
    /// Reserved number.
    ReservationTaken,
    /// Token binding.
    TokenScopeTaken,
    /// Milestone dependency.
    MilestoneDepExists,
    /// Schema name.
    SchemaNameTaken,
}

impl Constraint {
    /// The constraint name a conflict carries in its detail; the error code itself is
    /// `conflict`.
    pub fn code(self) -> &'static str {
        match self {
            Self::ProjectSlugTaken => "project_slug_taken",
            Self::PlanSlugTaken => "plan_slug_taken",
            Self::CardCodeTaken => "card_code_taken",
            Self::MilestoneCodeTaken => "milestone_code_taken",
            Self::DecisionOrdTaken => "decision_ord_taken",
            Self::FindingOrdTaken => "finding_ord_taken",
            Self::GroupKeyTaken => "group_key_taken",
            Self::WorkflowNameTaken => "workflow_name_taken",
            Self::ReservationTaken => "reservation_taken",
            Self::TokenScopeTaken => "token_scope_taken",
            Self::MilestoneDepExists => "milestone_dep_exists",
            Self::SchemaNameTaken => "schema_name_taken",
        }
    }
}

/// Why a write was refused without changing anything.
#[derive(Clone, Debug, PartialEq)]
pub enum Rejection {
    /// 401: token revoked, expired or unknown.
    TokenInvalid,
    /// 403: outside the token's scope.
    OutOfScope,
    /// 404: the project, plan or card does not exist.
    NotFound,
    /// 422: the write id was used by another identity or request.
    WriteIdReused,
    /// 409: the receipt holds a claim the current secret no longer derives, so the
    /// claim id cannot be returned. Answered by the app layer, never by a store.
    ClaimLost,
    /// 409: a unique key.
    Conflict(Constraint),
    /// Refused by the logic.
    Logic(Reject),
}

impl Rejection {
    /// The HTTP status.
    pub fn status(&self) -> u16 {
        match self {
            Self::TokenInvalid => 401,
            Self::OutOfScope => 403,
            Self::NotFound => 404,
            Self::WriteIdReused => 422,
            Self::ClaimLost | Self::Conflict(_) => 409,
            Self::Logic(r) => r.status,
        }
    }

    /// The detail sent to clients: a conflict's constraint, a logic refusal's detail,
    /// otherwise null.
    pub fn detail(&self) -> Value {
        match self {
            Self::Conflict(c) => serde_json::json!({ "constraint": c.code() }),
            Self::Logic(r) => r.detail.clone(),
            _ => Value::Null,
        }
    }

    /// The error code sent to clients; a conflict names its constraint in the detail.
    pub fn code(&self) -> &str {
        match self {
            Self::TokenInvalid => "token_invalid",
            Self::OutOfScope => "out_of_scope",
            Self::NotFound => "not_found",
            Self::WriteIdReused => "write_id_reused",
            Self::ClaimLost => "claim_lost",
            Self::Conflict(_) => "conflict",
            Self::Logic(r) => &r.code,
        }
    }
}

/// The result of one write attempt. `Debug` leaves out the secrets in a response.
#[derive(Clone, PartialEq)]
pub enum Outcome {
    /// Committed.
    Applied {
        /// Status stored in the receipt.
        status: u16,
        /// Response stored in the receipt.
        response: Value,
        /// Hash of the claim this write issued, as stored in the receipt.
        claim_hash: Option<Vec<u8>>,
        /// Ids of the events the write appended, in order; empty when it changed nothing.
        events: Vec<i64>,
    },
    /// A matching receipt existed; nothing was written.
    Replayed(Receipt),
    /// Refused; nothing was written.
    Rejected(Rejection),
    /// The store could not apply the write safely; call again. SQLite never returns it.
    Retry,
}

impl fmt::Debug for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Applied {
                status,
                response,
                claim_hash,
                events,
            } => f
                .debug_struct("Applied")
                .field("status", status)
                .field("response", &redacted(response))
                .field("claim_hash", claim_hash)
                .field("events", events)
                .finish(),
            Self::Replayed(receipt) => f.debug_tuple("Replayed").field(receipt).finish(),
            Self::Rejected(rejection) => f.debug_tuple("Rejected").field(rejection).finish(),
            Self::Retry => f.write_str("Retry"),
        }
    }
}

/// The store side of business writes. Callers go through the app's write path, which
/// adds claim checks and publishing.
pub trait WriteStore: Send + Sync {
    /// Runs one write in one transaction: authorize, look up the receipt, read, decide,
    /// write, store the receipt, commit.
    fn execute(
        &self,
        request: &WriteRequest,
        logic: &dyn WriteLogic,
    ) -> impl Future<Output = Result<Outcome, StoreError>> + Send;

    /// Runs one write as [`WriteStore::execute`] does, without looking up or storing a
    /// receipt, and rolls it back: what the write would answer now. An applied answer
    /// lists no events, since none were kept.
    fn check(
        &self,
        request: &WriteRequest,
        logic: &dyn WriteLogic,
    ) -> impl Future<Output = Result<Outcome, StoreError>> + Send;
}

/// Attempts per write before answering busy.
pub const MAX_ATTEMPTS: usize = 3;

/// Calls `execute` again on [`Outcome::Retry`], at most [`MAX_ATTEMPTS`] times in all,
/// then answers [`StoreError::Busy`].
pub async fn execute_with_retry<S: WriteStore>(
    store: &S,
    request: &WriteRequest,
    logic: &dyn WriteLogic,
) -> Result<Outcome, StoreError> {
    for _ in 0..MAX_ATTEMPTS {
        match store.execute(request, logic).await? {
            Outcome::Retry => continue,
            other => return Ok(other),
        }
    }
    Err(StoreError::Busy)
}

/// As [`execute_with_retry`], for [`WriteStore::check`].
pub async fn check_with_retry<S: WriteStore>(
    store: &S,
    request: &WriteRequest,
    logic: &dyn WriteLogic,
) -> Result<Outcome, StoreError> {
    for _ in 0..MAX_ATTEMPTS {
        match store.check(request, logic).await? {
            Outcome::Retry => continue,
            other => return Ok(other),
        }
    }
    Err(StoreError::Busy)
}
