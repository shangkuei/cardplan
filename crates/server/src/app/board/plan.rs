//! One plan's board: its cards with what a small card shows of each, the cards of it that
//! can start, and its milestones, decisions and findings.

use super::{Seen, Sweep, Who, in_sight, ready_cards, sources, sweep_of, unlocks};
use crate::app::card::{bad_card, card_json, class, merged};
use crate::app::project::plans;
use crate::app::stats::Stats;
use crate::app::status::{card_of, data_schemas};
use crate::app::token::Caller;
use crate::store::index::card_ref;
use crate::store::{
    CardGroup, CardHead, MilestoneRow, PlanDecision, PlanDetail, PlanFinding, PlanWorkflowRows,
    ReadStore, SchemaRow, StoreError,
};
use cardplan_core::module::{Registry, TypeDef};
use cardplan_core::readiness::Readiness;
use cardplan_core::schema::{DataSchema, Role};
use cardplan_core::workflow::StateClass;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// The plugin fields the board shows, as `(plugin, field)`; a card shows one only when its
/// type lists the plugin.
pub(in crate::app) const CYCLE: (&str, &str) = ("cycle", "key");
pub(in crate::app) const PARENT: (&str, &str) = ("hierarchy", "parent");

/// A plan's board.
pub struct PlanBoard {
    /// The plan with its lanes, phases and links.
    pub detail: PlanDetail,
    /// The counts the plan listing gives.
    pub stats: Stats,
    /// Every card that is not archived, by id.
    pub cards: Vec<BoardCard>,
    /// The cards that can start, as positions in `cards`, in the order `next` lists them;
    /// none when the plan is archived.
    pub next: Vec<usize>,
    /// Each milestone with the cards it still waits on.
    pub milestones: Vec<(MilestoneRow, Vec<Awaited>)>,
    /// The decisions that are not superseded, by number.
    pub decisions: Vec<PlanDecision>,
    /// The findings, by number.
    pub findings: Vec<PlanFinding>,
    /// The cycles cards of the plan are in, in cycle order.
    pub cycles: Vec<CardGroup>,
}

/// A card that is not closed and holds a milestone back.
pub struct Awaited {
    pub code: String,
    /// Whether it is archived, so the board does not show it.
    pub archived: bool,
}

/// A card as the board shows it.
pub struct BoardCard {
    pub id: i64,
    pub code: String,
    pub title: String,
    pub type_name: String,
    pub lane: Option<String>,
    pub phase: Option<String>,
    /// `None` when the state is not in the card's workflow.
    pub class: Option<StateClass>,
    /// The state's label in the card's workflow, or its key.
    pub state: String,
    /// `None` when the stored data leaves it unknown (logged).
    pub ready: Option<Readiness>,
    /// Whether it records a decision when done.
    pub decides: bool,
    /// Who it goes to; `None` when its type is unknown.
    pub who: Option<Who>,
    /// Whether it was merged into another card.
    pub merged: bool,
    /// The code of the card it was merged into, when the project has that card.
    pub merged_into: Option<String>,
    /// The cards that only wait on this one.
    pub unlocks: Vec<String>,
    pub note: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// The key of the cycle it is in.
    pub cycle: Option<String>,
    pub parent: Option<Parent>,
    /// How many of the cards directly under it, in the plans the board reads, are closed,
    /// and how many there are.
    pub children: (usize, usize),
}

/// The card a card belongs under.
pub struct Parent {
    pub id: i64,
    pub code: String,
    pub title: String,
}

