//! A plan read: its settings, lanes, phases, links, milestones, decisions and cards.

use super::card::{Filters, listing, reach, readable};
use super::edit::if_version_of;
use super::project::{
    BLANK, ZWJ, ZWNJ, body, bug, ignorable, invalid, plan_json, tag, valid_title,
    variation_selector,
};
use super::status::{plan_archived, segment, workflow_from, workflow_in};
use super::token::Caller;
use super::workflow::{moves, same_class, state_map};
use super::write::App;
use crate::store::{
    Base, CardHead, Change, DEFAULT, Decision, EventRow, Outcome, PlacedCard, PlacedCards,
    PlanDetail, PlanSettings, PlanWorkflowRows, ReadPlan, ReadStore, Reject, Rejection, Scope,
    Section, Snapshot, StoreError, WorkflowNames, WorkflowRows, WriteLogic, WriteRequest,
    WriteStore,
};
use cardplan_core::module::{RECORD_DECISION, Registry, valid_name};
use cardplan_core::workflow::Workflow;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::Ipv6Addr;

/// The plan `plan` of `project` as clients see it, when `caller` may read it. Scope and
/// missing plans answer as the plan's card listing does.
pub async fn plan<S: ReadStore>(
    store: &S,
    registry: &Registry,
    caller: &Caller,
    project: &str,
    plan: &str,
) -> Result<Result<Value, Rejection>, StoreError> {
    let (set, plan_id) = match reach(store, caller, project, Some(plan)).await? {
        Ok(found) => found,
        Err(r) => return Ok(Err(r)),
    };
    let plan_id = plan_id.ok_or_else(|| StoreError::Internal("a plan without an id".into()))?;
    let detail = store
        .plan_detail(plan_id)
        .await?
        .ok_or_else(|| StoreError::Internal(format!("no plan {plan_id}")))?;
    let mut cards = match listing(
        store,
        registry,
        caller,
        project,
        &set,
        plan_id,
        &Filters::default(),
    )
    .await?
    {
        Ok(listed) => listed,
        Err(r) => return Ok(Err(r)),
    };
    let readable = readable(caller, project, &set);
    let wanted: BTreeSet<i64> = detail
        .milestones
        .iter()
        .flat_map(|m| m.deps.iter().copied())
        .chain(detail.decisions.iter().filter_map(|d| d.card))
        .collect();
    let wanted: Vec<i64> = wanted.into_iter().collect();
    let found: HashMap<i64, CardHead> = store
        .cards_by_ids(detail.project_id, &wanted)
        .await?
        .into_iter()
        .map(|h| (h.id, h))
        .collect();
    let code = |id: i64| match found.get(&id) {
        Some(t) if readable.as_ref().is_some_and(|p| !p.contains(&t.plan_id)) => {
            json!({"hidden": true})
        }
        Some(t) => Value::from(t.code.clone()),
        // A card that is no longer in the project shows as null.
        None => Value::Null,
    };
    let mut out = detail_json(&detail, cards["cards"].take(), code);
    out["stats"] = super::stats::stats(store, plan_id).await?.json();
    Ok(Ok(out))
}

fn sections(list: &[Section]) -> Value {
    list.iter()
        .map(|s| json!({"key": s.key, "title": s.title, "note": s.note}))
        .collect()
}

