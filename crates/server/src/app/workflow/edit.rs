//! Changing a workflow a project defines, with the cards that follow it.

use super::{AddLogic, builtin, rows_of, shown, stored_order, written};
use crate::app::plan::{check_version_of, reject};
use crate::app::plan_rows::not_found;
use crate::app::project::{body, bug, invalid};
use crate::app::status::{segment, workflow_from};
use crate::app::write::App;
use crate::store::{
    Base, CardRef, Change, Decision, EventRow, Outcome, PlacedCard, PlacedCards, ReadPlan, Reject,
    Scope, Snapshot, StoreError, WriteLogic, WriteRequest, WriteStore,
};
use cardplan_core::module::{RECORD_DECISION, Registry};
use cardplan_core::workflow::Workflow;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// The parts of a workflow an edit may replace.
const PARTS: [&str; 3] = ["initial", "states", "transitions"];

/// Changes the workflow `name` of the route's project (owner): body `{ifVersion:
/// {workflow: N}, …}` with any of `initial`, `states` and `transitions`, each replaced
/// whole, and `state_map`. Answers 200 with the workflow; see [`EditLogic`].
pub async fn edit<S: WriteStore>(
    app: &App<S>,
    registry: &Registry,
    request: &WriteRequest,
    name: &str,
) -> Result<Outcome, StoreError> {
    app.write(request, &EditLogic { registry, name }).await
}

/// Order: scope, the workflow (404 `not_found`; a built-in one is 422 `workflow_locked`),
/// the body's keys, `ifVersion.workflow`, its parts, then the cards that follow it,
/// archived ones included. New states, transitions, labels and rules hold from now on, and
/// no stored card is checked against them. The change is refused (422 `workflow_locked`)
/// while a card is in a state it removes that `state_map` does not send to a state of the
/// same class, while a card is in a state whose class it changes, and while there is any
/// card and `record_decision` is added or removed. `state_map` may name a removed state no
/// card is in, since the caller can't know who moves meanwhile. A move by `state_map` runs
/// no rules and records one event per card.
struct EditLogic<'a> {
    registry: &'a Registry,
    name: &'a str,
}

fn keys() -> Vec<&'static str> {
    let mut keys = PARTS.to_vec();
    keys.extend(["state_map", "ifVersion"]);
    keys
}

impl WriteLogic for EditLogic<'_> {
    fn plan_reads(&self, base: &Base, request: &WriteRequest) -> ReadPlan {
        if base.auth.scope == Scope::Session || builtin(self.name).is_some() {
            return ReadPlan::default();
        }
        let sent = body(request, &keys()).is_ok();
        ReadPlan {
            project_workflows: true,
            placed_cards: sent.then(|| PlacedCards::Workflow(self.name.to_owned())),
            ..ReadPlan::default()
        }
    }

    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        let base = &snapshot.base;
        if base.auth.scope == Scope::Session {
            return Err(reject(403, "out_of_scope", Value::Null));
        }
        if builtin(self.name).is_some() {
            let message = "a built-in workflow does not change; copy it and change the copy";
            return Err(reject(422, "workflow_locked", json!({"message": message})));
        }
        let own = &snapshot.project_workflows;
        let rows = own.iter().find(|w| w.name == self.name);
        let rows = rows.ok_or_else(not_found)?;
        let mut b = body(request, &keys())?;
        let if_version = b.remove("ifVersion");
        // Before the parts left out are filled in from what is stored now, which a stale
        // body may not fit.
        check_version_of("workflow", if_version.as_ref(), rows.version, true)?;
        let map = state_map(b.remove("state_map").as_ref())?;
        let stored = workflow_from(rows).map_err(|m| bug(&m))?;
        let now = stored.to_json();
        let mut parts = Map::new();
        for key in PARTS {
            let sent = b.remove(key).unwrap_or_else(|| now[key].clone());
            parts.insert(key.to_owned(), sent);
        }
        let next = written(self.name, parts)?;
        AddLogic {
            registry: self.registry,
        }
        .check_rules(&next, &base.schemas)?;
        let next = stored_order(&next)?;
        check_map(&map, &stored, &next)?;
        if next == stored {
            // Nothing changes: no version, no event, only the receipt.
            return Ok(answer(vec![], shown(&stored, false, rows.version)));
        }
        let cards = &snapshot.placed_cards;
        check_cards(cards, &map, &stored, &next)?;
        let version = rows.version + 1;
        let mut changed = rows_of(&next);
        changed.version = version;
        let mut payload = json!({"op": "edit", "name": self.name, "version": version});
        if !map.is_empty() {
            payload["state_map"] = json!(map);
        }
        let mut changes = vec![
            Change::EditWorkflow(changed),
            Change::Event(EventRow {
                kind: "workflow".into(),
                project_id: base.auth.project_id,
                payload: Some(payload),
                ..EventRow::default()
            }),
        ];
        let to = |card: &PlacedCard| map.get(&card.state).cloned();
        let (project, name) = (base.auth.project_id, Some(self.name));
        changes.extend(moves(cards, to, project, name));
        Ok(answer(changes, shown(&next, false, version)))
    }
}

