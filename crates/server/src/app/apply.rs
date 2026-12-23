//! Applying a plan file: the YAML a plan export writes, sent back to upsert the plan's
//! content in one write. The plan's settings, lanes, phases, links, plan-layer schemas,
//! cards, milestones, decisions with no card and findings are upserted by their natural
//! keys and never deleted; the project layer of the schemas is checked, not written.
//! Lanes, phases and links keep their stored order (a plan
//! edit reorders them). `?check=1` runs the same write and rolls it back, answering what
//! would change and the version it read.

mod cards;

use super::edit::EDITS;
use super::hooks::reads_groups;
use super::milestone;
use super::plan::{
    MAX_LINKS, MAX_SECTIONS, changed_settings, check_version, check_workflows, links_of, reject,
    same_text, scalar_setting, sections_of, stored_settings,
};
use super::plan_rows::{self, plan_of};
use super::project::{bug, invalid};
use super::reservation::number;
use super::schema::{TYPE, plan_layer, refused};
use super::status::segment;
use super::write::App;
use super::{decision, finding};
use crate::store::{
    Base, CardRow, Change, Decision, EventRow, NumberKey, Outcome, PlanDetail, PlanFinding,
    PlanMilestone, ReadPlan, Reject, SchemaRow, Section, Snapshot, StoreError, WriteLogic,
    WriteRequest, WriteStore,
};
use cardplan_core::module::{Operation, Registry, TypeConfig};
use cardplan_core::schema::{Layer, SchemaDef, check_project_change};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// The top-level keys a plan file may hold.
const KEYS: [&str; 11] = [
    "plan",
    "lanes",
    "phases",
    "links",
    "schemas",
    "project_schemas",
    "milestones",
    "decisions",
    "card_decisions",
    "findings",
    "cards",
];

/// The keys of the file's `plan`.
const PLAN_KEYS: [&str; 10] = [
    "project",
    "slug",
    "title",
    "workflows",
    "kicker",
    "lede",
    "revision",
    "lane_label",
    "preamble",
    "op_preamble",
];

/// The highest row number a file may give a new row, far below where adding the next
/// one could overflow.
const MAX_ORD: i64 = 1_000_000_000;

/// Applies the plan file in the body to the route's plan (owner); see [`ApplyLogic`].
/// Answers 200 with the plan's version and what changed.
pub async fn apply<S: WriteStore>(
    app: &App<S>,
    request: &WriteRequest,
    if_version: Option<i64>,
) -> Result<Outcome, StoreError> {
    app.write(
        request,
        &ApplyLogic {
            registry: app.registry(),
            check: false,
            if_version,
        },
    )
    .await
}

/// What applying the plan file in the body would change, written and rolled back:
/// answers 200 with what would change, or the refusal the write would get. No receipt is
/// kept.
pub async fn check<S: WriteStore>(
    app: &App<S>,
    request: &WriteRequest,
    if_version: Option<i64>,
) -> Result<Outcome, StoreError> {
    app.check(
        request,
        &ApplyLogic {
            registry: app.registry(),
            check: true,
            if_version,
        },
    )
    .await
}

/// Applying a plan file. Order: scope, archived plan, the file (YAML holding one
/// mapping of [`KEYS`]), its plan naming the route's, `ifVersion` when sent, the project
/// schemas it was written against, then the settings, lanes, phases and links, the
/// plan's schema layers (checked against the cards as stored, before the file's cards),
/// the cards (see [`cards`]; before the rows that name cards, so
/// those may name a card the file adds), the milestones, the decisions with no card and
/// the findings. A part the file leaves out is kept; within a part, each row
/// is upserted by its key (lanes and phases by `key`, links by `url`, schemas by name,
/// cards and milestones by `code`, decisions and findings by `ord`), and rows the file does not
/// hold are kept. A key a row leaves out keeps its stored value; a row equal to a stored one
/// pairs with it, and other links sharing a url pair up in order (see [`pairs`]). `card_decisions` is what the plan's cards recorded, which only the cards
/// change: a file's copy is not read. Nothing changes: no event, only the receipt.
pub struct ApplyLogic<'a> {
    /// The plugins registered at start, for schema names.
    pub registry: &'a Registry,
    /// Whether this is a check: the answer then holds the version read, not the one
    /// written.
    pub check: bool,
    /// The plan version the caller expects, when it sent one: another answers 409
    /// `version_conflict`.
    pub if_version: Option<i64>,
}

/// `r` with its detail's `path` under `prefix`.
fn under(prefix: &str, mut r: Reject) -> Reject {
    if let Some(Value::String(path)) = r.detail.get_mut("path") {
        *path = format!("{prefix}{path}");
    }
    // The paths of each field error too, so a client reading them finds the row.
    if let Some(Value::Array(errors)) = r.detail.get_mut("errors") {
        for e in errors {
            if let Some(Value::String(path)) = e.get_mut("path") {
                *path = format!("{prefix}{path}");
            }
        }
    }
    r
}