fn detail_json(detail: &PlanDetail, cards: Value, code: impl Fn(i64) -> Value) -> Value {
    let mut settings = plan_json(&detail.row);
    for (key, value) in [
        ("kicker", json!(detail.kicker)),
        ("lede", json!(detail.lede)),
        ("revision", json!(detail.revision)),
        ("lane_label", json!(detail.lane_label)),
        ("preamble", json!(detail.preamble)),
        ("op_preamble", json!(detail.op_preamble)),
    ] {
        settings[key] = value;
    }
    json!({
        "plan": settings,
        "lanes": sections(&detail.lanes),
        "phases": sections(&detail.phases),
        "links": detail
            .links
            .iter()
            .map(|(label, url)| json!({"label": label, "url": url}))
            .collect::<Value>(),
        "milestones": detail
            .milestones
            .iter()
            .map(|m| json!({
                "code": m.code,
                "title": m.title,
                "body": m.body,
                "lane": m.lane,
                "deps": m.deps.iter().map(|&id| code(id)).collect::<Value>(),
            }))
            .collect::<Value>(),
        "decisions": detail
            .decisions
            .iter()
            .map(|d| json!({
                "title": d.title,
                "body": d.body,
                "decided_at": d.decided_at,
                "ref": d.reference,
                "card": d.card.map(&code),
                "reopened": d.reopened,
            }))
            .collect::<Value>(),
        "cards": cards,
    })
}

/// The most characters a lede or a preamble may hold.
pub(super) const MAX_LONG_TEXT: usize = 100_000;
/// The most characters a lane or phase key may hold.
const MAX_KEY: usize = 64;
/// The most characters a lane or phase note may hold.
pub(super) const MAX_NOTE: usize = 2_000;
/// The most characters a link URL may hold.
const MAX_URL: usize = 2_000;
/// The most lanes or phases a plan may hold.
pub(super) const MAX_SECTIONS: usize = 200;
/// The most header links a plan may hold.
pub(super) const MAX_LINKS: usize = 50;

/// The keys a plan edit takes besides `ifVersion`.
const SETTINGS: [&str; 11] = [
    "title",
    "kicker",
    "lede",
    "revision",
    "workflows",
    "lane_label",
    "preamble",
    "op_preamble",
    "lanes",
    "phases",
    "links",
];

/// The keys a plan edit takes.
fn body_keys() -> Vec<&'static str> {
    let mut keys = SETTINGS.to_vec();
    keys.extend(["state_map", "ifVersion"]);
    keys
}

/// Edits the settings of the route's plan (owner): body `{ifVersion: {plan: N}, …}` with
/// any of [`SETTINGS`]; see [`PlanLogic`]. Answers 200 with the plan's version.
pub async fn edit<S: WriteStore>(
    app: &App<S>,
    request: &WriteRequest,
) -> Result<Outcome, StoreError> {
    app.write(request, &PlanLogic).await
}

/// The plan edit's logic. Order: scope, archived plan, body (read against the stored
/// plan), version, then locked workflow and lanes and phases still in use.
pub struct PlanLogic;

pub(super) fn reject(status: u16, code: &str, detail: Value) -> Reject {
    Reject {
        status,
        code: code.into(),
        detail,
    }
}

/// Text that shows (the title rule), trimmed: `Ok(None)` for null when `nullable`.
pub(super) fn short_text(
    value: &Value,
    path: &str,
    nullable: bool,
) -> Result<Option<String>, Reject> {
    match value {
        Value::Null if nullable => Ok(None),
        Value::String(s) if valid_title(s) => Ok(Some(s.trim().to_owned())),
        _ => Err(invalid(
            path,
            if nullable {
                "expected 1 to 200 characters that show and hide nothing, or null"
            } else {
                "expected 1 to 200 characters that show and hide nothing"
            },
        )),
    }
}

/// Any text of at most `max` characters, or null.
pub(super) fn long_text(value: &Value, path: &str, max: usize) -> Result<Option<String>, Reject> {
    match value {
        Value::Null => Ok(None),
        Value::String(s) if s.chars().count() <= max => Ok(Some(s.clone())),
        _ => Err(invalid(
            path,
            &format!("expected text of at most {max} characters, or null"),
        )),
    }
}

/// Whether `c` shows nothing or reshapes text: whitespace, control and format
/// characters, joiners, variation selectors and tags.
fn hidden(c: char) -> bool {
    c.is_whitespace()
        || c.is_control()
        || ignorable(c)
        || matches!(c, ZWJ | ZWNJ | BLANK)
        || variation_selector(c)
        || tag(c)
}

