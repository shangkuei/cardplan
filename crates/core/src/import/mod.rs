//! Importing an artifact snapshot: the field mapping from a plan page's fixed snapshot
//! to cardplan's type settings, data schema, plans and cards. Pure: the server checks
//! the result against the store and writes it in one transaction.
//!
//! A snapshot is one JSON object:
//!
//! ```json
//! {"format": "cardplan-artifact-snapshot/1", "project": "demo", "schema": "demo",
//!  "shape": "database", "source": {},
//!  "plans": [{"slug": "main", "title": "…", "revision": "r1",
//!             "lanes": [{"key": "ui", "title": "…", "note": "…"}], "phases": [],
//!             "decisions": [{"title": "…", "body": "…"}],
//!             "collections": {"cards": [], "status": [], "meta": []}}]}
//! ```
//!
//! `shape` names where the page keeps its cards: `database` (collections `cards`,
//! `status` and `meta`, one document each as the artifact database lists it). `lanes`,
//! `phases` and `decisions` are what the export took from the page itself. `source`
//! describes where the snapshot came from and is not imported.
//!
//! Anything the mapping does not know refuses the whole snapshot ([`Issue`]); anything
//! it maps but a person should look at is listed for review ([`Review`]).
//! Project and plan slugs, titles, lane and phase keys and text lengths are left to the
//! server, which checks them with the rules its other writes use.

mod database;
pub mod time;

use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

use crate::module::NOTE_MAX_LENGTH;
use crate::schema::{Layer, SchemaDef, check_schema_name, token};
use crate::workflow::{PlanWorkflows, Workflow};

/// The `format` a snapshot declares.
pub const FORMAT: &str = "cardplan-artifact-snapshot/1";

/// A snapshot mapped onto cardplan, ready for the server to check and write.
#[derive(Debug, Clone, PartialEq)]
pub struct Import {
    /// The project slug the snapshot is for.
    pub project: String,
    /// The name of the project data schema every imported type applies.
    pub schema: String,
    /// The project's type settings (`schema put type` body).
    pub types: Value,
    /// The data schema's project layer definition.
    pub definition: Value,
    /// The plans, in snapshot order.
    pub plans: Vec<PlanImport>,
    /// What a person should check, grouped by plan; within a plan, items come in the
    /// order the mapping finds them, not strictly in snapshot order.
    pub review: Vec<Review>,
}

/// One plan of a snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanImport {
    pub slug: String,
    pub title: String,
    pub revision: Option<String>,
    /// The built-in workflows its cards follow.
    pub workflows: PlanWorkflows,
    pub preamble: Option<String>,
    pub op_preamble: Option<String>,
    /// Lanes in board order.
    pub lanes: Vec<Section>,
    /// Phases in board order.
    pub phases: Vec<Section>,
    /// Decisions with no source card, in order.
    pub decisions: Vec<DecisionImport>,
    /// Cards in source order.
    pub cards: Vec<CardImport>,
}

/// A lane or phase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub key: String,
    pub title: String,
    pub note: Option<String>,
}

/// A decision with no source card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionImport {
    pub title: String,
    pub body: String,
}

/// One card with its status. Card references are codes of the snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct CardImport {
    pub code: String,
    pub title: String,
    /// `type.name`.
    pub type_name: String,
    /// `plan.lane`.
    pub lane: Option<String>,
    /// `plan.phase`.
    pub phase: Option<String>,
    /// `plan.order`, from 1: the card's place in the order the page shows its cards,
    /// by code (letters, then the number they end in: `S2` before `S10`).
    pub order: i64,
    /// The card document's place in the snapshot's `cards` collection, from 0, so
    /// the server can point at it.
    pub index: usize,
    /// Start links, in source order, each once.
    pub deps: Vec<String>,
    /// `lifecycle.merged_into`.
    pub merged_into: Option<String>,
    /// The data schema's values.
    pub data: Map<String, Value>,
    /// The state; `None` when the source has no status for the card, so it starts in
    /// the workflow's initial state.
    pub state: Option<String>,
    /// The note, at most [`NOTE_MAX_LENGTH`] characters.
    pub note: String,
    /// When the status last changed (or, without a status, the card), UTC with
    /// milliseconds: the status event's time and `audit.updated_at`. `None` when the
    /// source gives no readable time (listed for review as `time_missing`); the server
    /// then uses the time of the import.
    pub at: Option<String>,
}

