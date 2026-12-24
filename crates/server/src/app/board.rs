//! Across the plans a caller reads: the cards that can start (`next`) and the cards that
//! wait or are in progress (`blocked`).

mod plan;

pub use plan::{Awaited, BoardCard, Parent, PlanBoard, plan_board};
pub(super) use plan::{CYCLE, Labels, PARENT, labels};

use super::card::{bad_card, card_json, class, merged, readable, targets};
use super::prime::{link_targets, unlocked_by};
use super::project::plans;
use super::status::types_of;
use super::token::Caller;
use crate::store::{CardHead, PlanRow, ProjectSchemas, ReadStore, SchemaRow, StoreError};
use cardplan_core::module::{HandledBy, LinkKind, Registry, TypeConfig};
use cardplan_core::readiness::Readiness;
use cardplan_core::workflow::StateClass;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};

/// Who a card that can start goes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Who {
    /// The owner: cards whose type the owner handles.
    You,
    /// A session: cards whose type a session handles.
    Agent,
}

impl Who {
    /// `you` or `agent`.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "you" => Some(Self::You),
            "agent" => Some(Self::Agent),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::You => "you",
            Self::Agent => "agent",
        }
    }
}

impl From<HandledBy> for Who {
    fn from(by: HandledBy) -> Self {
        match by {
            HandledBy::Session => Self::Agent,
            HandledBy::Owner => Self::You,
        }
    }
}

/// One card of a plan the caller reads, with what the board shows about it.
struct Seen<'a> {
    head: &'a CardHead,
    plan: &'a PlanRow,
    /// Position of the plan among the caller's plans.
    plan_ord: usize,
    /// Order of the card's lane in its plan; cards without a known lane come last.
    lane_ord: i64,
    /// `None` when the card's stored data leaves it unknown (logged).
    ready: Option<Readiness>,
    /// `None` when the plan's type settings do not parse (logged) or do not define the
    /// card's type.
    handled_by: Option<HandledBy>,
}

impl Seen<'_> {
    fn base(&self) -> Value {
        let plan = self.head.fields.get("plan");
        let text = |key: &str| {
            plan.and_then(|p| p.get(key))
                .cloned()
                .unwrap_or(Value::Null)
        };
        json!({
            "ref": format!("{}/{}", self.plan.project, self.head.code),
            "code": self.head.code,
            "title": self.head.title,
            "plan": format!("{}/{}", self.plan.project, self.plan.slug),
            "lane": text("lane"),
        })
    }

    fn phase(&self) -> Option<&str> {
        self.head
            .fields
            .pointer("/plan/phase")
            .and_then(Value::as_str)
    }

    /// Who the card goes to; `None` when its type is unknown.
    fn who(&self) -> Option<Who> {
        self.handled_by.map(Who::from)
    }
}

/// The cards of some plans `caller` reads, project by project, with the cards their links
/// name (`others`, by project, so a link resolves only within its card's project), the
/// schemas of each project, the plans the caller reads in it (`None` for all), and lane
/// orders and type settings by plan.
struct Sweep {
    plans: Vec<PlanRow>,
    heads: Vec<CardHead>,
    others: HashMap<i64, HashMap<i64, CardHead>>,
    readable: HashMap<String, Option<Vec<i64>>>,
    lanes: HashMap<i64, HashMap<String, i64>>,
    schemas: HashMap<String, ProjectSchemas>,
    /// A plan whose type settings do not parse has no entry.
    types: HashMap<i64, TypeConfig>,
}

/// The [`Sweep`] of every active plan `caller` reads.
async fn sweep<S: ReadStore>(store: &S, caller: &Caller) -> Result<Sweep, StoreError> {
    let plans: Vec<PlanRow> = plans(store, caller, None)
        .await?
        .map_err(|r| StoreError::Internal(format!("listing every plan: {r:?}")))?
        .into_iter()
        .filter(|p| p.status == "active")
        .collect();
    sweep_of(store, caller, plans, None).await
}