/// The file in the body: one YAML mapping of [`KEYS`].
fn file(request: &WriteRequest) -> Result<Map<String, Value>, Reject> {
    let text = std::str::from_utf8(&request.body)
        .map_err(|_| invalid("", "expected a YAML document in UTF-8"))?;
    // Only `true` and `false` are booleans, so `y`, `no` or `ON` stay text (a code or a
    // note) as YAML 1.2 reads them.
    let options = serde_saphyr::options! { strict_booleans: true };
    let parsed: Value = serde_saphyr::from_str_with_options(text, options)
        .map_err(|e| invalid("", &format!("expected one YAML document: {e}")))?;
    let Value::Object(mut m) = parsed else {
        return Err(invalid("", "expected a YAML mapping"));
    };
    if let Some(key) = m.keys().find(|k| !KEYS.contains(&k.as_str())) {
        return Err(invalid(&format!("/{}", segment(key)), "unknown field"));
    }
    // A part given as null is a part left out.
    m.retain(|_, v| !v.is_null());
    Ok(m)
}

/// The object at `path`, refusing keys not in `allowed`.
fn object<'v>(
    value: &'v Value,
    path: &str,
    allowed: &[&str],
) -> Result<&'v Map<String, Value>, Reject> {
    let Value::Object(m) = value else {
        return Err(invalid(path, "expected a mapping"));
    };
    if let Some(key) = m.keys().find(|k| !allowed.contains(&k.as_str())) {
        return Err(invalid(
            &format!("{path}/{}", segment(key)),
            "unknown field",
        ));
    }
    Ok(m)
}

/// The list at `path`.
fn list<'v>(value: &'v Value, path: &str) -> Result<&'v [Value], Reject> {
    match value {
        Value::Array(items) => Ok(items),
        _ => Err(invalid(path, "expected a list")),
    }
}

/// A row number of the plan at `path`: an integer from 1.
fn ord_of(value: Option<&Value>, path: &str) -> Result<i64, Reject> {
    value
        .and_then(Value::as_i64)
        .filter(|n| *n >= 1)
        .ok_or_else(|| invalid(path, "expected a whole number from 1"))
}

/// Cards as an export writes them for the owner: each card's code, or null for one that
/// is no longer a card of the project.
fn shown(cards: &[CardRow]) -> Value {
    cards
        .iter()
        .map(|(_, head)| match head {
            Some((code, _)) => Value::from(code.as_str()),
            None => Value::Null,
        })
        .collect()
}

/// The stored item each sent item stands for: a stored item equal to it, else the first
/// stored item with its key, that no other sent item took. A key held twice (links may
/// share a url) so pairs up in order, and a row sent as stored keeps its own place.
fn pairs<S, T>(
    stored: &[S],
    sent: &[T],
    equal: impl Fn(&S, &T) -> bool,
    same: impl Fn(&S, &T) -> bool,
) -> Vec<Option<usize>> {
    let mut taken = vec![false; stored.len()];
    let mut slots: Vec<Option<usize>> = sent
        .iter()
        .map(|item| {
            let slot = (0..stored.len()).find(|&i| !taken[i] && equal(&stored[i], item))?;
            taken[slot] = true;
            Some(slot)
        })
        .collect();
    for (item, slot) in sent.iter().zip(slots.iter_mut()) {
        if slot.is_none() {
            *slot = (0..stored.len()).find(|&i| !taken[i] && same(&stored[i], item));
            if let Some(i) = *slot {
                taken[i] = true;
            }
        }
    }
    slots
}