pub(super) fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.chars().count() <= MAX_KEY && !key.chars().any(hidden)
}

/// Whether the optional text `value` (absent or null for `None`) is `stored`.
pub(super) fn same_text(value: Option<&Value>, stored: Option<&str>) -> bool {
    match (value, stored) {
        (None | Some(Value::Null), None) => true,
        (Some(Value::String(v)), Some(s)) => v == s,
        _ => false,
    }
}

/// A whole list of lanes or phases at `path`. A key in `stored` is taken as it is,
/// and an item equal to a stored one is kept unchecked, so stored data round-trips.
pub(super) fn sections_of(
    value: &Value,
    path: &str,
    stored: &[Section],
) -> Result<Vec<Section>, Reject> {
    let Value::Array(items) = value else {
        return Err(invalid(path, "expected a list"));
    };
    if items.len() > MAX_SECTIONS {
        return Err(invalid(path, "expected at most 200 items"));
    }
    let mut out: Vec<Section> = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let at = format!("{path}/{i}");
        let Value::Object(m) = item else {
            return Err(invalid(&at, "expected {key, title, note?}"));
        };
        if let Some(k) = m
            .keys()
            .find(|k| !["key", "title", "note"].contains(&k.as_str()))
        {
            return Err(invalid(&format!("{at}/{}", segment(k)), "unknown field"));
        }
        let kept = stored.iter().find(|s| {
            same_text(m.get("key"), Some(&s.key))
                && same_text(m.get("title"), Some(&s.title))
                && same_text(m.get("note"), s.note.as_deref())
        });
        if let Some(s) = kept {
            if out.iter().any(|o| o.key == s.key) {
                return Err(invalid(&format!("{at}/key"), "given twice"));
            }
            out.push(s.clone());
            continue;
        }
        let key = match m.get("key") {
            Some(Value::String(k)) if valid_key(k) || stored.iter().any(|s| &s.key == k) => {
                k.clone()
            }
            _ => {
                return Err(invalid(
                    &format!("{at}/key"),
                    "expected 1 to 64 characters that show, without spaces",
                ));
            }
        };
        if out.iter().any(|s| s.key == key) {
            return Err(invalid(&format!("{at}/key"), "given twice"));
        }
        let title = short_text(
            m.get("title").unwrap_or(&Value::Null),
            &format!("{at}/title"),
            false,
        )?
        .unwrap_or_default();
        let note = long_text(
            m.get("note").unwrap_or(&Value::Null),
            &format!("{at}/note"),
            MAX_NOTE,
        )?;
        out.push(Section { key, title, note });
    }
    Ok(out)
}

/// An absolute http or https URL with a host and no user info, of at most
/// [`MAX_URL`] characters that show.
fn valid_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    // Browsers read `\` as `/` in http(s) URLs, so it ends the authority too.
    let authority = rest.split(['/', '?', '#', '\\']).next().unwrap_or("");
    let port = match authority.strip_prefix('[') {
        // An IPv6 literal: `[address]` with an optional `:port` right after it.
        Some(inner) => match inner.split_once(']') {
            Some((address, after)) if address.parse::<Ipv6Addr>().is_ok() => match after {
                "" => None,
                _ => match after.strip_prefix(':') {
                    Some(port) => Some(port),
                    None => return false,
                },
            },
            _ => return false,
        },
        None => {
            let (host, port) = match authority.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (authority, None),
            };
            // A name or an IPv4 address: ASCII letters and digits, `-`, `.`, `_`, or
            // any non-ASCII character (internationalised names; hidden ones are refused
            // below).
            if host.is_empty()
                || !host.chars().all(|c| {
                    !c.is_ascii() || c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_')
                })
            {
                return false;
            }
            port
        }
    };
    (scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
        && url.chars().count() <= MAX_URL
        && port.is_none_or(|p| {
            !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok()
        })
        && !url.chars().any(hidden)
}