/// The board of `plan` in `project`; `None` when `caller` reads no such plan. It is for the
/// owner, who reads every plan: it names cards of other plans without hiding any.
pub async fn plan_board<S: ReadStore>(
    store: &S,
    registry: &Registry,
    caller: &Caller,
    project: &str,
    plan: &str,
) -> Result<Option<PlanBoard>, StoreError> {
    let Ok(rows) = plans(store, caller, Some(project)).await? else {
        return Ok(None);
    };
    let Some(row) = rows.iter().find(|p| p.slug == plan).cloned() else {
        return Ok(None);
    };
    let detail = store.plan_detail(row.id).await?;
    let detail = detail.ok_or_else(|| StoreError::Internal(format!("no plan {}", row.id)))?;
    // Cards of the project's other active plans wait on this plan's cards too.
    let shown = rows
        .into_iter()
        .filter(|p| p.status == "active" || p.id == row.id)
        .collect();
    let sweep = sweep_of(store, caller, shown, Some(registry)).await?;
    let workflows = store.workflows(row.id).await?;
    let milestones = milestones(store, &sweep, &detail).await?;
    let decisions = store.plan_decisions(row.id).await?;
    let findings = store.plan_findings(row.id).await?;
    let groups = store.groups().await?;

    let seen = sweep.seen_in(Some(row.id));
    let sources = sources(sweep.heads.iter().filter(|h| in_sight(h)));
    let by_id: HashMap<i64, &Seen> = seen.iter().map(|s| (s.head.id, s)).collect();
    let view = View {
        sweep: &sweep,
        registry,
        labels: labels(&workflows),
        children: children(&sweep, registry, row.id),
    };
    let mut stats = Stats::default();
    let mut cards = Vec::new();
    let mut schemas = HashMap::new();
    for head in &sweep.heads {
        if head.plan_id != row.id || head.archived {
            continue;
        }
        // `seen` leaves out merged cards and those whose stored data does not read.
        let ready = match by_id.get(&head.id) {
            Some(s) => s.ready.clone(),
            None => card_json(head, sweep.others_of(head), None, false, None)
                .map_err(|e| bad_card(head, &e))
                .ok()
                .and_then(|(ready, _)| ready),
        };
        stats.add(head, ready.as_ref());
        let mut card = view.card(head, ready, &mut schemas);
        if !matches!(card.ready, None | Some(Readiness::Closed)) {
            let codes = unlocks(&sweep, &sources, head).into_iter();
            card.unlocks = codes.map(|c| c.code.clone()).collect();
        }
        cards.push(card);
    }
    let at: HashMap<i64, usize> = cards.iter().zip(0..).map(|(c, i)| (c.id, i)).collect();
    let next = ready_cards(&sweep, &seen, &sources)
        .into_iter()
        .filter(|(s, _)| s.plan.id == row.id && s.plan.status == "active")
        .filter_map(|(s, _)| at.get(&s.head.id).copied())
        .collect();
    let used: BTreeSet<&str> = cards.iter().filter_map(|c| c.cycle.as_deref()).collect();
    let cycles = groups
        .into_iter()
        .filter(|g| g.dimension == CYCLE.0 && used.contains(g.key.as_str()))
        .collect();
    let decisions = decisions
        .into_iter()
        .filter(|d| d.superseded_by.is_none())
        .collect();
    Ok(Some(PlanBoard {
        detail,
        stats,
        cards,
        next,
        milestones,
        decisions,
        findings,
        cycles,
    }))
}

/// Each milestone of `detail` with its cards that are not closed, by card id.
/// A card whose state has no class counts as not closed.
async fn milestones<S: ReadStore>(
    store: &S,
    sweep: &Sweep,
    detail: &PlanDetail,
) -> Result<Vec<(MilestoneRow, Vec<Awaited>)>, StoreError> {
    let deps = detail.milestones.iter().flat_map(|m| &m.deps);
    let wanted: BTreeSet<i64> = deps.copied().collect();
    let mut heads: HashMap<i64, &CardHead> = sweep
        .heads
        .iter()
        .filter(|h| wanted.contains(&h.id))
        .map(|h| (h.id, h))
        .collect();
    let missing: Vec<i64> = wanted
        .into_iter()
        .filter(|id| !heads.contains_key(id))
        .collect();
    let rest = store.cards_by_ids(detail.project_id, &missing).await?;
    heads.extend(rest.iter().map(|h| (h.id, h)));
    let open = |id: &i64| {
        let head = heads.get(id).filter(|h| !closed(h))?;
        Some(Awaited {
            code: head.code.clone(),
            archived: head.archived,
        })
    };
    let milestones = detail.milestones.iter();
    Ok(milestones
        .map(|m| (m.clone(), m.deps.iter().filter_map(open).collect()))
        .collect())
}

/// In the done class, or merged.
fn closed(head: &CardHead) -> bool {
    merged(head) || class(head).is_ok_and(|c| c == StateClass::Done)
}

/// The label of each state of the plan's workflows, by type (`None` for the workflow of
/// every other type) and state.
pub(in crate::app) type Labels = HashMap<Option<String>, HashMap<String, String>>;

pub(in crate::app) fn labels(workflows: &PlanWorkflowRows) -> Labels {
    let own = workflows.types.iter().map(|(ty, w)| (Some(ty.clone()), w));
    own.chain([(None, &workflows.default)])
        .map(|(ty, w)| {
            let states = w.states.iter();
            let labels = states.map(|s| (s.key.clone(), s.label.clone()));
            (ty, labels.collect())
        })
        .collect()
}