/// Something mapped that a person should check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Review {
    /// JSON Pointer into the snapshot.
    pub path: String,
    /// The plan's slug.
    pub plan: String,
    /// The card code, when it is about one.
    pub card: Option<String>,
    /// Why, as a stable code: one of [`Review::REASONS`].
    pub reason: &'static str,
    /// What was found and what the import did with it.
    pub detail: String,
}

impl Review {
    /// Every reason a review item may carry.
    pub const REASONS: [&'static str; 10] = [
        "dropped",
        "lane_untitled",
        "phase_untitled",
        "lane_added",
        "phase_added",
        "near_duplicate",
        "not_a_url",
        "status_missing",
        "time_fallback",
        "time_missing",
    ];
}

/// Why a snapshot cannot be imported as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    /// JSON Pointer into the snapshot.
    pub path: String,
    /// `unknown` (a key or value the mapping does not know), `required`, `invalid`
    /// (wrong type or form, and links the store refuses: a card pointing at itself,
    /// merges that loop, start links that form a cycle), `duplicate` (a plan slug, card
    /// code, lane or phase key, or document id given twice; card codes are unique in a
    /// project), `unknown_card` (a reference to no card document of the snapshot) or
    /// `too_long`.
    pub reason: &'static str,
    /// What was found, when it helps.
    pub detail: Option<String>,
}

/// Maps a snapshot. `plugins` names the server's plugins, whose names the data schema
/// may not take.
pub fn map(snapshot: &Value, plugins: &[&str]) -> Result<Import, Vec<Issue>> {
    let mut cx = Cx::default();
    let Some(root) = cx.object(snapshot, "") else {
        return Err(cx.issues);
    };
    cx.keys(
        root,
        "",
        &["format", "project", "schema", "shape", "source", "plans"],
    );
    match root.get("format") {
        Some(Value::String(f)) if f == FORMAT => {}
        None | Some(Value::Null) => cx.issue("/format", "required", None),
        Some(Value::String(_)) => {
            cx.issue("/format", "unknown", Some(format!("expected {FORMAT}")));
        }
        Some(_) => cx.issue("/format", "invalid", Some("a string".into())),
    }
    let project = cx.required_string(root, "", "project").unwrap_or_default();
    let schema = cx.required_string(root, "", "schema").unwrap_or_default();
    if !schema.is_empty() && check_schema_name(&schema, plugins).is_err() {
        cx.issue(
            "/schema",
            "invalid",
            Some("a lowercase letter, then lowercase letters, digits or _, not a built-in or plugin name".into()),
        );
    }
    let shape = match cx.required_string(root, "", "shape").as_deref() {
        Some("database") => true,
        Some(other) => {
            cx.issue("/shape", "unknown", Some(other.to_owned()));
            false
        }
        None => false,
    };
    match root.get("source") {
        None | Some(Value::Null | Value::Object(_)) => {}
        Some(_) => cx.issue("/source", "invalid", Some("an object".into())),
    }
    let plans = match root.get("plans") {
        Some(Value::Array(p)) if !p.is_empty() => p.as_slice(),
        Some(v) if !v.is_null() => {
            cx.issue("/plans", "invalid", Some("a non-empty array".into()));
            &[]
        }
        _ => {
            cx.issue("/plans", "required", None);
            &[]
        }
    };
    if !shape {
        return Err(cx.issues);
    }
    let mut mapped = Vec::new();
    for (i, plan) in plans.iter().enumerate() {
        let at = format!("/plans/{i}");
        if let Some(p) = cx.plan(plan, &at) {
            mapped.push((i, p));
        }
    }
    cx.check_unique(&mapped);
    cx.check_references(&mapped);
    if !cx.issues.is_empty() {
        return Err(cx.issues);
    }
    let mut mapped: Vec<PlanImport> = mapped.into_iter().map(|(_, p)| p).collect();
    database::follow_pr_workflow(&mut mapped);
    let (types, definition) = database::settings(&schema, &mapped);
    // The data schema's field names must not be the server's plugins' names either.
    if let Err(e) = SchemaDef::parse(&definition, Layer::Project, plugins) {
        cx.issue(
            "/schema",
            "invalid",
            Some(format!("the data schema for this shape is refused: {e:?}")),
        );
        return Err(cx.issues);
    }
    Ok(Import {
        project,
        schema,
        types,
        definition,
        plans: mapped,
        review: cx.review,
    })
}

