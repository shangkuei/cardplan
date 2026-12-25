//! `card edit`: a content PATCH, from flags or from the card edited in `$EDITOR`.
//!
//! Built-in schemas and plugins merge field by field on the server (`null` clears a
//! field, a list replaces the list; `null` for a whole plugin clears its data). Data
//! schemas are replaced whole (`{}` clears one), so the PATCH sends a data schema whole:
//! the card's values with the edit applied.

use super::{card_path, check_sets, not_cardplan, set_fields};
use crate::cli::{CardCommand, Command};
use crate::client::{Failure, Method};
use crate::commands::{Get, Prepared, args, body, read_body_file};
use crate::editor::{self, Saved};
use crate::output;
use crate::target::{self, CardRef, PlanRef};
use crate::write::{self, Media, Write};
use cardplan_core::module::builtin_schema;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// What `card edit` resolves to.
#[derive(Debug)]
pub enum Edited {
    /// The PATCH to send.
    Write(Prepared),
    /// The editor changed nothing: nothing is sent. Holds what was edited, as the
    /// "No changes to …" line names it.
    Unchanged(String),
}

/// The user's editor.
pub trait Editor {
    /// Fails when no editor is set, before anything is read.
    fn ready(&self) -> Result<(), Failure>;
    /// Opens the editor on a JSON value and returns what was saved.
    fn edit(&mut self, original: &Value) -> Result<Saved, Failure>;
}

/// Schemas the server keeps: a PATCH that names one is refused.
const SERVER_KEPT: [&str; 2] = ["workflow", "audit"];

/// The PATCH `card edit` makes; `None` for any other command.
pub fn prepare(
    command: &Command,
    default: Option<&str>,
    get: &mut Get<'_>,
    editor: &mut dyn Editor,
) -> Result<Option<Edited>, Failure> {
    let Command::Card(CardCommand::Edit {
        card,
        title,
        set,
        unset,
        merged_into,
        force,
        unmerge,
        if_version,
        from_file,
        write,
    }) = command
    else {
        return Ok(None);
    };
    // A bad --write-id is refused before any read.
    write::write_id(write.write_id.as_deref())?;
    let card = target::card(card, default)?;
    let flags = title.is_some()
        || !set.is_empty()
        || !unset.is_empty()
        || merged_into.is_some()
        || *unmerge;
    let mut edit_file = None;
    let bytes = match from_file {
        Some(file) => read_body_file(file)?,
        None if flags => {
            if *force && merged_into.is_none() {
                return Err(Failure::Local("--force goes with --merged-into".into()));
            }
            let given = given_versions(if_version)?;
            let edit = FlagEdit {
                title: title.as_deref(),
                set,
                unset,
                merge: match (merged_into, unmerge) {
                    (Some(code), _) => Some(Some(code.as_str())),
                    (None, true) => Some(None),
                    (None, false) => None,
                },
                force: *force,
            };
            from_flags(get, &card, &edit, &given)?
        }
        None => {
            if !if_version.is_empty() {
                return Err(Failure::Local(
                    "--if-version goes with --title, --set, --unset, --merged-into or --unmerge; the editor takes the versions of the card it opens".into(),
                ));
            }
            editor.ready()?;
            let current = Current::read(get, &card)?;
            let plugins = Plugins::of(&get(&current.schemas_path())?)?;
            let original = projection(&current, &plugins)?;
            let saved = editor.edit(&original)?;
            // `patch` refuses only with `Failure::Local`; the file's fate follows it.
            let patched = match patch(
                &original,
                &saved.value,
                &current,
                &plugins,
                &card.code,
                *force,
            ) {
                // Nothing to keep when the editor changed nothing.
                Err(Failure::Local(m)) if saved.value == original => {
                    editor::remove(&saved.file);
                    return Err(Failure::Local(m));
                }
                Err(Failure::Local(m)) => {
                    return Err(Failure::Local(format!(
                        "{m}; your edit is kept in {}",
                        saved.file.display()
                    )));
                }
                other => other?,
            };
            match patched {
                Some(b) => {
                    edit_file = Some(saved.file);
                    body(&b)
                }
                None => {
                    editor::remove(&saved.file);
                    return Ok(Some(Edited::Unchanged(card.full())));
                }
            }
        }
    };
    let w = Write {
        method: Method::Patch,
        path: card_path(&card),
        body: bytes,
        rerun: args(&["card", "edit", &card.full()]),
        content: true,
        media: Media::Json,
    };
    Ok(Some(Edited::Write(Prepared {
        from_file: from_file.clone(),
        edit_file,
        ..Prepared::new(w, write)?
    })))
}