/// The list at `path` with each row's left-out keys taken from the stored row it stands
/// for (see [`pairs`]), named by `key`.
fn filled(
    value: &Value,
    path: &str,
    key: &str,
    stored: &[Map<String, Value>],
) -> Result<Value, Reject> {
    let mut items = list(value, path)?.to_vec();
    // Only a whole row equal to a stored one pairs with it first; a row that leaves keys
    // out pairs by its key.
    let equal = |s: &Map<String, Value>, item: &Value| item.as_object() == Some(s);
    let same =
        |s: &Map<String, Value>, item: &Value| item.get(key).is_some_and(|k| s.get(key) == Some(k));
    let slots = pairs(stored, &items, equal, same);
    for (item, slot) in items.iter_mut().zip(slots) {
        if let (Value::Object(m), Some(slot)) = (item, slot) {
            for (k, v) in &stored[slot] {
                m.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
    }
    Ok(Value::Array(items))
}

/// `stored` with each of `sent` put in place of the stored item it stands for (see
/// [`pairs`]), or added at the end; `None` when nothing changes.
fn upserted<T: Clone + PartialEq>(
    stored: &[T],
    sent: Vec<T>,
    same: impl Fn(&T, &T) -> bool,
) -> Option<Vec<T>> {
    let mut out = stored.to_vec();
    for (item, slot) in sent.iter().zip(pairs(stored, &sent, |s, i| s == i, same)) {
        match slot {
            Some(slot) => out[slot] = item.clone(),
            None => out.push(item.clone()),
        }
    }
    (out != stored).then_some(out)
}

/// A lane or phase as a file row.
fn section_row(s: &Section) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("key".into(), Value::from(s.key.as_str()));
    m.insert("title".into(), Value::from(s.title.as_str()));
    m.insert(
        "note".into(),
        s.note.as_deref().map_or(Value::Null, Value::from),
    );
    m
}

/// The file's plan, when it names one, must be `plan`: a file names its plan by
/// `project` and `slug`, and leaving either out names no other.
fn same_plan(plan: &PlanDetail, f: &Map<String, Value>) -> Result<(), Reject> {
    let Some(sent) = f.get("plan") else {
        return Ok(());
    };
    let sent = object(sent, "/plan", &PLAN_KEYS)?;
    for (key, stored) in [("project", &plan.row.project), ("slug", &plan.row.slug)] {
        if sent
            .get(key)
            .is_some_and(|v| !v.is_null() && v.as_str() != Some(stored))
        {
            return Err(invalid(
                &format!("/plan/{key}"),
                "expected the plan the request names",
            ));
        }
    }
    Ok(())
}

/// What a write changes, as the answer lists it.
#[derive(Default)]
struct Diff {
    plan: Vec<&'static str>,
    schemas: Vec<String>,
    milestones_added: Vec<String>,
    milestones_changed: Vec<String>,
    decisions_added: Vec<i64>,
    decisions_superseded: Vec<i64>,
    findings_added: Vec<i64>,
    findings_changed: Vec<i64>,
    cards_added: Vec<String>,
    cards_changed: Vec<String>,
    /// Numbers reserved for the file's cards, `{card, namespace, value}`.
    cards_reserved: Vec<Value>,
}

impl Diff {
    fn json(&self) -> Value {
        json!({
            "plan": self.plan,
            "schemas": self.schemas,
            "milestones": {"added": self.milestones_added, "changed": self.milestones_changed},
            "decisions": {"added": self.decisions_added, "superseded": self.decisions_superseded},
            "findings": {"added": self.findings_added, "changed": self.findings_changed},
            "cards": {
                "added": self.cards_added,
                "changed": self.cards_changed,
                "reserved": self.cards_reserved,
            },
        })
    }

    /// The parts of the plan that change, sorted; cards are not plan parts (each changed
    /// card has its own event).
    fn parts(&self) -> Vec<&'static str> {
        let mut parts = self.plan.clone();
        for (part, changed) in [
            ("schemas", !self.schemas.is_empty()),
            (
                "milestones",
                !(self.milestones_added.is_empty() && self.milestones_changed.is_empty()),
            ),
            (
                "decisions",
                !(self.decisions_added.is_empty() && self.decisions_superseded.is_empty()),
            ),
            (
                "findings",
                !(self.findings_added.is_empty() && self.findings_changed.is_empty()),
            ),
        ] {
            if changed {
                parts.push(part);
            }
        }
        parts.sort_unstable();
        parts
    }
}

/// The changes being decided, and how many of them raise the plan's version.
struct Out {
    changes: Vec<Change>,
    bumps: i64,
    diff: Diff,
}

