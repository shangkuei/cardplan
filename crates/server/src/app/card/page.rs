//! One card as its page shows it: the card with the plan, workflow and prompt it goes by,
//! and the cards around it with where each stands.

use super::{around, bad_card, card_json, class, load, merged, targets};
use crate::app::board::{CYCLE, Labels, PARENT, labels};
use crate::app::prime::{allowed_next, applied_schemas, checked_prime, link_targets, prompt};
use crate::app::status::{card_of, end_of, types_of, workflow_in};
use crate::app::token::Caller;
use crate::store::index::card_ref;
use crate::store::{
    CardEvent, CardGroup, CardHead, PlanDecision, PlanDetail, ReadStore, SchemaRow, StoreError,
};
use cardplan_core::module::{Caller as By, LinkKind, Registry, missing_fields};
use cardplan_core::readiness::Readiness;
use cardplan_core::schema::DataSchema;
use cardplan_core::workflow::{StateClass, Workflow};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

/// The events read: more than the page shows, to tell what each changed and who holds the
/// card, without reading a very long history.
const HISTORY: i64 = 1000;

/// A card with everything its page shows.
pub struct CardPage {
    pub head: CardHead,
    pub plan: PlanDetail,
    /// The project's repository, `owner/name`.
    pub repo: Option<String>,
    /// The workflow the card follows.
    pub workflow: Workflow,
    /// What `prime` answers the owner: roles, the moves the card may make and what each
    /// lacks, reserved numbers and who handles its type.
    pub prime: Value,
    /// Whether the stored data the card's moves depend on is sound.
    pub sound: bool,
    /// The fields a move to each state still needs.
    pub missing: HashMap<String, Vec<String>>,
    /// The moves only a session may make now.
    pub session_next: Vec<String>,
    /// The moves the workflow lets someone make once no other card holds them back.
    pub ahead: Vec<String>,
    /// The opening prompt.
    pub prompt: String,
    /// The data schemas of the card's type.
    pub schemas: Vec<DataSchema>,
    /// Its latest events, newest first.
    pub events: Vec<CardEvent>,
    /// Whether a session holds it.
    pub claimed: bool,
    /// Who made its claim; `None` when it has none or no event tells.
    pub claimed_by: Option<String>,
    /// The card itself, as the cards around it are shown.
    pub this: Near,
    pub merged_into: Option<String>,
    /// The cards its start links name.
    pub starts: Vec<Near>,
    /// The cards its finish links name, and whether each lets the card be done;
    /// `None` when bad stored data leaves that unknown.
    pub finishes: Vec<(Near, Option<bool>)>,
    /// The cards that wait on this one, to start or to be done.
    pub blocks: Vec<(Near, LinkKind)>,
    pub parent: Option<Near>,
    /// The cards directly under it that are not archived, in the plans the board reads.
    pub children: Vec<Near>,
    /// The key of the cycle it is in, with the cycle when it exists.
    pub cycle: Option<(String, Option<CardGroup>)>,
    /// The decision it recorded that is not superseded.
    pub decision: Option<PlanDecision>,
}

/// A card and where it stands.
#[derive(Clone)]
pub struct Near {
    pub code: String,
    pub title: String,
    pub class: Option<StateClass>,
    /// The label of its state in its own workflow.
    pub state: String,
    /// `None` when its stored data leaves it unknown (logged).
    pub ready: Option<Readiness>,
    pub decides: bool,
    pub merged: bool,
    pub archived: bool,
}