/// The card as the edit reads it: its plan, title, fields and versions.
struct Current {
    project: String,
    plan: String,
    title: Value,
    fields: Map<String, Value>,
    versions: Map<String, Value>,
}

impl Current {
    /// Reads the card's prime, the one read that names the card's plan.
    fn read(get: &mut Get<'_>, card: &CardRef) -> Result<Current, Failure> {
        let primed = get(&format!("{}/prime", card_path(card)))?;
        let plan = primed["plan"]["plan"]
            .as_str()
            .filter(|p| target::valid_slug(p));
        let fields = primed["card"]["fields"].as_object();
        let versions = primed["versions"].as_object();
        let (Some(plan), Some(fields), Some(versions)) = (plan, fields, versions) else {
            return Err(not_cardplan());
        };
        Ok(Current {
            project: card.project.clone(),
            plan: plan.to_owned(),
            title: primed["card"]["title"].clone(),
            fields: fields.clone(),
            versions: versions.clone(),
        })
    }

    /// Where the merged schemas of the card's plan are listed.
    fn schemas_path(&self) -> String {
        PlanRef {
            project: self.project.clone(),
            plan: self.plan.clone(),
        }
        .schemas_path()
    }

    /// The version of `key` the PATCH sends: a schema the card has never written is 0.
    fn version(&self, key: &str) -> Result<u64, Failure> {
        match self.versions.get(key) {
            None => Ok(0),
            Some(v) => v.as_u64().ok_or_else(|| {
                let key = output::clean(key);
                Failure::Local(format!(
                    "the card's {key} version is not a whole number; name the change with flags and pass --if-version {key}=V"
                ))
            }),
        }
    }

    /// Whether the card holds a value of `name.field`.
    fn holds(&self, name: &str, field: &str) -> bool {
        let value = self.fields.get(name).and_then(|g| g.get(field));
        value.is_some_and(|v| !v.is_null())
    }

    /// The values of the data schema `name` the card holds, without its version.
    fn data(&self, name: &str) -> Result<Map<String, Value>, Failure> {
        let mut values = match self.fields.get(name) {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(o)) => o.clone(),
            Some(_) => return Err(not_cardplan()),
        };
        values.remove("_v");
        Ok(values)
    }
}

/// The plugins the plan's schema listing shows: their fields by name.
struct Plugins(BTreeMap<String, Map<String, Value>>);

impl Plugins {
    fn of(listing: &Value) -> Result<Plugins, Failure> {
        let listed = listing["schemas"].as_array().ok_or_else(not_cardplan)?;
        let mut plugins = BTreeMap::new();
        for schema in listed.iter().filter(|s| s["kind"] == "plugin") {
            let fields = schema["definition"]["properties"].as_object();
            let (Some(name), Some(fields)) = (schema["name"].as_str(), fields) else {
                return Err(not_cardplan());
            };
            plugins.insert(name.to_owned(), fields.clone());
        }
        Ok(Plugins(plugins))
    }

    fn has(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }

    /// Whether the server merges the fields of `name`: a built-in or a plugin.
    fn merges(&self, name: &str) -> bool {
        builtin_schema(name).is_some() || self.has(name)
    }

    /// Whether an edit clears the group of the plugin `name` as a whole. It does when
    /// `unset` names every value a request may write that the card holds, and either one
    /// of them is required, so only the whole group can go, or the card changes type,
    /// which may drop the plugin. The fields the server sets go with the group.
    fn cleared(
        &self,
        name: &str,
        current: &Current,
        unset: &[(&str, &str)],
        set: &Map<String, Value>,
    ) -> bool {
        let Some(fields) = self.0.get(name) else {
            return false;
        };
        let unset = |f: &str| unset.contains(&(name, f));
        let mut held = fields.iter().filter(|(f, _)| current.holds(name, f));
        let writable = |d: &Value| d["x-server-managed"] != true;
        let all = held.clone().all(|(f, d)| !writable(d) || unset(f));
        let required = held.any(|(f, d)| writable(d) && d["nullable"] != true && unset(f));
        let old = current.fields.get("type").and_then(|t| t.get("name"));
        let retyped = set.get("type").is_some_and(|t| t.get("name") != old);
        all && !set.contains_key(name) && (required || retyped)
    }