/// What a source field becomes in the data schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Text,
    TextList,
    Integer,
}

impl Kind {
    fn matches(self, v: &Value) -> bool {
        match self {
            Kind::Text => v.is_string(),
            Kind::TextList => v.as_array().is_some_and(|a| a.iter().all(Value::is_string)),
            Kind::Integer => v.is_i64(),
        }
    }

    fn expected(self) -> &'static str {
        match self {
            Kind::Text => "a string",
            Kind::TextList => "an array of strings",
            Kind::Integer => "an integer",
        }
    }

    /// The field's JSON Schema type, with the role the engine reads it by.
    fn definition(self, role: Option<&str>) -> Value {
        let mut def = match self {
            Kind::Text => serde_json::json!({"type": "string"}),
            Kind::TextList => serde_json::json!({"type": "array", "items": {"type": "string"}}),
            Kind::Integer => serde_json::json!({"type": "integer"}),
        };
        if let Some(role) = role {
            def["x-role"] = Value::from(role);
        }
        def
    }
}

/// One source field that goes into the data schema: source key, field name, kind and
/// role.
type DataField = (&'static str, &'static str, Kind, Option<&'static str>);

/// The data schema definition of these fields.
fn definition(fields: &[DataField]) -> Value {
    let properties: Map<String, Value> = fields
        .iter()
        .map(|(_, name, kind, role)| ((*name).to_owned(), kind.definition(*role)))
        .collect();
    serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "properties": properties,
    })
}

/// An uppercase ASCII letter, then up to 15 uppercase ASCII letters or digits.
pub fn valid_code(code: &str) -> bool {
    let mut chars = code.chars();
    chars.next().is_some_and(|c| c.is_ascii_uppercase())
        && code.len() <= 16
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

/// A database document as the artifact database lists it.
struct Doc<'a> {
    id: String,
    data: &'a Map<String, Value>,
    /// The document's `updatedAt`, any non-null value: one that is not a readable
    /// time is listed for review, not refused.
    updated_at: Option<&'a Value>,
}

/// The mapping's working state: issues and review items found so far.
#[derive(Default)]
struct Cx {
    issues: Vec<Issue>,
    review: Vec<Review>,
    /// The id of every card document in the snapshot, mapped or not.
    card_ids: BTreeSet<String>,
}

impl Cx {
    fn issue(&mut self, path: &str, reason: &'static str, detail: Option<String>) {
        self.issues.push(Issue {
            path: path.to_owned(),
            reason,
            detail,
        });
    }

    fn review(
        &mut self,
        path: &str,
        plan: &str,
        card: Option<&str>,
        reason: &'static str,
        detail: String,
    ) {
        debug_assert!(Review::REASONS.contains(&reason), "{reason}");
        self.review.push(Review {
            path: path.to_owned(),
            plan: plan.to_owned(),
            card: card.map(str::to_owned),
            reason,
            detail,
        });
    }