/// The [`Sweep`] of `plans`, in project order; `others` holds the cards the plugins of
/// `registry` name too, when given.
async fn sweep_of<S: ReadStore>(
    store: &S,
    caller: &Caller,
    plans: Vec<PlanRow>,
    registry: Option<&Registry>,
) -> Result<Sweep, StoreError> {
    let mut heads = Vec::new();
    let mut readable_of = HashMap::new();
    let mut lanes = HashMap::new();
    let mut schemas = HashMap::new();
    let mut types = HashMap::new();
    let mut others = HashMap::new();
    let mut first = 0;
    let projects: BTreeSet<&str> = plans.iter().map(|p| p.project.as_str()).collect();
    for project in projects {
        let Some(set) = store.schemas(project).await? else {
            continue;
        };
        readable_of.insert(project.to_owned(), readable(caller, project, &set));
        let rows: Vec<&SchemaRow> = set.rows.iter().collect();
        for plan in plans.iter().filter(|p| p.project == project) {
            let cards = store.plan_cards(plan.id, None, None, &[]).await?;
            match types_of(&rows, Some(plan.id)) {
                Ok(found) => {
                    types.insert(plan.id, found);
                }
                // Bad type settings leave who a card goes to unknown; the cards still show.
                Err(m) => eprintln!(
                    "cardplan-server: plan {} read without its type settings: {m}",
                    plan.id
                ),
            }
            let order = (store.lanes(plan.id).await?.into_iter()).zip(0..).collect();
            lanes.insert(plan.id, order);
            heads.extend(cards);
        }
        // `targets` looks up missing cards in the project of its first card.
        let own = &heads[first..];
        if let Some(head) = own.first() {
            others.insert(head.project_id, targets(store, own, registry).await?);
        }
        first = heads.len();
        schemas.insert(project.to_owned(), set);
    }
    Ok(Sweep {
        plans,
        heads,
        others,
        readable: readable_of,
        lanes,
        schemas,
        types,
    })
}

impl Sweep {
    /// Every card the board shows, in plan order, with its readiness.
    fn seen(&self) -> Vec<Seen<'_>> {
        self.seen_in(None)
    }

    /// The cards of [`Self::seen`] that are in `only`, when given.
    fn seen_in(&self, only: Option<i64>) -> Vec<Seen<'_>> {
        let plans: HashMap<i64, (usize, &PlanRow)> = self
            .plans
            .iter()
            .enumerate()
            .map(|(ord, p)| (p.id, (ord, p)))
            .collect();
        let mut out = Vec::new();
        for head in &self.heads {
            if only.is_some_and(|plan| plan != head.plan_id) || !in_sight(head) {
                continue;
            }
            let Some(&(plan_ord, plan)) = plans.get(&head.plan_id) else {
                continue;
            };
            let readable = self.readable.get(&plan.project).and_then(Option::as_deref);
            let ready = match card_json(head, self.others_of(head), readable, false, None) {
                // `card_json` logs a readiness it cannot tell.
                Ok((ready, _)) => ready,
                Err(e) => {
                    bad_card(head, &e);
                    continue;
                }
            };
            let lane = head.fields.pointer("/plan/lane").and_then(Value::as_str);
            let lane_ord = lane
                .and_then(|l| self.lanes.get(&plan.id)?.get(l).copied())
                .unwrap_or(i64::MAX);
            let handled_by = self
                .types
                .get(&plan.id)
                .and_then(|types| types.get(&head.type_name))
                .map(|def| def.handled_by);
            out.push(Seen {
                head,
                plan,
                plan_ord,
                lane_ord,
                ready,
                handled_by,
            });
        }
        out
    }

    /// The cards of `head`'s project that the sweep loaded.
    fn others_of(&self, head: &CardHead) -> &HashMap<i64, CardHead> {
        static NONE: std::sync::LazyLock<HashMap<i64, CardHead>> =
            std::sync::LazyLock::new(HashMap::new);
        self.others.get(&head.project_id).unwrap_or(&NONE)
    }

    /// Whether `card`, of `project`, is in a plan the caller does not read.
    fn hidden(&self, project: &str, card: &CardHead) -> bool {
        self.readable
            .get(project)
            .and_then(Option::as_ref)
            .is_some_and(|plans| !plans.contains(&card.plan_id))
    }
}

/// Neither archived nor merged.
fn in_sight(head: &CardHead) -> bool {
    !head.archived && !merged(head)
}

/// The cards with a start link to each card, among the cards shown, each once. Keyed by
/// project too: a link resolves only within its card's project.
type Sources<'a> = HashMap<(i64, i64), Vec<&'a CardHead>>;

fn sources<'a>(heads: impl Iterator<Item = &'a CardHead>) -> Sources<'a> {
    let mut sources = Sources::new();
    for head in heads {
        let to: BTreeSet<i64> = link_targets(head, LinkKind::Start).collect();
        for id in to {
            sources.entry((head.project_id, id)).or_default().push(head);
        }
    }
    sources
}

/// The cards that only wait on `head`.
fn unlocks<'a>(sweep: &Sweep, sources: &Sources<'a>, head: &CardHead) -> Vec<&'a CardHead> {
    let waiting = sources.get(&(head.project_id, head.id));
    waiting
        .into_iter()
        .flatten()
        .filter(|src| unlocked_by(src, head.id, sweep.others_of(src)))
        .copied()
        .collect()
}