    /// Refuses to clear a plugin's field that a request may not write. Returns whether
    /// the field is required.
    fn check_unset(&self, plugin: &str, field: &str) -> Result<bool, Failure> {
        let why = match self.0.get(plugin).and_then(|fields| fields.get(field)) {
            None => return Err(Failure::Local(format!("{plugin} has no field {field}"))),
            Some(f) if f["x-server-managed"] == true => "is set by the server",
            Some(f) => return Ok(f["nullable"] != true),
        };
        Err(Failure::Local(format!("{plugin}.{field} {why}")))
    }
}

/// `--if-version KEY=V` flags, by key.
fn given_versions(flags: &[String]) -> Result<BTreeMap<String, u64>, Failure> {
    let mut given = BTreeMap::new();
    for flag in flags {
        let parsed = flag.split_once('=').and_then(|(key, v)| {
            let key_ok = key == "title" || target::valid_name(key);
            let v = v.parse::<u64>().ok()?;
            key_ok.then(|| (key.to_owned(), v))
        });
        let Some((key, v)) = parsed else {
            return Err(Failure::Local(format!(
                "--if-version `{flag}` is not KEY=V, such as demo=3"
            )));
        };
        if given.insert(key.clone(), v).is_some() {
            return Err(Failure::Local(format!("--if-version {key} is given twice")));
        }
    }
    Ok(given)
}

/// The flags of a `card edit` that names its changes.
struct FlagEdit<'a> {
    title: Option<&'a str>,
    set: &'a [String],
    unset: &'a [String],
    /// `Some(Some(code))` merges, `Some(None)` unmerges.
    merge: Option<Option<&'a str>>,
    force: bool,
}