    fn object<'a>(&mut self, v: &'a Value, path: &str) -> Option<&'a Map<String, Value>> {
        let obj = v.as_object();
        if obj.is_none() {
            self.issue(path, "invalid", Some("an object".into()));
        }
        obj
    }

    /// Refuses every key of `obj` not in `known`.
    fn keys(&mut self, obj: &Map<String, Value>, path: &str, known: &[&str]) {
        for key in obj.keys().filter(|k| !known.contains(&k.as_str())) {
            self.issue(&format!("{path}/{}", token(key)), "unknown", None);
        }
    }

    /// The value at `key` when it has the kind's type; refuses one that does not.
    fn typed<'a>(
        &mut self,
        obj: &'a Map<String, Value>,
        path: &str,
        key: &str,
        kind: Kind,
    ) -> Option<&'a Value> {
        // Pages write `null` for a value they do not have.
        let v = obj.get(key).filter(|v| !v.is_null())?;
        if kind.matches(v) {
            Some(v)
        } else {
            let at = format!("{path}/{}", token(key));
            self.issue(&at, "invalid", Some(kind.expected().into()));
            None
        }
    }

    fn string(&mut self, obj: &Map<String, Value>, path: &str, key: &str) -> Option<String> {
        self.typed(obj, path, key, Kind::Text)
            .and_then(Value::as_str)
            .map(str::to_owned)
    }

    fn required_string(
        &mut self,
        obj: &Map<String, Value>,
        path: &str,
        key: &str,
    ) -> Option<String> {
        let at = format!("{path}/{}", token(key));
        match self.string(obj, path, key) {
            Some(s) if !s.trim().is_empty() => Some(s),
            Some(_) => {
                self.issue(&at, "required", Some("not empty".into()));
                None
            }
            None if obj.get(key).is_none_or(Value::is_null) => {
                self.issue(&at, "required", None);
                None
            }
            None => None,
        }
    }

    /// A lane or phase key: absent, or a string that is not blank.
    fn key(&mut self, obj: &Map<String, Value>, path: &str, key: &str) -> Option<String> {
        let value = self.string(obj, path, key)?;
        if value.trim().is_empty() {
            let at = format!("{path}/{}", token(key));
            self.issue(&at, "invalid", Some("not blank".into()));
            return None;
        }
        Some(value)
    }

    fn strings(&mut self, obj: &Map<String, Value>, path: &str, key: &str) -> Vec<String> {
        self.typed(obj, path, key, Kind::TextList)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// A card code: refuses one outside the code rule.
    fn code(&mut self, value: Option<String>, path: &str) -> Option<String> {
        let code = value?;
        if valid_code(&code) {
            Some(code)
        } else {
            self.issue(
                path,
                "invalid",
                Some(format!("{code:?} is not A-Z, then up to 15 of A-Z or 0-9")),
            );
            None
        }
    }

    /// The documents of a collection.
    fn docs<'a>(&mut self, v: Option<&'a Value>, path: &str) -> Vec<(usize, String, Doc<'a>)> {
        let Some(v) = v.filter(|v| !v.is_null()) else {
            return vec![];
        };
        let Some(list) = v.as_array() else {
            self.issue(path, "invalid", Some("an array of documents".into()));
            return vec![];
        };
        let mut docs = Vec::new();
        let mut seen = BTreeSet::new();
        for (i, d) in list.iter().enumerate() {
            let at = format!("{path}/{i}");
            let Some(obj) = self.object(d, &at) else {
                continue;
            };
            self.keys(obj, &at, &["id", "data", "updatedAt", "version"]);
            let id = self.required_string(obj, &at, "id");
            let data = match obj.get("data") {
                Some(Value::Object(m)) => Some(m),
                Some(v) if !v.is_null() => {
                    self.issue(&format!("{at}/data"), "invalid", Some("an object".into()));
                    None
                }
                _ => {
                    self.issue(&format!("{at}/data"), "required", None);
                    None
                }
            };
            let updated_at = obj.get("updatedAt").filter(|v| !v.is_null());
            self.typed(obj, &at, "version", Kind::Integer);
            let (Some(id), Some(data)) = (id, data) else {
                continue;
            };
            if !seen.insert(id.clone()) {
                self.issue(&format!("{at}/id"), "duplicate", Some(id));
                continue;
            }
            docs.push((
                i,
                at,
                Doc {
                    id,
                    data,
                    updated_at,
                },
            ));
        }
        docs
    }

    /// The plan's own keys, then its collections.
    fn plan(&mut self, v: &Value, at: &str) -> Option<PlanImport> {
        let obj = self.object(v, at)?;
        let known = [
            "slug",
            "title",
            "revision",
            "lanes",
            "phases",
            "decisions",
            "collections",
        ];
        self.keys(obj, at, &known);
        // Every card document's id, also of those (or of a plan) that do not map:
        // links to them and their statuses are not reported again.
        let ids = obj
            .get("collections")
            .and_then(|c| c.get("cards"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|d| d.get("id")?.as_str().map(str::to_owned));
        self.card_ids.extend(ids);
        let slug = self.required_string(obj, at, "slug");
        let title = self.required_string(obj, at, "title");
        let revision = self.string(obj, at, "revision");
        let lanes = self.sections(obj, at, "lanes");
        let phases = self.sections(obj, at, "phases");
        let (Some(slug), Some(title)) = (slug, title) else {
            return None;
        };
        let given = (lanes.is_some(), phases.is_some());
        let mut plan = PlanImport {
            slug,
            title,
            revision,
            workflows: PlanWorkflows::from(Workflow::deferrable()),
            preamble: None,
            op_preamble: None,
            lanes: lanes.unwrap_or_default(),
            phases: phases.unwrap_or_default(),
            decisions: vec![],
            cards: vec![],
        };
        database::plan(self, obj, at, &mut plan);
        self.complete_sections(&mut plan, at, given);
        Some(plan)
    }

    /// The `lanes` or `phases` the export took from the page, when given.
    fn sections(&mut self, obj: &Map<String, Value>, at: &str, key: &str) -> Option<Vec<Section>> {
        let path = format!("{at}/{key}");
        let list = match obj.get(key).filter(|v| !v.is_null())? {
            Value::Array(list) => list,
            _ => {
                self.issue(&path, "invalid", Some("an array".into()));
                return None;
            }
        };
        let mut out: Vec<Section> = Vec::new();
        for (i, s) in list.iter().enumerate() {
            let at = format!("{path}/{i}");
            let Some(s) = self.object(s, &at) else {
                continue;
            };
            self.keys(s, &at, &["key", "title", "note"]);
            let key = self.required_string(s, &at, "key");
            let title = self.required_string(s, &at, "title");
            let note = self.string(s, &at, "note");
            let (Some(key), Some(title)) = (key, title) else {
                continue;
            };
            if out.iter().any(|o| o.key == key) {
                self.issue(&format!("{at}/key"), "duplicate", Some(key));
                continue;
            }
            out.push(Section { key, title, note });
        }
        Some(out)
    }

    /// Adds the lanes and phases cards use that the plan does not list:
    /// titled by their key, for review.
    fn complete_sections(&mut self, plan: &mut PlanImport, at: &str, given: (bool, bool)) {
        let used = |key: fn(&CardImport) -> Option<&String>| -> Vec<(usize, String)> {
            let mut used: Vec<(usize, String)> = plan
                .cards
                .iter()
                .filter_map(|c| Some((c.index, key(c)?.clone())))
                .collect();
            // The first card using a key, as the snapshot lists them.
            used.sort_by_key(|(index, _)| *index);
            used
        };
        let lanes = used(|c| c.lane.as_ref());
        let phases = used(|c| c.phase.as_ref());
        let slug = plan.slug.clone();
        for (keys, list, given, what, source) in [
            (lanes, &mut plan.lanes, given.0, "lane", "category"),
            (phases, &mut plan.phases, given.1, "phase", "phase"),
        ] {
            for (index, key) in keys {
                if list.iter().any(|s| s.key == key) {
                    continue;
                }
                let (reason, detail) = match (given, what) {
                    (true, "lane") => (
                        "lane_added",
                        format!("lane {key:?} is not in the plan's lanes; added, titled {key:?}"),
                    ),
                    (true, _) => (
                        "phase_added",
                        format!("phase {key:?} is not in the plan's phases; added, titled {key:?}"),
                    ),
                    (false, "lane") => (
                        "lane_untitled",
                        format!(
                            "the snapshot gives no lane titles; lane {key:?} is titled {key:?}"
                        ),
                    ),
                    (false, _) => (
                        "phase_untitled",
                        format!(
                            "the snapshot gives no phase titles; phase {key:?} is titled {key:?}"
                        ),
                    ),
                };
                // The first card that uses the key.
                let path = format!("{at}/collections/cards/{index}/data/{source}");
                self.review(&path, &slug, None, reason, detail);
                list.push(Section {
                    title: key.clone(),
                    key,
                    note: None,
                });
            }
        }
    }

    /// The first readable time of `candidates`; a later one or none is listed for
    /// review.
    fn time(
        &mut self,
        candidates: &[(String, Option<&Value>)],
        plan: &str,
        card: &str,
    ) -> Option<String> {
        let mut tried = Vec::new();
        for (i, (path, text)) in candidates.iter().enumerate() {
            let Some(value) = text else { continue };
            if let Some(t) = value.as_str().and_then(time::normalize) {
                if !tried.is_empty() || i > 0 {
                    let detail = format!(
                        "used {path} ({value}); {}",
                        if tried.is_empty() {
                            "the earlier times are missing".to_owned()
                        } else {
                            format!("not a time: {}", tried.join(", "))
                        }
                    );
                    self.review(path, plan, Some(card), "time_fallback", detail);
                }
                return Some(t);
            }
            tried.push(format!("{path} = {value}"));
        }
        let path = candidates.first().map_or("", |(p, _)| p.as_str());
        let detail = if tried.is_empty() {
            "no time given; the import's own time is used".to_owned()
        } else {
            format!(
                "not a time: {}; the import's own time is used",
                tried.join(", ")
            )
        };
        self.review(path, plan, Some(card), "time_missing", detail);
        None
    }

    /// A card's start dependencies, each once.
    fn deps(&mut self, d: &Map<String, Value>, path: &str, plan: &str, code: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for dep in self.strings(d, path, "deps") {
            if out.contains(&dep) {
                self.review(
                    &format!("{path}/deps"),
                    plan,
                    Some(code),
                    "dropped",
                    format!("dependency {dep} is listed twice; imported once"),
                );
            } else {
                out.push(dep);
            }
        }
        out
    }

    /// A card's state, note and time from its status document. Without one the card
    /// starts in the initial state. The time is the status's own `updatedAt`, then the
    /// status document's, then `fallback` (the card document's).
    fn status(
        &mut self,
        status: Option<(String, Doc<'_>)>,
        card_at: &str,
        fallback: (String, Option<&Value>),
        plan: &str,
        code: &str,
    ) -> (Option<String>, String, Option<String>) {
        let Some((at, s)) = status else {
            self.review(
                card_at,
                plan,
                Some(code),
                "status_missing",
                "no status document; the card starts in the initial state".into(),
            );
            let time = self.time(&[fallback], plan, code);
            return (None, String::new(), time);
        };
        let data = format!("{at}/data");
        self.keys(s.data, &data, &["state", "note", "updatedAt"]);
        let state = self.required_string(s.data, &data, "state");
        let note = self.string(s.data, &data, "note").unwrap_or_default();
        let chars = note.chars().count();
        if u64::try_from(chars).map_or(true, |n| n > NOTE_MAX_LENGTH) {
            self.issue(
                &format!("{data}/note"),
                "too_long",
                Some(format!("{chars} characters; at most {NOTE_MAX_LENGTH}")),
            );
        }
        if let Some(st) = &state
            && Workflow::deferrable().class_of(st).is_none()
        {
            self.issue(
                &format!("{data}/state"),
                "unknown",
                Some(format!("{st:?} is no state of the deferrable workflow")),
            );
        }
        let own = s.data.get("updatedAt").filter(|v| !v.is_null());
        let time = self.time(
            &[
                (format!("{data}/updatedAt"), own),
                (format!("{at}/updatedAt"), s.updated_at),
                fallback,
            ],
            plan,
            code,
        );
        (state, note, time)
    }

    /// Values that look like one value spelled twice (`test` and `tests`).
    fn near_duplicates<'a>(
        &mut self,
        values: impl Iterator<Item = &'a str>,
        path: &str,
        plan: &str,
        what: &str,
        pairs: &[(&str, &str)],
    ) {
        let values: BTreeSet<&str> = values.collect();
        for a in &values {
            for b in &values {
                let plural = *b == format!("{a}s");
                if plural || pairs.contains(&(*a, *b)) {
                    let detail = format!(
                        "{what} {a:?} and {b:?} look like one value spelled twice; both kept"
                    );
                    self.review(path, plan, None, "near_duplicate", detail);
                }
            }
        }
    }

    /// Plan slugs and card codes are given once across the snapshot.
    fn check_unique(&mut self, plans: &[(usize, PlanImport)]) {
        let mut slugs = BTreeSet::new();
        let mut codes: BTreeMap<&str, &str> = BTreeMap::new();
        for (i, plan) in plans {
            if !slugs.insert(plan.slug.as_str()) {
                self.issue(
                    &format!("/plans/{i}/slug"),
                    "duplicate",
                    Some(plan.slug.clone()),
                );
            }
            for card in &plan.cards {
                if let Some(first) = codes.insert(&card.code, &plan.slug) {
                    self.issue(
                        &format!("/plans/{i}/collections/cards/{}/id", card.index),
                        "duplicate",
                        Some(format!(
                            "card {} is in plans {first} and {}; codes are unique in a project",
                            card.code, plan.slug
                        )),
                    );
                }
            }
        }
    }

    /// Links and merges name other cards of the snapshot, start links form no cycle,
    /// and merges form no loop. A reference to a card document that did not map is
    /// left alone: that card already has its own issue.
    fn check_references(&mut self, plans: &[(usize, PlanImport)]) {
        let cards: BTreeMap<&str, (usize, &CardImport)> = plans
            .iter()
            .flat_map(|(i, p)| p.cards.iter().map(move |c| (c.code.as_str(), (*i, c))))
            .collect();
        let at = |i: usize, card: &CardImport, key: &str| {
            format!("/plans/{i}/collections/cards/{}/data/{key}", card.index)
        };
        for (code, (i, card)) in &cards {
            let refs = card
                .deps
                .iter()
                .map(|d| ("deps", d))
                .chain(card.merged_into.iter().map(|m| (database::MERGED_INTO, m)));
            for (key, to) in refs {
                if to == code {
                    let detail = format!("{code} {key} {to}: a card cannot point at itself");
                    self.issue(&at(*i, card, key), "invalid", Some(detail));
                } else if !self.card_ids.contains(to) {
                    let detail = format!("{code} {key} {to}, which the snapshot does not hold");
                    self.issue(&at(*i, card, key), "unknown_card", Some(detail));
                }
            }
        }
        // A merge loop: following merges from a card comes back to it. A card merged
        // into itself was reported above.
        for (code, (i, card)) in &cards {
            if card.merged_into.as_deref() == Some(*code) {
                continue;
            }
            let mut seen = BTreeSet::from([*code]);
            let mut next = card.merged_into.as_deref();
            while let Some(to) = next {
                if !seen.insert(to) {
                    if to == *code {
                        let detail = format!("the merges from {code} come back to it");
                        let path = at(*i, card, database::MERGED_INTO);
                        self.issue(&path, "invalid", Some(detail));
                    }
                    break;
                }
                next = cards.get(to).and_then(|(_, c)| c.merged_into.as_deref());
            }
        }
        // A start link cycle, by depth-first search over the mapped cards; a link to a
        // card that did not map ends the path.
        let mut done: BTreeSet<&str> = BTreeSet::new();
        for start in cards.keys() {
            if done.contains(start) {
                continue;
            }
            let mut stack: Vec<(&str, usize)> = vec![(start, 0)];
            let mut path: BTreeSet<&str> = BTreeSet::from([*start]);
            while let Some((code, next)) = stack.last().copied() {
                let card = cards[code].1;
                let Some(dep) = card.deps.get(next) else {
                    stack.pop();
                    path.remove(code);
                    done.insert(code);
                    continue;
                };
                if let Some(top) = stack.last_mut() {
                    top.1 += 1;
                }
                let dep = dep.as_str();
                if dep == code || !cards.contains_key(dep) {
                    continue;
                }
                if path.contains(dep) {
                    let (i, card) = cards[code];
                    let detail = format!("the start links through {code} and {dep} form a cycle");
                    self.issue(&at(i, card, "deps"), "invalid", Some(detail));
                    return;
                }
                if !done.contains(dep) {
                    path.insert(dep);
                    stack.push((dep, 0));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