/// The project's own schema layers must hold what the file's `project_schemas` holds:
/// the same definition or a compatible superset of it, and for the type settings, every
/// type of the file with the same schemas, modules, `handled_by` and finish targets.
/// Versions and preambles are not compared. Anything else is 422 `schema_mismatch`,
/// listing each difference.
fn check_project_schemas(snapshot: &Snapshot, value: &Value) -> Result<(), Reject> {
    let Value::Object(sent) = value else {
        return Err(invalid("/project_schemas", "expected a mapping"));
    };
    let mut mismatches = Vec::new();
    for (name, entry) in sent {
        let path = format!("/project_schemas/{}", segment(name));
        let entry = object(entry, &path, &["version", "body"])?;
        if entry
            .get("version")
            .is_some_and(|v| !v.is_null() && !v.is_i64())
        {
            return Err(invalid(&format!("{path}/version"), "expected a version"));
        }
        let body = entry
            .get("body")
            .ok_or_else(|| invalid(&format!("{path}/body"), "required"))?;
        let Some(stored) = snapshot
            .schemas
            .iter()
            .find(|r| r.plan_id.is_none() && &r.name == name)
        else {
            mismatches.push(json!({"name": name, "reason": "missing"}));
            continue;
        };
        if stored.body == *body {
            continue;
        }
        if name == TYPE {
            let sent = TypeConfig::parse(body, &[])
                .map_err(|e| invalid(&format!("{path}/body"), &e.to_string()))?;
            // Stored settings may no longer pass today's rules: a mismatch, not a fault.
            let Ok(held) = TypeConfig::parse(&stored.body, &[]) else {
                mismatches.push(json!({"name": name, "reason": "stored layer does not parse"}));
                continue;
            };
            // Lists are compared as sets: their order means nothing.
            let set = |v: &[String]| v.iter().cloned().collect::<BTreeSet<_>>();
            let targets = |v: &Option<Vec<String>>| v.as_deref().map(set);
            for (ty, def) in sent.iter() {
                let differs = match held.get(ty) {
                    None => Some("missing"),
                    Some(h)
                        if set(&h.schemas) != set(&def.schemas)
                            || set(&h.modules) != set(&def.modules)
                            || h.handled_by != def.handled_by
                            || targets(&h.finish_targets) != targets(&def.finish_targets) =>
                    {
                        Some("differs")
                    }
                    Some(_) => None,
                };
                if let Some(reason) = differs {
                    mismatches.push(json!({"name": name, "type": ty, "reason": reason}));
                }
            }
            continue;
        }
        let sent = SchemaDef::parse(body, Layer::Project, &[])
            .map_err(|e| invalid(&format!("{path}/body"), &e.to_string()))?;
        let Ok(held) = SchemaDef::parse(&stored.body, Layer::Project, &[]) else {
            mismatches.push(json!({"name": name, "reason": "stored layer does not parse"}));
            continue;
        };
        if let Err(e) = check_project_change(name, Some(&sent), &held, &[]) {
            let r = refused(e, &snapshot.plans);
            let issues = match r.detail.get("issues") {
                Some(issues) => issues.clone(),
                None => json!([{ "reason": r.code }]),
            };
            mismatches.push(json!({"name": name, "reason": "incompatible", "issues": issues}));
        }
    }
    if mismatches.is_empty() {
        Ok(())
    } else {
        Err(reject(
            422,
            "schema_mismatch",
            json!({ "mismatches": mismatches }),
        ))
    }
}