fn answer(changes: Vec<Change>, response: Value) -> Decision {
    Decision {
        changes,
        status: 200,
        response,
        claim_hash: None,
    }
}

/// The body's `state_map`: states by the state their cards leave.
pub(in crate::app) fn state_map(value: Option<&Value>) -> Result<BTreeMap<String, String>, Reject> {
    let Some(value) = value else {
        return Ok(BTreeMap::new());
    };
    let map = value.as_object();
    let map = map.ok_or_else(|| invalid("/state_map", "expected a state by state"))?;
    map.iter()
        .map(|(from, to)| {
            let to = to.as_str().ok_or_else(|| {
                invalid(&format!("/state_map/{}", segment(from)), "expected a state")
            })?;
            Ok((from.clone(), to.to_owned()))
        })
        .collect()
}

/// Whether `state_map` may send a card from `from` in `old` to `to` in `new`: both states
/// exist and are of one class.
pub(in crate::app) fn same_class(old: &Workflow, from: &str, new: &Workflow, to: &str) -> bool {
    old.class_of(from).is_some() && old.class_of(from) == new.class_of(to)
}

/// Checks `map` against the change itself, whatever cards there are.
fn check_map(
    map: &BTreeMap<String, String>,
    stored: &Workflow,
    next: &Workflow,
) -> Result<(), Reject> {
    for (from, to) in map {
        let path = format!("/state_map/{}", segment(from));
        if stored.class_of(from).is_none() || next.class_of(from).is_some() {
            return Err(invalid(&path, "expected a state this change removes"));
        }
        if !same_class(stored, from, next, to) {
            return Err(invalid(&path, "expected a state of the same class"));
        }
    }
    Ok(())
}

/// Refuses a change that cards in place do not fit, naming every reason. A card whose
/// state the stored workflow does not have is left as it is.
fn check_cards(
    cards: &[PlacedCard],
    map: &BTreeMap<String, String>,
    stored: &Workflow,
    next: &Workflow,
) -> Result<(), Reject> {
    let records = |w: &Workflow| w.has_state_rule(RECORD_DECISION);
    let recording = !cards.is_empty() && records(stored) != records(next);
    let (mut removed, mut reclassed) = (BTreeSet::new(), BTreeSet::new());
    let used: BTreeSet<&str> = cards.iter().map(|c| c.state.as_str()).collect();
    for state in used {
        let Some(class) = stored.class_of(state) else {
            continue;
        };
        match next.class_of(state) {
            None if !map.contains_key(state) => removed.insert(state),
            Some(new) if new != class => reclassed.insert(state),
            _ => false,
        };
    }
    if !recording && removed.is_empty() && reclassed.is_empty() {
        return Ok(());
    }
    let detail = json!({
        "removed": removed, "reclassed": reclassed, "record_decision": recording,
    });
    Err(reject(422, "workflow_locked", detail))
}

/// Moves each card of `cards` that `to` gives a state there, without running any rule: the
/// change of the cards, then one event for each, after the write's first event. `edited`
/// is the workflow whose edit moves them. A status-only import knows these events by `op`.
pub(in crate::app) fn moves(
    cards: &[PlacedCard],
    to: impl Fn(&PlacedCard) -> Option<String>,
    project_id: Option<i64>,
    edited: Option<&str>,
) -> Vec<Change> {
    let mut why = json!({"op": "state_map"});
    if let Some(name) = edited {
        why["workflow"] = json!(name);
    }
    let mut by_state: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    let mut events = Vec::new();
    for card in cards {
        let Some(state) = to(card) else { continue };
        events.push(Change::Event(EventRow {
            seq: i64::try_from(events.len()).unwrap_or(i64::MAX - 1) + 1,
            kind: "status".into(),
            project_id,
            plan_id: Some(card.plan_id),
            card: Some(CardRef::Id(card.id)),
            versions: Some(json!({"workflow": card.version + 1})),
            from_state: Some(card.state.clone()),
            to_state: Some(state.clone()),
            payload: Some(why.clone()),
            ..EventRow::default()
        }));
        by_state.entry(state).or_default().push(card.id);
    }
    let moved = by_state.into_iter();
    let moved = moved.map(|(state, ids)| Change::MoveCards { ids, state });
    moved.chain(events).collect()
}