fn from_flags(
    get: &mut Get<'_>,
    card: &CardRef,
    edit: &FlagEdit<'_>,
    given: &BTreeMap<String, u64>,
) -> Result<Vec<u8>, Failure> {
    // The arguments first: checking them needs no read.
    for path in edit
        .set
        .iter()
        .map(|s| s.split_once('=').map_or(&s[..], |(p, _)| p))
    {
        refuse_schema(path)?;
    }
    // `set_fields` checks them again, after the read the data fields need.
    check_sets(edit.set, false)?;
    let unsets = edit
        .unset
        .iter()
        .map(|u| unset_path(u))
        .collect::<Result<Vec<_>, _>>()?;
    let mut seen = std::collections::HashSet::new();
    if let Some((schema, field)) = unsets.iter().find(|u| !seen.insert(**u)) {
        return Err(Failure::Local(format!(
            "--unset {schema}.{field} is given twice"
        )));
    }
    if let Some(Some(code)) = edit.merge {
        if !target::valid_code(code) {
            return Err(Failure::Local(format!(
                "`{code}` is not a card code (a card merges within its project)"
            )));
        }
        if code == card.code {
            return Err(Failure::Local("a card cannot merge into itself".into()));
        }
    }
    let current = Current::read(get, card)?;
    let mut schemas = None;
    let mut merged = || -> Result<Value, Failure> {
        if let Some(s) = &schemas {
            return Ok(Value::clone(s));
        }
        let s = get(&current.schemas_path())?;
        schemas = Some(s.clone());
        Ok(s)
    };
    let set = set_fields(edit.set, &mut merged, false)?;
    // Only an edit beyond the built-in schemas needs to know the plugins.
    let mut named = unsets
        .iter()
        .map(|(s, _)| *s)
        .chain(set.keys().map(|s| &s[..]));
    let plugins = match named.all(|s| builtin_schema(s).is_some()) {
        true => Plugins(BTreeMap::new()),
        false => Plugins::of(&merged()?)?,
    };

    let mut fields = Map::new();
    for (schema, field) in &unsets {
        let path = format!("{schema}.{field}");
        if set.get(*schema).is_some_and(|s| s.get(*field).is_some()) {
            return Err(Failure::Local(format!("{path} is both set and unset")));
        }
        if plugins.has(schema) {
            let whole = plugins.cleared(schema, &current, &unsets, &set);
            if plugins.check_unset(schema, field)? && !whole {
                let why = match current.holds(schema, field) {
                    true => {
                        format!(
                            "{path} is required; unset every value the card holds of {schema} to clear it"
                        )
                    }
                    false => format!("{} holds no {path}", card.full()),
                };
                return Err(Failure::Local(why));
            }
            if whole {
                fields.insert((*schema).to_owned(), Value::Null);
                continue;
            }
        }
        if plugins.merges(schema) {
            fields.entry(*schema).or_insert_with(|| json!({}))[*field] = Value::Null;
            continue;
        }
        if !fields.contains_key(*schema) {
            let values = current.data(schema)?;
            fields.insert((*schema).to_owned(), Value::Object(values));
        }
        let values = fields[*schema].as_object_mut().expect("data values");
        let held = values.remove(*field);
        if held.is_none() {
            return Err(Failure::Local(format!("{} holds no {path}", card.full())));
        }
    }
    for (schema, values) in set {
        let Value::Object(values) = values else {
            unreachable!("set_fields groups by schema")
        };
        if !plugins.merges(&schema) && !fields.contains_key(&schema) {
            let held = current.data(&schema)?;
            fields.insert(schema.clone(), Value::Object(held));
        }
        let group = fields.entry(schema).or_insert_with(|| json!({}));
        for (field, v) in values {
            group[field] = v;
        }
    }
    if let Some(merge) = edit.merge {
        fields.insert("lifecycle".into(), json!({ "merged_into": merge }));
    }

    let mut named: Vec<String> = fields.keys().cloned().collect();
    let mut b = Map::new();
    if let Some(title) = edit.title {
        b.insert("title".into(), Value::from(title));
        named.push("title".into());
    }
    let mut versions = Map::new();
    for key in named {
        let v = match given.get(&key) {
            // A data schema goes whole, built from the values read, and so does a plugin
            // cleared whole: a version other than the one read with them would let the
            // server take those values over a newer write.
            Some(v) if key != "title" && (!plugins.merges(&key) || fields[&key].is_null()) => {
                let read = current.version(&key)?;
                if *v != read {
                    return Err(Failure::Local(format!(
                        "--if-version {key}={v}: the card's {key} is at version {read}, and the CLI sends {key} whole from what it read at that version; drop the flag or edit again"
                    )));
                }
                read
            }
            Some(v) => *v,
            None => current.version(&key)?,
        };
        versions.insert(key, Value::from(v));
    }
    // A version given for a key the edit does not name, such as the workflow of a
    // card it merges, is sent too.
    for (key, v) in given {
        versions
            .entry(key.clone())
            .or_insert_with(|| Value::from(*v));
    }
    if !fields.is_empty() {
        b.insert("fields".into(), Value::Object(fields));
    }
    b.insert("ifVersion".into(), Value::Object(versions));
    if edit.force {
        b.insert("force".into(), Value::Bool(true));
    }
    Ok(body(&Value::Object(b)))
}

/// Refuses an edit of a schema that `card edit` does not write through `--set` or
/// `--unset`.
fn refuse_schema(path: &str) -> Result<(), Failure> {
    let schema = path.split_once('.').map_or(path, |(s, _)| s);
    let why = match schema {
        "workflow" => "the workflow changes through status writes",
        "audit" => "the server keeps audit",
        "lifecycle" => {
            "use --merged-into or --unmerge, and card archive or card unarchive to archive"
        }
        "links" => "use link add or link rm, or the editor",
        _ => return Ok(()),
    };
    Err(Failure::Local(format!("{path}: {why}")))
}

/// `SCHEMA.FIELD` of an `--unset`, checked.
fn unset_path(arg: &str) -> Result<(&str, &str), Failure> {
    refuse_schema(arg)?;
    let Some((schema, field)) = arg
        .split_once('.')
        .filter(|(s, f)| target::valid_name(s) && target::valid_name(f))
    else {
        return Err(Failure::Local(format!("`{arg}` is not SCHEMA.FIELD")));
    };
    if let Some(builtin) = builtin_schema(schema) {
        match builtin.fields.iter().find(|f| f.name == field) {
            None => {
                return Err(Failure::Local(format!(
                    "the built-in schema {schema} has no field {field}"
                )));
            }
            Some(f) if f.server_managed => {
                return Err(Failure::Local(format!(
                    "{schema}.{field} is set by the server"
                )));
            }
            Some(f) if !f.nullable => {
                return Err(Failure::Local(format!(
                    "{schema}.{field} cannot be cleared"
                )));
            }
            Some(_) => {}
        }
    }
    Ok((schema, field))
}