impl ApplyLogic<'_> {
    /// The plan's settings, lanes, phases and links. Lanes the file adds are known to the
    /// milestones that follow, through `work`.
    fn settings(
        &self,
        work: &mut Snapshot,
        plan: &PlanDetail,
        f: &Map<String, Value>,
        out: &mut Out,
    ) -> Result<(), Reject> {
        let empty = Map::new();
        let own = &work.project_workflows.clone();
        let sent = match f.get("plan") {
            Some(v) => object(v, "/plan", &PLAN_KEYS)?,
            None => &empty,
        };
        let mut next = stored_settings(plan);
        for (key, value) in sent {
            match value {
                // An apply deletes no row: a type the file leaves out keeps its workflow.
                Value::Object(sent) if key == "workflows" => {
                    let mut all: Map<String, Value> = (plan.row.workflows.iter())
                        .map(|(ty, name)| (ty.clone(), Value::from(name.as_str())))
                        .collect();
                    all.extend(sent.clone());
                    scalar_setting(&mut next, plan, key, &Value::Object(all), "/plan", own)?;
                }
                _ => scalar_setting(&mut next, plan, key, value, "/plan", own)?,
            }
        }
        let key_of = |a: &Section, b: &Section| a.key == b.key;
        for (part, stored, slot) in [
            ("lanes", &plan.lanes, &mut next.lanes),
            ("phases", &plan.phases, &mut next.phases),
        ] {
            if let Some(v) = f.get(part) {
                let path = format!("/{part}");
                let rows: Vec<_> = stored.iter().map(section_row).collect();
                let v = filled(v, &path, "key", &rows)?;
                *slot = upserted(stored, sections_of(&v, &path, stored)?, key_of);
            }
        }
        if let Some(v) = f.get("links") {
            let rows: Vec<_> = plan
                .links
                .iter()
                .map(|(label, url)| {
                    Map::from_iter([
                        ("label".to_owned(), Value::from(label.as_str())),
                        ("url".to_owned(), Value::from(url.as_str())),
                    ])
                })
                .collect();
            let v = filled(v, "/links", "url", &rows)?;
            next.links = upserted(&plan.links, links_of(&v, "/links", &plan.links)?, |a, b| {
                a.1 == b.1
            });
        }
        for (path, len, max) in [
            ("/lanes", next.lanes.as_ref().map(Vec::len), MAX_SECTIONS),
            ("/phases", next.phases.as_ref().map(Vec::len), MAX_SECTIONS),
            ("/links", next.links.as_ref().map(Vec::len), MAX_LINKS),
        ] {
            if len.is_some_and(|n| n > max) {
                return Err(invalid(
                    path,
                    &format!("the plan would hold more than {max} items"),
                ));
            }
        }
        let changed = changed_settings(&next, plan);
        // A file that holds cards counts: new ones would start in the old workflows.
        let adds_cards = f
            .get("cards")
            .and_then(Value::as_array)
            .is_some_and(|c| !c.is_empty());
        if changed.contains(&"workflows") {
            if adds_cards {
                let message = "a file with cards does not change the plan's workflows; change them first, without cards";
                return Err(reject(422, "workflow_locked", json!({"message": message})));
            }
            check_workflows(work, &next.workflows, &BTreeMap::new())?;
        }
        if let Some(lanes) = &next.lanes {
            work.lanes = lanes.iter().map(|s| s.key.clone()).collect();
        }
        if let Some(phases) = &next.phases {
            work.phases = phases.iter().map(|s| s.key.clone()).collect();
        }
        if !changed.is_empty() {
            out.changes.push(Change::EditPlan {
                id: plan.row.id,
                settings: next,
            });
            out.bumps += 1;
            out.diff.plan = changed;
        }
        Ok(())
    }

    /// The plan's own schema layers: the data schemas by name, then the type settings,
    /// each checked as a schema write against the layers written before it.
    fn schemas(
        &self,
        work: &mut Snapshot,
        request: &WriteRequest,
        plan: &PlanDetail,
        value: &Value,
        out: &mut Out,
    ) -> Result<(), Reject> {
        let Value::Object(sent) = value else {
            return Err(invalid("/schemas", "expected a mapping"));
        };
        let mut names: Vec<&String> = sent.keys().collect();
        names.sort_by_key(|n| (n.as_str() == TYPE, n.as_str()));
        for name in names {
            let path = format!("/schemas/{}", segment(name));
            let entry = object(&sent[name], &path, &["version", "body"])?;
            let body = entry
                .get("body")
                .ok_or_else(|| invalid(&format!("{path}/body"), "required"))?;
            // The version the file read; left out or null for a layer it adds.
            let read = match entry.get("version") {
                None | Some(Value::Null) => 0,
                Some(v) => v
                    .as_i64()
                    .ok_or_else(|| invalid(&format!("{path}/version"), "expected a version"))?,
            };
            let stored = work
                .schemas
                .iter()
                .find(|r| r.plan_id == Some(plan.row.id) && &r.name == name);
            if stored.is_some_and(|r| r.body == *body) {
                continue;
            }
            // A layer changed since the file read it is not written over: the plan's
            // `ifVersion` does not cover schema layers, their own versions do.
            let held = stored.map_or(0, |r| r.version);
            if read != held {
                return Err(reject(
                    409,
                    "version_conflict",
                    json!({ "schema": name, "versions": { "schema": held } }),
                ));
            }
            let version = held + 1;
            let put = plan_layer(self.registry, work, request, &plan.row.slug, name, body)
                .map_err(|mut r| {
                    // Name the layer: the schema write's issue paths are paths of the
                    // schema's fields, inside it.
                    match &mut r.detail {
                        Value::Object(detail) => {
                            detail.insert("schema".into(), Value::from(name.as_str()));
                        }
                        detail => *detail = json!({ "schema": name }),
                    }
                    r
                })?;
            out.changes.extend(put.changes);
            work.schemas
                .retain(|r| !(r.plan_id == Some(plan.row.id) && &r.name == name));
            work.schemas.push(SchemaRow {
                name: name.clone(),
                plan_id: Some(plan.row.id),
                body: body.clone(),
                version,
            });
            out.diff.schemas.push(name.clone());
        }
        Ok(())
    }

    /// The milestones, by code.
    fn milestones(
        &self,
        work: &Snapshot,
        plan: &PlanDetail,
        value: &Value,
        out: &mut Out,
    ) -> Result<(), Reject> {
        let mut next_id = work
            .next_milestone_id
            .ok_or_else(|| bug("no next milestone id"))?;
        let stored_by_code: HashMap<&str, &PlanMilestone> = work
            .plan_milestones
            .iter()
            .map(|m| (m.code.as_str(), m))
            .collect();
        let mut seen = HashSet::new();
        for (i, item) in list(value, "/milestones")?.iter().enumerate() {
            let at = format!("/milestones/{i}");
            let b = object(item, &at, &["code", "title", "body", "lane", "deps"])?;
            let code = milestone::code_of(b.get("code")).map_err(|r| under(&at, r))?;
            if !seen.insert(code.clone()) {
                return Err(invalid(&format!("{at}/code"), "given twice"));
            }
            let stored = stored_by_code.get(code.as_str()).copied();
            let mut b = b.clone();
            // The stored cards as the export writes them, a card that left the project
            // as null, are no change.
            if let Some(stored) = stored
                && b.get("deps").is_some_and(|v| *v == shown(&stored.deps))
            {
                b.remove("deps");
            }
            let mut m = milestone::fields(work, &b, stored).map_err(|r| under(&at, r))?;
            let Some(stored) = stored else {
                m.id = next_id;
                next_id += 1;
                out.diff.milestones_added.push(m.code.clone());
                out.changes.push(milestone::put(true, plan.row.id, m, true));
                out.bumps += 1;
                continue;
            };
            let ids = |m: &PlanMilestone| m.deps.iter().map(|(id, _)| *id).collect::<Vec<_>>();
            let deps = ids(&m) != ids(stored);
            if !deps && m.title == stored.title && m.body == stored.body && m.lane == stored.lane {
                continue;
            }
            out.diff.milestones_changed.push(m.code.clone());
            out.changes
                .push(milestone::put(false, plan.row.id, m, deps));
            out.bumps += 1;
        }
        Ok(())
    }

    /// The decisions with no card, by number. A stored one never changes; a file may
    /// only point one that is not superseded yet at its successor.
    fn decisions(
        &self,
        work: &Snapshot,
        plan: &PlanDetail,
        value: &Value,
        out: &mut Out,
    ) -> Result<(), Reject> {
        let stored = work.plan_decisions.as_deref().unwrap_or_default();
        let mut next_id = work
            .next_decision_id
            .ok_or_else(|| bug("no next decision id"))?;
        // Every decision of the plan as the write leaves it: number to (id, successor's
        // number).
        let ord_of_id: HashMap<i64, i64> = stored.iter().map(|d| (d.id, d.ord)).collect();
        let mut chain: BTreeMap<i64, (i64, Option<i64>)> = stored
            .iter()
            .map(|d| {
                let by = d.superseded_by.and_then(|id| ord_of_id.get(&id).copied());
                (d.ord, (d.id, by))
            })
            .collect();
        let mut adds = Vec::new();
        // (path, number, successor's number) of each successor the file sets.
        let mut links: Vec<(String, i64, i64)> = Vec::new();
        let mut seen = HashSet::new();
        for (i, item) in list(value, "/decisions")?.iter().enumerate() {
            let at = format!("/decisions/{i}");
            let b = object(
                item,
                &at,
                &["ord", "title", "body", "ref", "decided_at", "superseded_by"],
            )?;
            let ord = ord_of(b.get("ord"), &format!("{at}/ord"))?;
            if !seen.insert(ord) {
                return Err(invalid(&format!("{at}/ord"), "given twice"));
            }
            let by_path = format!("{at}/superseded_by");
            let by = match b.get("superseded_by") {
                None => None,
                Some(Value::Null) => Some(None),
                Some(v) => Some(Some(ord_of(Some(v), &by_path)?)),
            };
            match stored.iter().find(|d| d.ord == ord) {
                Some(d) if d.card.is_some() => {
                    // A decision a card recorded is locked, as for a supersede.
                    return Err(reject(
                        422,
                        "decision_locked",
                        json!({ "card": true, "path": at }),
                    ));
                }
                Some(d) => {
                    // Text equal to the stored text is no change; other text is read as
                    // an add would read it (trimmed, refused when invalid), so a file
                    // applies twice alike.
                    let same = |key: &str, held: Option<&str>| -> Result<bool, Reject> {
                        let Some(v) = b.get(key) else {
                            return Ok(true);
                        };
                        if same_text(Some(v), held) {
                            return Ok(true);
                        }
                        let read = match key {
                            "title" => decision::title_of(Some(v)).map(Some),
                            "body" => decision::body_of(Some(v)).map(Some),
                            _ => decision::reference_of(Some(v)),
                        };
                        Ok(read.map_err(|r| under(&at, r))?.as_deref() == held)
                    };
                    let held_by = chain.get(&ord).and_then(|(_, by)| *by);
                    let locked = !same("title", Some(&d.title))?
                        || !same("body", Some(&d.body))?
                        || !same("ref", d.reference.as_deref())?
                        || matches!(by, Some(new) if held_by.is_some() && new != held_by);
                    if locked {
                        return Err(reject(422, "decision_locked", json!({ "path": at })));
                    }
                    if let (Some(Some(new)), None) = (by, held_by) {
                        links.push((by_path, ord, new));
                    }
                }
                None if ord > MAX_ORD => {
                    return Err(invalid(
                        &format!("{at}/ord"),
                        &format!("expected at most {MAX_ORD} for a new decision"),
                    ));
                }
                None => {
                    let title = decision::title_of(b.get("title")).map_err(|r| under(&at, r))?;
                    let body = decision::body_of(b.get("body")).map_err(|r| under(&at, r))?;
                    let reference =
                        decision::reference_of(b.get("ref")).map_err(|r| under(&at, r))?;
                    chain.insert(ord, (next_id, None));
                    adds.push(Change::AddDecision {
                        id: next_id,
                        plan_id: plan.row.id,
                        ord,
                        title,
                        body,
                        reference,
                        supersedes: None,
                    });
                    next_id += 1;
                    out.diff.decisions_added.push(ord);
                    if let Some(Some(new)) = by {
                        links.push((by_path, ord, new));
                    }
                }
            }
        }
        let mut linked = Vec::new();
        for (path, ord, by) in &links {
            if *by == *ord || !chain.contains_key(by) {
                return Err(invalid(
                    path,
                    "expected the number of another decision of the plan",
                ));
            }
            if let Some(entry) = chain.get_mut(ord) {
                entry.1 = Some(*by);
            }
        }
        for (path, ord, by) in &links {
            // Each step moves to a decision of the plan, so a chain longer than the
            // plan's decisions has a loop of its own; stop there.
            let mut next = Some(*by);
            for _ in 0..chain.len() {
                match next {
                    Some(n) if n == *ord => {
                        return Err(invalid(
                            path,
                            "that decision is superseded, through its successors, by this one",
                        ));
                    }
                    Some(n) => next = chain.get(&n).and_then(|(_, by)| *by),
                    None => break,
                }
            }
            let id = chain[ord].0;
            let by = chain[by].0;
            linked.push(Change::LinkDecision {
                id,
                plan_id: plan.row.id,
                by,
            });
            out.diff.decisions_superseded.push(*ord);
        }
        // Checked once the successors are known to be valid.
        // A supersede is never undone, so it is made only against the version read.
        if !links.is_empty() && self.if_version.is_none() {
            return Err(invalid(
                "?ifVersion",
                "required when the file sets a decision's successor",
            ));
        }
        out.bumps += i64::try_from(adds.len() + linked.len()).unwrap_or(i64::MAX);
        out.changes.extend(adds);
        out.changes.extend(linked);
        Ok(())
    }

    /// The findings, by number.
    fn findings(
        &self,
        work: &Snapshot,
        plan: &PlanDetail,
        value: &Value,
        out: &mut Out,
    ) -> Result<(), Reject> {
        let mut next_id = work
            .next_finding_id
            .ok_or_else(|| bug("no next finding id"))?;
        let stored_by_ord: HashMap<i64, &PlanFinding> =
            work.plan_findings.iter().map(|f| (f.ord, f)).collect();
        let mut seen = HashSet::new();
        for (i, item) in list(value, "/findings")?.iter().enumerate() {
            let at = format!("/findings/{i}");
            let b = object(item, &at, &["ord", "item", "result", "said", "card"])?;
            let ord = ord_of(b.get("ord"), &format!("{at}/ord"))?;
            if !seen.insert(ord) {
                return Err(invalid(&format!("{at}/ord"), "given twice"));
            }
            let stored = stored_by_ord.get(&ord).copied();
            if stored.is_none() && ord > MAX_ORD {
                return Err(invalid(
                    &format!("{at}/ord"),
                    &format!("expected at most {MAX_ORD} for a new finding"),
                ));
            }
            let mut b = b.clone();
            // A stored card that left the project, written as null, is no change.
            if let Some(stored) = stored
                && let Some(card) = &stored.card
                && b.get("card") == Some(&shown(std::slice::from_ref(card))[0])
            {
                b.remove("card");
            }
            let (item, result, said, card) =
                finding::fields(work, &b, stored).map_err(|r| under(&at, r))?;
            let Some(stored) = stored else {
                out.changes.push(Change::PutFinding {
                    insert: true,
                    id: next_id,
                    plan_id: plan.row.id,
                    ord,
                    item,
                    result,
                    said,
                    card: Some(card),
                });
                next_id += 1;
                out.bumps += 1;
                out.diff.findings_added.push(ord);
                continue;
            };
            let held_card = stored.card.as_ref().map(|(id, _)| *id);
            if item == stored.item
                && result == stored.result
                && said == stored.said
                && card == held_card
            {
                continue;
            }
            out.changes.push(Change::PutFinding {
                insert: false,
                id: stored.id,
                plan_id: plan.row.id,
                ord,
                item,
                result,
                said,
                // The stored card is kept, not written again, unless the file changes it.
                card: (card != held_card).then_some(card),
            });
            out.bumps += 1;
            out.diff.findings_changed.push(ord);
        }
        Ok(())
    }
}