/// How many cards that are not archived are directly under each card: the closed ones,
/// and all of them. Like the rest of the board, it leaves out other archived plans. None
/// when no type of `plan` has parents.
fn children(sweep: &Sweep, registry: &Registry, plan: i64) -> HashMap<i64, (usize, usize)> {
    let mut out: HashMap<i64, (usize, usize)> = HashMap::new();
    let types = sweep.types.get(&plan);
    if !types.is_some_and(|types| types.iter().any(|(_, def)| def.uses(PARENT.0))) {
        return out;
    }
    for head in sweep.heads.iter().filter(|h| !h.archived) {
        if let Some(parent) = plugin_value(sweep, registry, head, PARENT).and_then(card_ref) {
            let (done, all) = out.entry(parent).or_default();
            *done += usize::from(closed(head));
            *all += 1;
        }
    }
    out
}

/// The settings of `head`'s type in its plan.
fn type_of<'a>(sweep: &'a Sweep, head: &CardHead) -> Option<&'a TypeDef> {
    sweep.types.get(&head.plan_id)?.get(&head.type_name)
}

/// The value `head` holds in a plugin's field, when this server has the plugin and the
/// card's type lists it.
fn plugin_value<'a>(
    sweep: &Sweep,
    registry: &Registry,
    head: &'a CardHead,
    (plugin, field): (&str, &str),
) -> Option<&'a Value> {
    registry.plugin(plugin)?;
    type_of(sweep, head).filter(|def| def.uses(plugin))?;
    head.fields.get(plugin)?.get(field)
}

/// What the cards of one plan are shown with.
struct View<'a> {
    sweep: &'a Sweep,
    registry: &'a Registry,
    labels: Labels,
    children: HashMap<i64, (usize, usize)>,
}

impl View<'_> {
    /// `head` as the board shows it, without the cards it unlocks. `schemas` keeps the
    /// schemas of each type, which are the same for every card of the plan.
    fn card(
        &self,
        head: &CardHead,
        ready: Option<Readiness>,
        schemas: &mut HashMap<String, Vec<DataSchema>>,
    ) -> BoardCard {
        let text = |at: &str| {
            let value = head.fields.pointer(at).and_then(Value::as_str);
            value.filter(|v| !v.is_empty()).map(str::to_owned)
        };
        let named = |id: Option<i64>| self.sweep.others_of(head).get(&id?);
        let merged_into = head.fields.pointer("/lifecycle/merged_into");
        let plugin = |field| plugin_value(self.sweep, self.registry, head, field);
        let schemas = schemas
            .entry(head.type_name.clone())
            .or_insert_with(|| self.schemas(head));
        let roles = card_of(head)
            .map(|card| card.roles(&schemas.iter().collect::<Vec<_>>()))
            .unwrap_or_default();
        let labels = self.labels.get(&Some(head.type_name.clone()));
        let label = labels
            .or_else(|| self.labels.get(&None))
            .and_then(|l| l.get(&head.state));
        BoardCard {
            id: head.id,
            code: head.code.clone(),
            title: head.title.clone(),
            type_name: head.type_name.clone(),
            lane: text("/plan/lane"),
            phase: text("/plan/phase"),
            class: class(head).ok(),
            state: label.unwrap_or(&head.state).clone(),
            ready,
            decides: head.decides,
            who: type_of(self.sweep, head).map(|def| Who::from(def.handled_by)),
            merged: merged(head),
            merged_into: named(merged_into.and_then(card_ref)).map(|c| c.code.clone()),
            unlocks: vec![],
            note: text("/workflow/note"),
            model: role_text(&roles, &Role::Model),
            effort: role_text(&roles, &Role::Effort),
            cycle: plugin(CYCLE).and_then(Value::as_str).map(str::to_owned),
            parent: named(plugin(PARENT).and_then(card_ref)).map(|p| Parent {
                id: p.id,
                code: p.code.clone(),
                title: p.title.clone(),
            }),
            children: self.children.get(&head.id).copied().unwrap_or_default(),
        }
    }

    /// The schemas that give the cards of `head`'s type their roles; without its data
    /// schemas (logged) when they do not merge.
    fn schemas(&self, head: &CardHead) -> Vec<DataSchema> {
        let Some(def) = type_of(self.sweep, head) else {
            return vec![];
        };
        // The sweep of one plan's board holds one project.
        let projects = self.sweep.schemas.values();
        let rows: Vec<&SchemaRow> = projects.flat_map(|set| &set.rows).collect();
        let mut schemas = data_schemas(&rows, Some(head.plan_id), &def.schemas)
            .map_err(|m| bad_card(head, &m))
            .unwrap_or_default();
        schemas.extend(self.registry.role_schemas(def));
        schemas
    }
}

/// The value of `role` as one line of text; a list is joined.
fn role_text(roles: &BTreeMap<Role, Value>, role: &Role) -> Option<String> {
    let one = |v: &Value| match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    Some(match roles.get(role)? {
        Value::Array(items) => items.iter().map(one).collect::<Vec<_>>().join("、"),
        value => one(value),
    })
}