/// The card as the editor shows it: the title and the fields a PATCH writes, without
/// versions, the card's place (`plan.project_id`, `plan.plan_id`),
/// `lifecycle.archived_at`, the workflow, audit or the fields of a plugin that the server
/// sets. A nullable field of a built-in, or of a plugin the card holds data of, shows even
/// when it has no value, so it can be filled in.
fn projection(current: &Current, plugins: &Plugins) -> Result<Value, Failure> {
    let mut fields = Map::new();
    for (name, value) in &current.fields {
        if SERVER_KEPT.contains(&name.as_str()) {
            continue;
        }
        // A data schema or a plugin with no values, as `Current::data` reads it.
        if value.is_null() && builtin_schema(name).is_none() {
            continue;
        }
        let Some(values) = value.as_object() else {
            return Err(not_cardplan());
        };
        let mut values = values.clone();
        values.remove("_v");
        if let Some(builtin) = builtin_schema(name) {
            for f in builtin.fields {
                if f.server_managed {
                    values.remove(f.name);
                } else if f.nullable {
                    values.entry(f.name).or_insert(Value::Null);
                }
            }
            if name == "links" {
                links_projection(&mut values)?;
            }
        }
        for (field, def) in plugins.0.get(name).into_iter().flatten() {
            if def["x-server-managed"] == true {
                values.remove(field);
            } else if def["nullable"] == true {
                values.entry(field).or_insert(Value::Null);
            }
        }
        fields.insert(name.clone(), Value::Object(values));
    }
    fields
        .entry("links")
        .or_insert_with(|| json!({"items": []}));
    for name in ["plan", "lifecycle"] {
        if !fields.contains_key(name) {
            let builtin = builtin_schema(name).expect("a built-in schema");
            let values = builtin
                .fields
                .iter()
                .filter(|f| !f.server_managed)
                .map(|f| (f.name.to_owned(), Value::Null))
                .collect();
            fields.insert(name.into(), Value::Object(values));
        }
    }
    Ok(json!({ "title": current.title, "fields": fields }))
}

/// Keeps `to` and `kind` of each link. A link to no card of the project shows with
/// `to: null`, so it can be deleted; a link to a card the token cannot read is refused,
/// since the CLI could not send it back.
fn links_projection(values: &mut Map<String, Value>) -> Result<(), Failure> {
    let items = values
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(not_cardplan)?;
    let mut kept = Vec::new();
    for item in items {
        let kind = item["kind"].as_str().ok_or_else(not_cardplan)?;
        let to = match &item["to"] {
            _ if item["hidden"] == true => {
                return Err(Failure::Local(
                    "the card links to a card you cannot read, so the CLI cannot send its links back; edit them with link add and link rm".into(),
                ));
            }
            to @ (Value::String(_) | Value::Null) => to.clone(),
            _ => return Err(not_cardplan()),
        };
        kept.push(json!({"to": to, "kind": kind}));
    }
    values.insert("items".into(), Value::Array(kept));
    Ok(())
}

