//! Across the plans a caller reads: the cards that can start (`next`) and the cards that
//! wait or are in progress (`blocked`).

use super::card::{bad_card, card_json, class, merged, readable, targets};
use super::prime::{link_targets, unlocked_by};
use super::project::plans;
use super::status::types_of;
use super::token::Caller;
use crate::store::{CardHead, PlanRow, ReadStore, SchemaRow, StoreError};
use cardplan_core::module::{Behaviour, DECISION_ON_DONE, LinkKind, PR_ON_REVIEW};
use cardplan_core::readiness::Readiness;
use cardplan_core::workflow::StateClass;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};

/// Who a card that can start goes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Who {
    /// The owner: cards whose type lacks `pr_on_review` (ops, decisions).
    You,
    /// A session: cards whose type has `pr_on_review`.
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

/// One card of an active plan the caller reads, with what the board shows about it.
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
    behaviours: Option<&'a [Behaviour]>,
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
}

/// The cards of every active plan `caller` reads, project by project, with the cards
/// their links name (`others`, by project, so a link resolves only within its card's
/// project), the plans the caller reads in each project (`None` for
/// all), lane orders and type behaviours.
struct Sweep {
    plans: Vec<PlanRow>,
    heads: Vec<CardHead>,
    others: HashMap<i64, HashMap<i64, CardHead>>,
    readable: HashMap<String, Option<Vec<i64>>>,
    lanes: HashMap<i64, HashMap<String, i64>>,
    /// Behaviours by plan and type; a plan whose type settings do not parse has no entry,
    /// and neither has a type its settings do not define.
    behaviours: HashMap<i64, HashMap<String, Vec<Behaviour>>>,
}

async fn sweep<S: ReadStore>(store: &S, caller: &Caller) -> Result<Sweep, StoreError> {
    let plans: Vec<PlanRow> = plans(store, caller, None)
        .await?
        .map_err(|r| StoreError::Internal(format!("listing every plan: {r:?}")))?
        .into_iter()
        .filter(|p| p.status == "active")
        .collect();
    let mut heads = Vec::new();
    let mut readable_of = HashMap::new();
    let mut lanes = HashMap::new();
    let mut behaviours = HashMap::new();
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
                Ok(types) => {
                    let mut on = HashMap::new();
                    for card in &cards {
                        if on.contains_key(&card.type_name) {
                            continue;
                        }
                        if let Some(d) = types.get(&card.type_name) {
                            on.insert(card.type_name.clone(), d.behaviours.clone());
                        }
                    }
                    behaviours.insert(plan.id, on);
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
            others.insert(head.project_id, targets(store, own, None).await?);
        }
        first = heads.len();
    }
    Ok(Sweep {
        plans,
        heads,
        others,
        readable: readable_of,
        lanes,
        behaviours,
    })
}

impl Sweep {
    /// Every card the board shows, in plan order, with its readiness.
    fn seen(&self) -> Vec<Seen<'_>> {
        let plans: HashMap<i64, (usize, &PlanRow)> = self
            .plans
            .iter()
            .enumerate()
            .map(|(ord, p)| (p.id, (ord, p)))
            .collect();
        let mut out = Vec::new();
        for head in &self.heads {
            if head.archived || merged(head) {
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
            let behaviours = self
                .behaviours
                .get(&plan.id)
                .and_then(|types| types.get(&head.type_name))
                .map(Vec::as_slice);
            out.push(Seen {
                head,
                plan,
                plan_ord,
                lane_ord,
                ready,
                behaviours,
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
    // The cards each card is a start target of, among the cards shown, each once.
    // Keyed by project too: a link resolves only within its card's project.
    let mut sources: HashMap<(i64, i64), Vec<&CardHead>> = HashMap::new();
    for s in &seen {
        let to: BTreeSet<i64> = link_targets(s.head, LinkKind::Start).collect();
        for id in to {
            sources
                .entry((s.head.project_id, id))
                .or_default()
                .push(s.head);
        }
    }
    let has = |s: &Seen, b: &str| s.behaviours.map(|on| on.iter().any(|x| x.name == b));
    let mut ready: Vec<(&Seen, Option<Who>, usize)> = seen
        .iter()
        .filter(|s| s.ready == Some(Readiness::Ready))
        .filter(|s| phase.is_none_or(|p| s.phase() == Some(p)))
        .map(|s| {
            let to = has(s, PR_ON_REVIEW).map(|agent| if agent { Who::Agent } else { Who::You });
            let unlocks = sources
                .get(&(s.head.project_id, s.head.id))
                .map_or(0, |list| {
                    list.iter()
                        .filter(|src| unlocked_by(src, s.head.id, sweep.others_of(src)))
                        .count()
                });
            (s, to, unlocks)
        })
        // A card whose type is unknown goes to no one in particular.
        .filter(|(_, to, _)| who.is_none_or(|w| *to == Some(w)))
        .collect();
    ready.sort_by_key(|(s, _, unlocks)| {
        (
            s.plan_ord,
            s.lane_ord,
            std::cmp::Reverse(*unlocks),
            s.head.id,
        )
    });
    let cards: Vec<Value> = ready
        .into_iter()
        .map(|(s, to, unlocks)| {
            let mut card = s.base();
            card["phase"] = s.phase().map_or(Value::Null, Value::from);
            card["type"] = Value::from(s.head.type_name.clone());
            card["who"] = to.map_or(Value::Null, |w| Value::from(w.as_str()));
            card["decide"] = match s.head.decides {
                true => Value::from(true),
                false => has(s, DECISION_ON_DONE).map_or(Value::Null, Value::from),
            };
            card["unlocks"] = Value::from(unlocks);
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