/// A whole list of header links at `path`; a link equal to a stored one is kept
/// unchecked, so stored data round-trips.
pub(super) fn links_of(
    value: &Value,
    path: &str,
    stored: &[(String, String)],
) -> Result<Vec<(String, String)>, Reject> {
    let Value::Array(items) = value else {
        return Err(invalid(path, "expected a list"));
    };
    if items.len() > MAX_LINKS {
        return Err(invalid(path, "expected at most 50 items"));
    }
    let mut out = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let at = format!("{path}/{i}");
        let Value::Object(m) = item else {
            return Err(invalid(&at, "expected {label, url}"));
        };
        if let Some(k) = m.keys().find(|k| !["label", "url"].contains(&k.as_str())) {
            return Err(invalid(&format!("{at}/{}", segment(k)), "unknown field"));
        }
        if let Some(link) = stored.iter().find(|(label, url)| {
            same_text(m.get("label"), Some(label)) && same_text(m.get("url"), Some(url))
        }) {
            out.push(link.clone());
            continue;
        }
        let label = short_text(
            m.get("label").unwrap_or(&Value::Null),
            &format!("{at}/label"),
            false,
        )?
        .unwrap_or_default();
        let url = match m.get("url") {
            Some(Value::String(u)) if valid_url(u) => u.clone(),
            _ => {
                return Err(invalid(
                    &format!("{at}/url"),
                    "expected an absolute http or https URL with a host and no user info, of at most 2000 characters",
                ));
            }
        };
        out.push((label, url));
    }
    Ok(out)
}

/// Checks the body's `ifVersion` against the plan's version `current`, as card writes
/// do: each version first (422 `field_invalid` at its path), then unknown keys (400
/// `if_version_unknown`), then, when `required`, the missing `plan` (400
/// `if_version_missing`), then the value (409 `version_conflict`).
pub(super) fn check_version(
    if_version: Option<&Value>,
    current: i64,
    required: bool,
) -> Result<(), Reject> {
    check_version_of("plan", if_version, current, required)
}

/// [`check_version`] for a write whose `ifVersion` names its version `name`.
pub(super) fn check_version_of(
    name: &str,
    if_version: Option<&Value>,
    current: i64,
    required: bool,
) -> Result<(), Reject> {
    let versions = if_version_of(if_version.cloned())?;
    let unknown: Vec<&String> = versions.keys().filter(|k| *k != name).collect();
    if !unknown.is_empty() {
        return Err(reject(400, "if_version_unknown", json!({"keys": unknown})));
    }
    let Some(&if_version) = versions.get(name) else {
        if required {
            return Err(reject(400, "if_version_missing", json!({"keys": [name]})));
        }
        return Ok(());
    };
    if i64::try_from(if_version) != Ok(current) {
        return Err(reject(
            409,
            "version_conflict",
            json!({
                "mismatches": [{"key": name, "expected": if_version, "actual": current}],
                "versions": {name: current},
            }),
        ));
    }
    Ok(())
}