impl WriteLogic for ApplyLogic<'_> {
    fn plan_reads(&self, base: &Base, request: &WriteRequest) -> ReadPlan {
        // What only cards need is read only for a file that holds some; a file that
        // doesn't parse is refused by `decide`.
        let f = file(request).ok();
        let cards = f.as_ref().is_some_and(|f| {
            f.get("cards")
                .and_then(Value::as_array)
                .is_some_and(|c| !c.is_empty())
        });
        let workflows =
            (f.as_ref().and_then(|f| f.get("plan"))).is_some_and(|p| p.get("workflows").is_some());
        // The numbers the cards name, to find the ones taken already.
        let numbers = f
            .as_ref()
            .and_then(|f| f.get("cards"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|c| c.get("reserved").and_then(Value::as_array))
            .flatten()
            .filter_map(|n| {
                let namespace = n.get("namespace")?.as_str()?.to_owned();
                let (_, key) = number(n.get("value")?.as_str()?)?;
                Some(NumberKey { namespace, key })
            })
            .collect::<Vec<_>>();
        // Each once: a holder is read per number.
        let mut numbers = numbers;
        numbers.sort_by(|a, b| (&a.namespace, &a.key).cmp(&(&b.namespace, &b.key)));
        numbers.dedup();
        plan_rows::reads(
            base,
            ReadPlan {
                plan_edit: true,
                plan_milestones: true,
                plan_findings: true,
                plan_decisions: true,
                groups: cards
                    && (reads_groups(self.registry, &[Operation::Create])
                        || reads_groups(self.registry, &EDITS)),
                project_cards: true,
                project_plans: true,
                next_card_id: cards,
                workflows: true,
                project_workflows: workflows,
                decisions: cards,
                plan_reserved: cards,
                plan_recorded: cards,
                archived_plans: cards,
                numbers,
                ..ReadPlan::default()
            },
        )
    }

    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        let plan = plan_of(snapshot)?;
        let f = file(request)?;
        same_plan(plan, &f)?;
        if let Some(n) = self.if_version {
            check_version(Some(&json!({ "plan": n })), plan.row.version, false)?;
        }
        if let Some(v) = f.get("project_schemas") {
            check_project_schemas(snapshot, v)?;
        }
        let mut work = snapshot.clone();
        work.lanes = plan.lanes.iter().map(|s| s.key.clone()).collect();
        work.phases = plan.phases.iter().map(|s| s.key.clone()).collect();
        let mut out = Out {
            changes: Vec::new(),
            bumps: 0,
            diff: Diff::default(),
        };
        self.settings(&mut work, plan, &f, &mut out)?;
        if let Some(v) = f.get("schemas") {
            self.schemas(&mut work, request, plan, v, &mut out)?;
        }
        if let Some(v) = f.get("cards") {
            let project = request.route.project.as_deref().unwrap_or_default();
            let added = cards::cards(self.registry, &work, request, plan, project, v, &mut out)?;
            work.cards.extend(added);
        }
        if let Some(v) = f.get("milestones") {
            self.milestones(&work, plan, v, &mut out)?;
        }
        if let Some(v) = f.get("decisions") {
            self.decisions(&work, plan, v, &mut out)?;
        }
        if let Some(v) = f.get("findings") {
            self.findings(&work, plan, v, &mut out)?;
        }
        let parts = out.diff.parts();
        let changes = out.diff.json();
        if !parts.is_empty() {
            // Each card has its own event, so the plan's lists only plan rows.
            let mut rows = changes.clone();
            if let Some(r) = rows.as_object_mut() {
                r.remove("cards");
            }
            out.changes.push(Change::Event(EventRow {
                kind: "plan".into(),
                project_id: snapshot.base.auth.project_id,
                plan_id: Some(plan.row.id),
                payload: Some(json!({"op": "apply", "changed": parts, "rows": rows})),
                ..EventRow::default()
            }));
        }
        // Each event of the write gets its own place in it.
        let events = out.changes.iter_mut().filter_map(|c| match c {
            Change::Event(e) => Some(e),
            _ => None,
        });
        for (seq, event) in (0..).zip(events) {
            event.seq = seq;
        }
        // A check answers the version it read, for an apply to send as `ifVersion`.
        let response = match self.check {
            true => json!({"version": plan.row.version, "changes": changes}),
            false => json!({"version": plan.row.version + out.bumps, "changes": changes}),
        };
        Ok(Decision {
            changes: out.changes,
            status: 200,
            response,
            claim_hash: None,
        })
    }
}