/// The cards of `seen` that can start, with the cards each would unlock: plan by plan,
/// then by lane order, then by how many it would unlock (most first), then by card id.
fn ready_cards<'s, 'a>(
    sweep: &Sweep,
    seen: &'s [Seen<'a>],
    sources: &Sources<'a>,
) -> Vec<(&'s Seen<'a>, Vec<&'a CardHead>)> {
    let mut ready: Vec<_> = seen
        .iter()
        .filter(|s| s.ready == Some(Readiness::Ready))
        .map(|s| (s, unlocks(sweep, sources, s.head)))
        .collect();
    ready.sort_by_key(|(s, unlocks)| {
        (
            s.plan_ord,
            s.lane_ord,
            std::cmp::Reverse(unlocks.len()),
            s.head.id,
        )
    });
    ready
}

/// The cards that can start in every active plan `caller` reads, plan by plan, then by
/// lane order, then by how many waiting cards each would unlock (most first), then by
/// card id. `who` keeps the cards that go to the owner or to a session; `phase` keeps the
/// cards of that phase. A card that would unlock counts only cards the caller reads.
pub async fn next<S: ReadStore>(
    store: &S,
    caller: &Caller,
    who: Option<Who>,
    phase: Option<&str>,
) -> Result<Value, StoreError> {
    let sweep = sweep(store, caller).await?;
    let seen = sweep.seen();
    let sources = sources(seen.iter().map(|s| s.head));
    let ready = ready_cards(&sweep, &seen, &sources)
        .into_iter()
        .filter(|(s, _)| phase.is_none_or(|p| s.phase() == Some(p)))
        // A card whose type is unknown goes to no one in particular.
        .filter(|(s, _)| who.is_none_or(|w| s.who() == Some(w)));
    let cards: Vec<Value> = ready
        .map(|(s, unlocks)| {
            let mut card = s.base();
            card["phase"] = s.phase().map_or(Value::Null, Value::from);
            card["type"] = Value::from(s.head.type_name.clone());
            card["who"] = s.who().map_or(Value::Null, |w| Value::from(w.as_str()));
            card["decide"] = Value::from(s.head.decides);
            card["unlocks"] = Value::from(unlocks.len());
            card
        })
        .collect();
    Ok(json!({ "cards": cards }))
}

/// In every active plan `caller` reads: the cards that wait, with the cards they wait on
/// (in any plan of the project, shown hidden when the caller cannot read it), and the
/// cards in the active class, with whether and since when they are claimed (whatever
/// their links). Plan by plan, then by lane order, then by card id.
pub async fn blocked<S: ReadStore>(store: &S, caller: &Caller) -> Result<Value, StoreError> {
    let sweep = sweep(store, caller).await?;
    let mut seen = sweep.seen();
    seen.sort_by_key(|s| (s.plan_ord, s.lane_ord, s.head.id));
    let mut waiting = Vec::new();
    let mut active = Vec::new();
    for s in &seen {
        let project = s.plan.project.as_str();
        match &s.ready {
            Some(Readiness::Wait(codes)) => {
                let mut once = BTreeSet::new();
                let on: Vec<Value> = codes
                    .iter()
                    .filter(|c| once.insert(c.as_str()))
                    .filter_map(|c| {
                        link_targets(s.head, LinkKind::Start)
                            .filter_map(|id| sweep.others_of(s.head).get(&id))
                            .find(|t| t.code == *c)
                    })
                    .map(|t| {
                        if sweep.hidden(project, t) {
                            json!({"hidden": true})
                        } else {
                            json!({"ref": format!("{project}/{}", t.code), "state": t.state})
                        }
                    })
                    .collect();
                let mut card = s.base();
                card["state"] = Value::from(s.head.state.clone());
                card["waits_on"] = Value::from(on);
                waiting.push(card);
            }
            _ if class(s.head).is_ok_and(|c| c == StateClass::Active) => {
                let workflow = s.head.fields.get("workflow");
                let claimed = workflow
                    .and_then(|w| w.get("claim_hash"))
                    .is_some_and(|h| !h.is_null());
                let mut card = s.base();
                card["state"] = Value::from(s.head.state.clone());
                card["claimed"] = Value::from(claimed);
                card["claimed_at"] = workflow
                    .and_then(|w| w.get("claimed_at"))
                    .cloned()
                    .unwrap_or(Value::Null);
                active.push(card);
            }
            _ => {}
        }
    }
    Ok(json!({ "waiting": waiting, "active": active }))
}