/// The card `code` of `project`; `None` when `caller` reads no such card. It is for the
/// owner, who reads every plan: it names cards of other plans without hiding any.
pub async fn card_page<S: ReadStore>(
    store: &S,
    registry: &Registry,
    caller: &Caller,
    project: &str,
    code: &str,
    public_url: Option<&str>,
) -> Result<Option<CardPage>, StoreError> {
    let Ok((set, _, head)) = load(store, caller, project, code).await? else {
        return Ok(None);
    };
    let Ok((prime, sound)) = checked_prime(store, registry, caller, project, code, None).await?
    else {
        return Ok(None);
    };
    let Ok(prompt) = prompt(store, registry, caller, project, code, public_url).await? else {
        return Ok(None);
    };
    let rows: Vec<&SchemaRow> = set.rows.iter().collect();
    let plan = store.plan_detail(head.plan_id).await?;
    let plan = plan.ok_or_else(|| StoreError::Internal(format!("no plan {}", head.plan_id)))?;
    let workflows = store.workflows(head.plan_id).await?;
    let workflow = workflow_in(&workflows, &head.type_name).map_err(StoreError::Internal)?;
    let module_card = card_of(&head).map_err(StoreError::Internal)?;
    let states = workflow.states().iter();
    let missing = states
        .map(|s| {
            let lacks = missing_fields(&workflow, &module_card, &s.key);
            (s.key.clone(), lacks)
        })
        .collect();
    let projects = store.projects().await?;
    // Type settings that do not parse (`prime` logs them) leave the card without plugins.
    let types = types_of(&rows, Some(head.plan_id)).unwrap_or_default();
    let def = types.get(&head.type_name);
    let plugin = |(name, field): (&str, &str)| {
        registry.plugin(name)?;
        def.filter(|def| def.uses(name))?;
        head.fields.get(name)?.get(field)
    };
    let cycle = plugin(CYCLE).and_then(Value::as_str).map(str::to_owned);
    let cycle = match cycle {
        Some(key) => {
            let mut groups = store.groups().await?.into_iter();
            let found = groups.find(|g| g.dimension == CYCLE.0 && g.key == key);
            Some((key, found))
        }
        None => None,
    };

    let around = around(store, registry, &head, &rows).await?;
    let mut heads = around.others;
    let mut children = Vec::new();
    if registry.plugin(PARENT.0).is_some() {
        // The index holds the parent only of cards whose own type uses the plugin.
        let under = [(format!("{}.{}", PARENT.0, PARENT.1), head.id.to_string())];
        for plan in store.plans(Some(project)).await? {
            if plan.status != "active" && plan.id != head.plan_id {
                continue;
            }
            let found = store.plan_cards(plan.id, None, None, &under).await?;
            for child in found.into_iter().filter(|c| !c.archived) {
                children.push(child.id);
                heads.insert(child.id, child);
            }
        }
    }
    // The finish targets whose data does not tell whether they are met.
    let unread: Vec<i64> = link_targets(&head, LinkKind::Finish)
        .filter(|id| (heads.get(id)).is_some_and(|t| end_of(t, &rows, &[]).is_err()))
        .collect();
    let near = nears(store, &head, heads).await?;
    let to = |id: i64| near.get(&id).cloned();
    let open = |n: &Near| {
        let gates = prime["gates_open"].as_array().into_iter().flatten();
        let mut refs = gates.filter_map(|g| g["ref"].as_str());
        refs.any(|r| r == format!("{project}/{}", n.code))
    };
    let events = store.card_events(head.id, HISTORY).await?;
    let claimed_at = head.fields["workflow"]["claimed_at"].as_str();
    let taken = events
        .iter()
        .find(|e| Some(e.created_at.as_str()) == claimed_at);
    let claimed_by = taken.map(|e| e.actor.clone());
    let decisions = store.plan_decisions(head.plan_id).await?;
    let this = to(head.id).ok_or_else(|| StoreError::Internal(format!("no card {}", head.id)))?;
    let finishes: Vec<(Near, Option<bool>)> = link_targets(&head, LinkKind::Finish)
        .filter_map(|id| {
            let near = to(id)?;
            let met = !open(&near);
            Some((near, (!met || !unread.contains(&id)).then_some(met)))
        })
        .collect();
    let gated = finishes.iter().any(|(_, met)| *met == Some(false));
    let next = |ready: &Readiness, gated, session| {
        allowed_next(&workflow, &head.state, ready, gated, session)
    };
    // A session writes to an active card only with its claim.
    let claimed = !head.fields["workflow"]["claim_hash"].is_null();
    let unclaimed = this.class == Some(StateClass::Active) && !claimed;
    let mut session_next = match &this.ready {
        Some(ready) if !unclaimed => next(ready, gated, true),
        _ => vec![],
    };
    session_next.retain(|to| !workflow.allows(&head.state, to, By::Owner));
    let mut ahead = next(&Readiness::Ready, false, false);
    if !unclaimed {
        ahead.extend(next(&Readiness::Ready, false, true));
    }
    Ok(Some(CardPage {
        repo: projects
            .into_iter()
            .find(|p| p.slug == project)
            .and_then(|p| p.repo),
        schemas: applied_schemas(&rows, &head, def).unwrap_or_default(),
        events,
        claimed,
        claimed_by,
        sound: sound && this.ready.is_some(),
        missing,
        session_next,
        ahead,
        this,
        merged_into: head
            .fields
            .pointer("/lifecycle/merged_into")
            .and_then(card_ref)
            .and_then(to)
            .map(|n| n.code),
        starts: link_targets(&head, LinkKind::Start)
            .filter_map(to)
            .collect(),
        finishes,
        blocks: around
            .blocked
            .into_iter()
            .flatten()
            .filter_map(|b| Some((to(b.card)?, b.kind)))
            .collect(),
        parent: plugin(PARENT).and_then(card_ref).and_then(to),
        children: children.into_iter().filter_map(to).collect(),
        cycle,
        decision: decisions
            .into_iter()
            .find(|d| d.card == Some(head.id) && d.superseded_by.is_none()),
        head,
        plan,
        workflow,
        prime,
        prompt,
    }))
}

/// Where each of `heads`, cards of the project of `head`, stands, by id.
async fn nears<S: ReadStore>(
    store: &S,
    head: &CardHead,
    heads: HashMap<i64, CardHead>,
) -> Result<HashMap<i64, Near>, StoreError> {
    let mut heads: Vec<CardHead> = heads.into_values().collect();
    if !heads.iter().any(|h| h.id == head.id) {
        heads.push(head.clone());
    }
    let others = targets(store, &heads, None).await?;
    let mut plans: BTreeMap<i64, Labels> = BTreeMap::new();
    let mut out = HashMap::new();
    for head in heads {
        let labels = match plans.entry(head.plan_id) {
            std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::btree_map::Entry::Vacant(e) => {
                e.insert(labels(&store.workflows(head.plan_id).await?))
            }
        };
        let own = labels.get(&Some(head.type_name.clone()));
        let label = own
            .or_else(|| labels.get(&None))
            .and_then(|l| l.get(&head.state));
        let ready = card_json(&head, &others, None, false, None)
            .map_err(|e| bad_card(&head, &e))
            .ok()
            .and_then(|(ready, _)| ready);
        let near = Near {
            class: class(&head).ok(),
            state: label.unwrap_or(&head.state).clone(),
            ready,
            decides: head.decides,
            merged: merged(&head),
            archived: head.archived,
            code: head.code,
            title: head.title,
        };
        out.insert(head.id, near);
    }
    Ok(out)
}