/// The PATCH that turns `original` (a [`projection`]) into `edited`; `None` when they
/// are the same. A built-in schema or a plugin sends the fields that changed, `null` for a
/// field left out, and a plugin left out is `null` itself; links send their whole list
/// (`[]` when left out); a data schema is sent whole, `{}` when left out. Every key sent
/// carries the original's version.
fn patch(
    original: &Value,
    edited: &Value,
    current: &Current,
    plugins: &Plugins,
    code: &str,
    force: bool,
) -> Result<Option<Value>, Failure> {
    let bad = |m: &str| Failure::Local(format!("the edited card {m}; nothing was sent"));
    let Some(top) = edited.as_object() else {
        return Err(bad("is not a JSON object"));
    };
    if let Some(key) = top
        .keys()
        .find(|k| !["title", "fields"].contains(&k.as_str()))
    {
        return Err(bad(&format!(
            "has `{key}`, which is neither title nor fields"
        )));
    }
    let Some(new_fields) = edited["fields"].as_object() else {
        return Err(bad("has no fields object"));
    };
    let old_fields = original["fields"].as_object().expect("a projection");
    if let Some(name) = new_fields
        .keys()
        .find(|k| SERVER_KEPT.contains(&k.as_str()))
    {
        return Err(bad(&format!("has {name}, which the server keeps")));
    }
    if !edited["fields"]["type"]["name"].is_string() {
        return Err(bad("has no type.name"));
    }

    let mut b = Map::new();
    let mut named = Vec::new();
    if edited["title"] != original["title"] {
        if !edited["title"].is_string() {
            return Err(bad("has no title"));
        }
        b.insert("title".into(), edited["title"].clone());
        named.push("title".to_owned());
    }
    let mut fields = Map::new();
    let names: std::collections::BTreeSet<&String> =
        old_fields.keys().chain(new_fields.keys()).collect();
    let not_object = |name: &str| {
        bad(&format!(
            "has {} that is not an object",
            output::clean(name)
        ))
    };
    for name in names {
        let old = old_fields.get(name);
        let new = new_fields.get(name);
        if old == new {
            continue;
        }
        let sent = match (name.as_str(), plugins.merges(name)) {
            // Its server-set fields go with the rest.
            (_, true) if new.is_none() && plugins.has(name) => Value::Null,
            ("links", _) => {
                let items = match new {
                    // Deleting links clears them.
                    None => json!([]),
                    Some(Value::Object(o)) if o.keys().all(|k| k == "items") => {
                        match o.get("items") {
                            Some(items @ Value::Array(_)) => items.clone(),
                            _ => return Err(bad("has links without an items list")),
                        }
                    }
                    Some(_) => return Err(bad("has links other than {\"items\": [...]}")),
                };
                let well_formed = |i: &Value| {
                    let to_ok = i["to"].is_string() || i.get("to") == Some(&Value::Null);
                    i.is_object() && to_ok && i["kind"].is_string()
                };
                if !items.as_array().is_some_and(|a| a.iter().all(well_formed)) {
                    return Err(bad("has a link that is not {\"to\": CODE, \"kind\": KIND}"));
                }
                if old.and_then(|o| o.get("items")) == Some(&items) {
                    continue;
                }
                let mut dangling = items.as_array().into_iter().flatten();
                if dangling.any(|i| i["to"].is_null()) {
                    return Err(bad(
                        "keeps a link to no card of the project (to: null); delete that link to clear it",
                    ));
                }
                json!({ "items": items })
            }
            (_, true) => {
                let empty = Map::new();
                let old = old.and_then(Value::as_object).unwrap_or(&empty);
                let new = match new {
                    None => &empty,
                    Some(Value::Object(o)) => o,
                    Some(_) => return Err(not_object(name)),
                };
                let mut changed = Map::new();
                for (field, v) in old {
                    if !new.contains_key(field) && !v.is_null() {
                        changed.insert(field.clone(), Value::Null);
                    }
                }
                for (field, v) in new {
                    if old.get(field).unwrap_or(&Value::Null) != v {
                        changed.insert(field.clone(), v.clone());
                    }
                }
                if changed.is_empty() {
                    continue;
                }
                Value::Object(changed)
            }
            (_, false) => match new {
                None => json!({}),
                Some(v @ Value::Object(_)) => v.clone(),
                Some(_) => return Err(not_object(name)),
            },
        };
        fields.insert(name.clone(), sent);
        named.push(name.clone());
    }
    let merge = fields.get("lifecycle").and_then(|l| l.get("merged_into"));
    if merge.and_then(Value::as_str) == Some(code) {
        return Err(bad("merges the card into itself"));
    }
    if force {
        // The owner's force lets an active card merge; it means nothing else.
        let merges = fields
            .get("lifecycle")
            .and_then(|l| l.get("merged_into"))
            .is_some_and(|m| !m.is_null());
        if !merges {
            return Err(bad(
                "does not merge the card; --force goes with an edit that merges it",
            ));
        }
    }
    if named.is_empty() {
        return Ok(None);
    }
    let mut if_version = Map::new();
    for key in named {
        if_version.insert(key.clone(), Value::from(current.version(&key)?));
    }
    if !fields.is_empty() {
        b.insert("fields".into(), Value::Object(fields));
    }
    b.insert("ifVersion".into(), Value::Object(if_version));
    if force {
        b.insert("force".into(), Value::Bool(true));
    }
    Ok(Some(Value::Object(b)))
}

#[cfg(test)]
mod tests;