/// The keys of `stored` that `edited` drops and `used` still needs, sorted.
fn still_used(stored: &[Section], edited: &[Section], used: &[String]) -> Vec<String> {
    stored
        .iter()
        .filter(|s| !edited.iter().any(|e| e.key == s.key))
        .filter(|s| used.contains(&s.key))
        .map(|s| s.key.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// The plan's settings as stored, with no list changed.
pub(super) fn stored_settings(stored: &PlanDetail) -> PlanSettings {
    PlanSettings {
        title: stored.row.title.clone(),
        kicker: stored.kicker.clone(),
        lede: stored.lede.clone(),
        revision: stored.revision.clone(),
        workflows: stored.row.workflows.clone(),
        lane_label: stored.lane_label.clone(),
        preamble: stored.preamble.clone(),
        op_preamble: stored.op_preamble.clone(),
        lanes: None,
        phases: None,
        links: None,
    }
}

/// The workflows at `path`: `{default: name, <type>: name}`, whole. A name is a built-in
/// workflow, one of the project's (`own`), or the one the type already follows; a type
/// left out follows the default.
pub(super) fn workflows_setting(
    value: &Value,
    path: &str,
    stored: Option<&WorkflowNames>,
    own: &[WorkflowRows],
) -> Result<WorkflowNames, Reject> {
    let Value::Object(map) = value else {
        return Err(invalid(path, "expected a workflow name by type"));
    };
    if !map.contains_key(DEFAULT) {
        return Err(invalid(&format!("{path}/{DEFAULT}"), "required"));
    }
    if map.len() > MAX_SECTIONS {
        return Err(invalid(path, "expected at most 200 types"));
    }
    let builtins = Workflow::builtins();
    let known = |ty: &str, name: &str| {
        let follows = stored.and_then(|s| s.get(ty).or_else(|| s.get(DEFAULT)));
        builtins.iter().any(|w| w.name() == name)
            || own.iter().any(|w| w.name == name)
            || follows.is_some_and(|w| w == name)
    };
    map.iter()
        .map(|(ty, name)| {
            let at = format!("{path}/{}", segment(ty));
            if !valid_name(ty) {
                return Err(invalid(&at, "expected a type name"));
            }
            match name.as_str() {
                Some(name) if known(ty, name) => Ok((ty.clone(), name.to_owned())),
                _ => Err(invalid(
                    &at,
                    "expected a built-in workflow or one of the project's",
                )),
            }
        })
        .collect()
}

/// The states cards move to as a plan's workflows change, by type and old state.
type Moves = BTreeMap<(String, String), String>;

/// Fits the cards, in `states` by type and state, into the workflows `next` gives their
/// types. A state stays when the new workflow has it in the same class; otherwise `map`
/// sends it to another one of that class. Returns those moves, and the types that do not
/// fit: `map` leaves out a state they need, or only one of the workflows records
/// decisions. `own` holds the project's workflows.
fn fitted(
    stored: &PlanWorkflowRows,
    own: &[WorkflowRows],
    next: &WorkflowNames,
    states: &[(String, String)],
    map: &BTreeMap<String, String>,
) -> Result<(Moves, BTreeSet<String>), Reject> {
    let bug = |m: String| bug(&m);
    let rows = std::iter::once(&stored.default).chain(stored.types.iter().map(|(_, r)| r));
    let rows: Vec<&WorkflowRows> = rows.chain(own).collect();
    let (mut moves, mut locked) = (Moves::new(), BTreeSet::new());
    for (ty, state) in states {
        let old = workflow_in(stored, ty).map_err(bug)?;
        let name = next.get(ty).or_else(|| next.get(DEFAULT));
        let name = name.ok_or_else(|| bug("a plan without a default workflow".into()))?;
        if name == old.name() {
            continue;
        }
        let new = match rows.iter().find(|r| r.name == *name) {
            Some(rows) => workflow_from(rows).map_err(bug)?,
            None => (Workflow::builtins().into_iter())
                .find(|w| w.name() == name)
                .ok_or_else(|| bug(format!("no workflow {name}")))?,
        };
        let records = |w: &Workflow| w.has_state_rule(RECORD_DECISION);
        if records(&old) != records(&new) {
            locked.insert(ty.clone());
        } else if !same_class(&old, state, &new, state) {
            let Some(to) = map.get(state).filter(|_| old.class_of(state).is_some()) else {
                locked.insert(ty.clone());
                continue;
            };
            if !same_class(&old, state, &new, to) {
                let path = format!("/state_map/{}", segment(state));
                let reason = format!("expected a state of {name} in the same class");
                return Err(invalid(&path, &reason));
            }
            moves.insert((ty.clone(), state.clone()), to.clone());
        }
    }
    Ok((moves, locked))
}

/// Refuses an entry of `map` that moves no card.
fn unused(moves: &Moves, map: &BTreeMap<String, String>) -> Result<(), Reject> {
    let used = |state: &String| moves.keys().any(|(_, from)| from == state);
    match map.keys().find(|s| !used(s)) {
        Some(state) => {
            let path = format!("/state_map/{}", segment(state));
            Err(invalid(&path, "no card needs to leave this state"))
        }
        None => Ok(()),
    }
}

/// Refuses new workflows that cards in the plan do not fit, with the moves of `map` (see
/// [`fitted`]), which it returns.
pub(super) fn check_workflows(
    snapshot: &Snapshot,
    next: &WorkflowNames,
    map: &BTreeMap<String, String>,
) -> Result<Moves, Reject> {
    let stored = snapshot.workflows.as_ref();
    let stored = stored.ok_or_else(|| bug("a plan edit without its workflows"))?;
    let own = &snapshot.project_workflows;
    let (moves, locked) = fitted(stored, own, next, &snapshot.plan_use.states, map)?;
    if !locked.is_empty() {
        return Err(reject(422, "workflow_locked", json!({ "types": locked })));
    }
    unused(&moves, map)?;
    Ok(moves)
}

/// Sets the scalar setting `key` (any but lanes, phases and links) of `next` to `value`,
/// checked at `prefix` then `/key`; other keys are left to the caller. A text equal to
/// the stored one is no change, checked or not, so stored data round-trips.
pub(super) fn scalar_setting(
    next: &mut PlanSettings,
    stored: &PlanDetail,
    key: &str,
    value: &Value,
    prefix: &str,
    own: &[WorkflowRows],
) -> Result<(), Reject> {
    let same = match key {
        "title" => same_text(Some(value), Some(&stored.row.title)),
        "lane_label" => same_text(Some(value), Some(&stored.lane_label)),
        "kicker" => same_text(Some(value), stored.kicker.as_deref()),
        "revision" => same_text(Some(value), stored.revision.as_deref()),
        "lede" => same_text(Some(value), stored.lede.as_deref()),
        "preamble" => same_text(Some(value), stored.preamble.as_deref()),
        "op_preamble" => same_text(Some(value), stored.op_preamble.as_deref()),
        _ => false,
    };
    if same {
        return Ok(());
    }
    let path = format!("{prefix}/{key}");
    match key {
        "title" => next.title = short_text(value, &path, false)?.unwrap_or_default(),
        "lane_label" => next.lane_label = short_text(value, &path, false)?.unwrap_or_default(),
        "kicker" => next.kicker = short_text(value, &path, true)?,
        "revision" => next.revision = short_text(value, &path, true)?,
        "lede" => next.lede = long_text(value, &path, MAX_LONG_TEXT)?,
        "preamble" => next.preamble = long_text(value, &path, MAX_LONG_TEXT)?,
        "op_preamble" => next.op_preamble = long_text(value, &path, MAX_LONG_TEXT)?,
        "workflows" => {
            next.workflows = workflows_setting(value, &path, Some(&stored.row.workflows), own)?;
        }
        _ => {}
    }
    Ok(())
}

/// The settings `next` changes from `stored`, sorted; a list is changed when it is set.
pub(super) fn changed_settings(next: &PlanSettings, stored: &PlanDetail) -> Vec<&'static str> {
    let mut changed: Vec<&'static str> = Vec::new();
    for (key, differs) in [
        ("title", next.title != stored.row.title),
        ("kicker", next.kicker != stored.kicker),
        ("lede", next.lede != stored.lede),
        ("revision", next.revision != stored.revision),
        ("workflows", next.workflows != stored.row.workflows),
        ("lane_label", next.lane_label != stored.lane_label),
        ("preamble", next.preamble != stored.preamble),
        ("op_preamble", next.op_preamble != stored.op_preamble),
        ("lanes", next.lanes.is_some()),
        ("phases", next.phases.is_some()),
        ("links", next.links.is_some()),
    ] {
        if differs {
            changed.push(key);
        }
    }
    changed.sort_unstable();
    changed
}

impl WriteLogic for PlanLogic {
    fn plan_reads(&self, base: &Base, request: &WriteRequest) -> ReadPlan {
        // A write refused before the body needs no reads.
        if base.auth.scope == Scope::Session || base.plan_archived {
            return ReadPlan::default();
        }
        let sent = body(request, &body_keys()).unwrap_or_default();
        let moves = sent.contains_key("state_map");
        ReadPlan {
            plan_edit: true,
            workflows: true,
            project_workflows: sent.contains_key("workflows"),
            placed_cards: moves.then_some(PlacedCards::Plan),
            ..ReadPlan::default()
        }
    }

    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        let base = &snapshot.base;
        if base.auth.scope == Scope::Session {
            return Err(reject(403, "out_of_scope", Value::Null));
        }
        if base.plan_archived {
            return Err(plan_archived());
        }
        let b = body(request, &body_keys())?;
        let stored = snapshot
            .plan
            .as_ref()
            .ok_or_else(|| bug("a plan edit without its plan"))?;
        let own = &snapshot.project_workflows;
        let mut next = stored_settings(stored);
        let map = state_map(b.get("state_map"))?;
        if b.contains_key("state_map") && !b.contains_key("workflows") {
            return Err(invalid("/state_map", "expected only with workflows"));
        }
        for (key, value) in &b {
            let path = format!("/{key}");
            match key.as_str() {
                "lanes" => next.lanes = Some(sections_of(value, &path, &stored.lanes)?),
                "phases" => next.phases = Some(sections_of(value, &path, &stored.phases)?),
                "links" => next.links = Some(links_of(value, &path, &stored.links)?),
                _ => scalar_setting(&mut next, stored, key, value, "", own)?,
            }
        }
        let current = stored.row.version;
        check_version(b.get("ifVersion"), current, true)?;
        // A list equal to the stored one is no change.
        if next.lanes.as_deref() == Some(&stored.lanes[..]) {
            next.lanes = None;
        }
        if next.phases.as_deref() == Some(&stored.phases[..]) {
            next.phases = None;
        }
        if next.links.as_deref() == Some(&stored.links[..]) {
            next.links = None;
        }
        let changed = changed_settings(&next, stored);
        let plan_use = &snapshot.plan_use;
        let to = match changed.contains(&"workflows") {
            true => check_workflows(snapshot, &next.workflows, &map)?,
            false => {
                unused(&Moves::new(), &map)?;
                Moves::new()
            }
        };
        for (path, edited, list, used) in [
            ("/lanes", &next.lanes, &stored.lanes, &plan_use.lanes),
            ("/phases", &next.phases, &stored.phases, &plan_use.phases),
        ] {
            let Some(edited) = edited else { continue };
            let keys = still_used(list, edited, used);
            if !keys.is_empty() {
                return Err(reject(
                    422,
                    "still_referenced",
                    json!({"path": path, "keys": keys}),
                ));
            }
        }
        if changed.is_empty() {
            // Nothing changes: no version, no event, only the receipt.
            return Ok(Decision {
                changes: vec![],
                status: 200,
                response: json!({ "version": current }),
                claim_hash: None,
            });
        }
        let id = stored.row.id;
        let project_id = base.auth.project_id;
        let mut payload = json!({ "op": "edit", "changed": changed });
        if !to.is_empty() {
            payload["state_map"] = json!(map);
        }
        let mut changes = vec![
            Change::EditPlan { id, settings: next },
            Change::Event(EventRow {
                kind: "plan".into(),
                project_id,
                plan_id: Some(id),
                payload: Some(payload),
                ..EventRow::default()
            }),
        ];
        let state = |c: &PlacedCard| to.get(&(c.type_name.clone(), c.state.clone())).cloned();
        let why = json!({"op": "state_map"});
        changes.extend(moves(&snapshot.placed_cards, state, project_id, &why));
        Ok(Decision {
            changes,
            status: 200,
            response: json!({ "version": current + 1 }),
            claim_hash: None,
        })
    }
}
