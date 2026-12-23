//! Card and link commands.

use super::{Get, Prepared, args, body, read_body_file};
use crate::cli::{CardCommand, Command, LinkArgs, LinkCommand, NewLink};
use crate::client::{Failure, Method};
use crate::output;
use crate::target::{self, CardRef, PlanRef};
use crate::write::{self, Media, Write};
use cardplan_core::module::{ModuleType, builtin_schema};
use cardplan_core::schema::{FieldType, ScalarType};
use serde_json::{Map, Value, json};

/// What a read command shows: the server's JSON, and the text for people.
pub struct View {
    pub json: Value,
    pub text: String,
}

/// `card show` and `card ls`; `None` for any other command.
pub fn view(
    command: &Command,
    default: Option<&str>,
    get: &mut Get<'_>,
) -> Result<Option<View>, Failure> {
    let view = match command {
        Command::Card(CardCommand::Show { card }) => {
            let card = target::card(card, default)?;
            let shown = get(&card_path(&card))?;
            if !shown.is_object() || !shown["fields"].is_object() {
                return Err(not_cardplan());
            }
            View {
                text: show(&card, &shown),
                json: shown,
            }
        }
        Command::Card(CardCommand::Ls {
            plan,
            ready,
            state,
            type_name,
            filters,
        }) => {
            let mut query = Vec::new();
            for (key, value) in [("state", state), ("type", type_name)] {
                if let Some(v) = value {
                    query.push(format!("{key}={}", encode(v)));
                }
            }
            if *ready {
                query.push("readiness=ready".into());
            }
            let mut seen = std::collections::HashSet::new();
            for filter in filters {
                let (path, value) = assignment(filter)?;
                if !seen.insert(path) {
                    return Err(Failure::Local(format!(
                        "--where {path} is given twice; give each field once"
                    )));
                }
                // Card references are matched as codes of the project, not PROJECT/CODE.
                let reference = matches!(
                    path,
                    "links.start" | "links.finish" | "lifecycle.merged_into"
                );
                if reference && !target::valid_code(value) {
                    return Err(Failure::Local(format!(
                        "--where {path} takes a card code of the project, such as C3"
                    )));
                }
                query.push(format!("f.{path}={}", encode(value)));
            }
            let plans = match plan {
                Some(p) => vec![target::plan(p, default)?],
                None => {
                    let project = target::project(None, default)?;
                    let listed = get(&format!("/api/v1/plans?project={project}"))?;
                    let Some(plans) = listed["plans"].as_array() else {
                        return Err(not_cardplan());
                    };
                    let mut slugs = Vec::new();
                    for slug in plans.iter().map(|p| p["slug"].as_str()) {
                        match slug {
                            Some(slug) if target::valid_slug(slug) => slugs.push(slug),
                            _ => return Err(not_cardplan()),
                        }
                    }
                    slugs
                        .into_iter()
                        .map(|slug| PlanRef {
                            project: project.clone(),
                            plan: slug.to_owned(),
                        })
                        .collect()
                }
            };
            let mut cards = Vec::new();
            let mut skipped = 0;
            for p in &plans {
                let mut path = format!("/api/v1/plans/{}/{}/cards", p.project, p.plan);
                if !query.is_empty() {
                    path = format!("{path}?{}", query.join("&"));
                }
                let listed = match get(&path) {
                    // Indexing is per plan: across plans, one that does not index a
                    // --where field is skipped, with a warning.
                    // So are types: a value one plan's field takes, another's may refuse.
                    Err(Failure::Api { body, .. })
                        if plan.is_none()
                            && (body["code"] == "field_not_indexed"
                                || (body["code"] == "field_invalid"
                                    && body["detail"]["path"]
                                        .as_str()
                                        .is_some_and(|p| p.starts_with("?f.")))) =>
                    {
                        let why = if body["code"] == "field_not_indexed" {
                            "does not index a --where field"
                        } else {
                            "refuses a --where value"
                        };
                        errln!(
                            "warning: plan {} {why}; skipped",
                            output::cell(&Value::from(p.plan.as_str()))
                        );
                        skipped += 1;
                        continue;
                    }
                    other => other?,
                };
                let Some(found) = listed["cards"].as_array() else {
                    return Err(not_cardplan());
                };
                if !found.iter().all(Value::is_object) {
                    return Err(not_cardplan());
                }
                for card in found {
                    let mut card = card.clone();
                    card["plan"] = Value::from(p.plan.clone());
                    cards.push(card);
                }
            }
            if skipped > 0 && skipped == plans.len() {
                return Err(Failure::Local(
                    "no plan could apply the --where filters: each one does not index a field or refuses its value; check the names and values".into(),
                ));
            }
            View {
                text: card_table(&cards),
                json: json!({ "cards": cards }),
            }
        }
        _ => return Ok(None),
    };
    Ok(Some(view))
}

pub(super) fn not_cardplan() -> Failure {
    Failure::Local(
        "the server answered without cardplan's JSON, so this is not cardplan's answer: check the server address".into(),
    )
}

/// A query value, percent-encoded except for unreserved characters.
pub(super) fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

pub(super) fn card_path(card: &CardRef) -> String {
    format!("/api/v1/cards/{}/{}", card.project, card.code)
}

/// ` (archived)`, ` (merged)` or both for a card that is no longer live.
fn lifecycle_mark(card: &Value) -> String {
    let set = |p: &str| card.pointer(p).is_some_and(|v| !v.is_null());
    let marks: Vec<&str> = [
        ("/fields/lifecycle/archived_at", "archived"),
        ("/fields/lifecycle/merged_into", "merged"),
    ]
    .into_iter()
    .filter(|(p, _)| set(p))
    .map(|(_, m)| m)
    .collect();
    if marks.is_empty() {
        String::new()
    } else {
        format!(" ({})", marks.join(", "))
    }
}

fn card_table(cards: &[Value]) -> String {
    let columns = [
        ("PLAN", "/plan"),
        ("CARD", "/code"),
        ("STATE", "/fields/workflow/state"),
        ("TYPE", "/fields/type/name"),
        ("READINESS", "/readiness"),
        ("TITLE", "/title"),
    ];
    let rows: Vec<Vec<String>> = cards
        .iter()
        .map(|c| {
            columns
                .iter()
                .map(|(header, at)| {
                    let cell = output::cell(c.pointer(at).unwrap_or(&Value::Null));
                    if *header != "STATE" {
                        return cell;
                    }
                    // The listing keeps archived and merged cards: say so.
                    format!("{cell}{}", lifecycle_mark(c))
                })
                .collect()
        })
        .collect();
    let headers: Vec<&str> = columns.iter().map(|(h, _)| *h).collect();
    output::table(&headers, &rows)
}

/// How a card the token cannot read shows.
const UNREADABLE: &str = "(a card you cannot read)";

/// A card for people: the head, its state and links, then each schema's fields.
fn show(card: &CardRef, shown: &Value) -> String {
    let at = |p: &str| output::cell(shown.pointer(p).unwrap_or(&Value::Null));
    let mut out = format!("{}/{}  {}\n", card.project, at("/code"), at("/title"));
    // A single read carries no readiness; `card ls` shows it.
    out.push_str(&format!(
        "state: {}{}  type: {}\n",
        at("/fields/workflow/state"),
        lifecycle_mark(shown),
        at("/fields/type/name"),
    ));
    if shown.pointer("/fields/workflow/claimed") == Some(&Value::Bool(true)) {
        out.push_str(&format!(
            "claimed since {}\n",
            at("/fields/workflow/claimed_at")
        ));
    }
    let mut lines = Vec::new();
    let items = shown
        .pointer("/fields/links/items")
        .and_then(Value::as_array);
    for item in items.into_iter().flatten() {
        let to = if item["hidden"] == true {
            UNREADABLE.to_owned()
        } else if item["to"].is_null() {
            "(no card of the project)".to_owned()
        } else {
            output::cell(&item["to"])
        };
        lines.push(format!("  {} {to}", output::cell(&item["kind"])));
    }
    if !lines.is_empty() || shown["versions"]["links"].is_u64() {
        out.push_str("links:");
        if let Some(v) = shown["versions"]["links"].as_u64() {
            out.push_str(&format!(" v{v}"));
        }
        out.push('\n');
        for line in lines {
            out.push_str(&line);
            out.push('\n');
        }
    }
    if shown["blocks"].is_null() {
        out.push_str("blocks: unknown (the server could not work it out)\n");
    }
    let blocks = shown["blocks"].as_array();
    if blocks.is_some_and(|b| !b.is_empty()) {
        out.push_str("blocks:\n");
        for b in blocks.into_iter().flatten() {
            let from = if b["hidden"] == true {
                UNREADABLE.to_owned()
            } else {
                output::cell(&b["ref"])
            };
            out.push_str(&format!("  {} {from}\n", output::cell(&b["kind"])));
        }
    }
    let empty = Map::new();
    let fields = shown["fields"].as_object().unwrap_or(&empty);
    for (schema, value) in fields {
        if schema == "links" {
            continue;
        }
        let version = shown["versions"].get(schema).map(output::cell);
        let schema = output::cell(&Value::from(schema.as_str()));
        out.push_str(&match version {
            Some(v) => format!("[{schema}] v{v}\n"),
            None => format!("[{schema}]\n"),
        });
        for (name, v) in value.as_object().unwrap_or(&empty) {
            // Store ids, which no command takes.
            if schema == "plan" && matches!(name.as_str(), "project_id" | "plan_id") {
                continue;
            }
            let name = output::cell(&Value::from(name.as_str()));
            let v = if v["hidden"] == true {
                UNREADABLE.to_owned()
            } else {
                output::cell(v)
            };
            out.push_str(&format!("  {name}: {v}\n"));
        }
    }
    out
}

/// `SCHEMA.FIELD=VALUE`, split.
fn assignment(arg: &str) -> Result<(&str, &str), String> {
    let (path, value) = arg
        .split_once('=')
        .ok_or_else(|| format!("`{arg}` is not SCHEMA.FIELD=VALUE"))?;
    let (schema, field) = path
        .split_once('.')
        .ok_or_else(|| format!("`{path}` is not SCHEMA.FIELD"))?;
    if !target::valid_name(schema) || !target::valid_name(field) {
        return Err(format!("`{path}` is not SCHEMA.FIELD"));
    }
    Ok((path, value))
}

/// What a field holds, from the built-in schemas or the plan's merged data schemas and
/// plugins.
fn field_type(
    schema: &str,
    field: &str,
    merged: &mut dyn FnMut() -> Result<Value, Failure>,
) -> Result<FieldType, Failure> {
    if matches!(schema, "workflow" | "lifecycle" | "audit") {
        return Err(Failure::Local(format!(
            "{schema} is not set when a card is added; the server keeps it"
        )));
    }
    if let Some(builtin) = builtin_schema(schema) {
        let found = builtin.fields.iter().find(|f| f.name == field);
        return match found {
            Some(f) if f.server_managed => Err(Failure::Local(format!(
                "{schema}.{field} is set by the server"
            ))),
            Some(f) => match f.ty {
                ModuleType::Plain(ty) => Ok(ty),
                // Given as a code.
                ModuleType::CardRef => Ok(FieldType::Scalar(ScalarType::String)),
                ModuleType::LinkItems => Err(Failure::Local("use --link for links".into())),
            },
            None => Err(Failure::Local(format!(
                "the built-in schema {schema} has no field {field}"
            ))),
        };
    }
    let listed = merged()?;
    let definition = listed["schemas"]
        .as_array()
        .ok_or_else(not_cardplan)?
        .iter()
        .find(|s| s["name"] == schema && (s["kind"] == "data" || s["kind"] == "plugin"))
        .map(|s| &s["definition"]["properties"][field])
        .filter(|d| d.is_object())
        .ok_or_else(|| {
            Failure::Local(format!("the plan's schemas have no field {schema}.{field}"))
        })?;
    if definition["x-server-managed"] == true {
        return Err(Failure::Local(format!(
            "{schema}.{field} is set by the server"
        )));
    }
    let scalar = |v: &Value| v.as_str().and_then(ScalarType::parse);
    match definition["type"].as_str() {
        Some("array") => scalar(&definition["items"]["type"]).map(FieldType::Array),
        _ => scalar(&definition["type"]).map(FieldType::Scalar),
    }
    .ok_or_else(|| Failure::Local(format!("{schema}.{field} has a type the CLI does not know")))
}

/// `value` as JSON of the scalar type `ty`.
fn typed(value: &str, ty: ScalarType, path: &str) -> Result<Value, String> {
    let bad = || format!("{path}: `{value}` is not of type {}", ty.as_str());
    // Integers keep their digits (serde's number, not a round trip through f64);
    // other numbers go through f64, as on the server.
    let number = || {
        if value.trim() != value {
            return Err(bad());
        }
        serde_json::from_str::<serde_json::Number>(value).map_err(|_| bad())
    };
    Ok(match ty {
        ScalarType::String => Value::from(value),
        ScalarType::Integer => {
            let n = number()?;
            // Whole numbers written as 1.0 or 1e2 count, as the server counts them.
            let whole = n
                .as_f64()
                .is_some_and(|f| f.fract() == 0.0 && f >= -(2f64.powi(63)) && f < 2f64.powi(64));
            if !(n.is_i64() || n.is_u64() || whole) {
                return Err(bad());
            }
            Value::Number(n)
        }
        ScalarType::Number => Value::Number(number()?),
        ScalarType::Boolean => Value::from(value.parse::<bool>().map_err(|_| bad())?),
    })
}

/// Checks every `--set` argument, and every built-in field's value, before any schema is
/// read: `card add` (`add`) takes the type from `--type` instead.
fn check_sets(sets: &[String], add: bool) -> Result<(), Failure> {
    let mut scalars = std::collections::HashSet::new();
    for set in sets {
        let (path, value) = assignment(set)?;
        let (schema, field) = path.split_once('.').expect("checked by assignment");
        if add && schema == "type" {
            return Err(Failure::Local("use --type for the card's type".into()));
        }
        let builtin = builtin_schema(schema).is_some()
            || matches!(schema, "workflow" | "lifecycle" | "audit");
        if builtin {
            let found = field_type(schema, field, &mut || {
                unreachable!("a built-in needs no read")
            })?;
            let (FieldType::Scalar(ty) | FieldType::Array(ty)) = found;
            typed(value, ty, path)?;
            if matches!(found, FieldType::Scalar(_)) && !scalars.insert(path) {
                return Err(Failure::Local(format!("{path} is set twice")));
            }
        }
    }
    Ok(())
}

/// The `fields` that `--set` assignments make: repeated assignments to a list field
/// append, a repeated scalar is refused. `card add` (`add`) takes the type from `--type`
/// instead.
fn set_fields(
    sets: &[String],
    merged: &mut dyn FnMut() -> Result<Value, Failure>,
    add: bool,
) -> Result<Map<String, Value>, Failure> {
    check_sets(sets, add)?;
    let mut fields = Map::new();
    for set in sets {
        let (path, value) = assignment(set)?;
        let (schema, field) = path.split_once('.').expect("checked by assignment");
        let group = fields
            .entry(schema)
            .or_insert_with(|| Value::Object(Map::new()));
        let slot = &mut group[field];
        match field_type(schema, field, merged)? {
            FieldType::Scalar(ty) => {
                if !slot.is_null() {
                    return Err(Failure::Local(format!("{path} is set twice")));
                }
                *slot = typed(value, ty, path)?;
            }
            FieldType::Array(ty) => {
                let item = typed(value, ty, path)?;
                match slot {
                    Value::Array(items) => items.push(item),
                    _ => *slot = Value::Array(vec![item]),
                }
            }
        }
    }
    Ok(fields)
}

/// The version of `schema` on `card`, read from the server.
fn card_version(get: &mut Get<'_>, card: &CardRef, schema: &str) -> Result<u64, Failure> {
    let shown = get(&card_path(card))?;
    if !shown["fields"].is_object() {
        return Err(not_cardplan());
    }
    let Some(versions) = shown["versions"].as_object() else {
        return Err(not_cardplan());
    };
    // The server counts a schema the card has never written as version 0.
    match versions.get(schema) {
        None => Ok(0),
        Some(v) => v.as_u64().ok_or_else(|| {
            Failure::Local(format!(
                "the card's {schema} version is not a whole number; pass --if-version"
            ))
        }),
    }
}

/// The write a card or link command makes; `None` for any other command.
pub fn prepare(
    command: &Command,
    default: Option<&str>,
    get: &mut Get<'_>,
) -> Result<Option<Prepared>, Failure> {
    let prepared = match command {
        Command::Card(CardCommand::Add {
            code,
            plan,
            title,
            type_name,
            set,
            links,
            from_file,
            write,
            ..
        }) => {
            write::write_id(write.write_id.as_deref())?;
            let plan = target::plan(plan, default)?;
            let path = format!("/api/v1/plans/{}/{}/cards", plan.project, plan.plan);
            let body = match from_file {
                Some(file) => read_body_file(file)?,
                None => {
                    let code = code.as_deref().expect("clap requires CODE");
                    if !target::valid_code(code) {
                        return Err(Failure::Local(format!("`{code}` is not a card code")));
                    }
                    let mut schemas = None;
                    let mut merged = || -> Result<Value, Failure> {
                        if let Some(s) = &schemas {
                            return Ok(Value::clone(s));
                        }
                        let s = get(&plan.schemas_path())?;
                        schemas = Some(s.clone());
                        Ok(s)
                    };
                    // The links first: checking them needs no read.
                    let items = link_items(links)?;
                    let mut fields = set_fields(set, &mut merged, true)?;
                    fields.insert("type".into(), json!({ "name": type_name }));
                    if !items.is_empty() {
                        fields.insert("links".into(), json!({ "items": items }));
                    }
                    body(&json!({"code": code, "title": title, "fields": fields}))
                }
            };
            let w = Write {
                method: Method::Post,
                path,
                body,
                rerun: args(&["card", "add", &format!("--plan={}", plan.full())]),
                content: true,
                media: Media::Json,
            };
            Prepared {
                from_file: from_file.clone(),
                ..Prepared::new(w, write)?
            }
        }
        Command::Card(CardCommand::Archive {
            card,
            force,
            if_version,
            write,
        }) => lifecycle(get, default, card, true, *force, *if_version, write)?,
        Command::Card(CardCommand::Unarchive {
            card,
            if_version,
            write,
        }) => lifecycle(get, default, card, false, false, *if_version, write)?,
        Command::Link(LinkCommand::Add(a)) => link(get, default, a, true)?,
        Command::Link(LinkCommand::Rm(a)) => link(get, default, a, false)?,
        _ => return Ok(None),
    };
    Ok(Some(prepared))
}

fn link_items(links: &[NewLink]) -> Result<Vec<Value>, String> {
    links
        .iter()
        .map(|l| {
            if !target::valid_code(&l.to) {
                return Err(format!("`{}` is not a card code", l.to));
            }
            let kind = if l.finish { "finish" } else { "start" };
            Ok(json!({"to": l.to, "kind": kind}))
        })
        .collect()
}

fn lifecycle(
    get: &mut Get<'_>,
    default: Option<&str>,
    card: &str,
    archive: bool,
    force: bool,
    if_version: Option<u64>,
    write: &crate::cli::WriteOpts,
) -> Result<Prepared, Failure> {
    write::write_id(write.write_id.as_deref())?;
    let card = target::card(card, default)?;
    let version = match if_version {
        Some(v) => v,
        None => card_version(get, &card, "lifecycle")?,
    };
    let verb = if archive { "archive" } else { "unarchive" };
    let mut b = json!({"ifVersion": {"lifecycle": version}});
    let mut rerun = args(&["card", verb, &card.full()]);
    if force {
        b["force"] = Value::Bool(true);
        rerun.push("--force".into());
    }
    rerun.push(format!("--if-version={version}"));
    let w = Write {
        method: Method::Post,
        path: format!("{}/{verb}", card_path(&card)),
        body: body(&b),
        rerun,
        content: false,
        media: Media::Json,
    };
    Ok(Prepared::new(w, write)?)
}

fn link(
    get: &mut Get<'_>,
    default: Option<&str>,
    a: &LinkArgs,
    add: bool,
) -> Result<Prepared, Failure> {
    write::write_id(a.write.write_id.as_deref())?;
    let from = target::card(&a.from, default)?;
    if !target::valid_code(&a.to) {
        return Err(Failure::Local(format!(
            "`{}` is not a card code (links stay in one project)",
            a.to
        )));
    }
    let version = match a.if_version {
        Some(v) => v,
        None => card_version(get, &from, "links")?,
    };
    let kind = if a.finish { "finish" } else { "start" };
    let mut rerun = args(&["link", if add { "add" } else { "rm" }, &from.full(), &a.to]);
    if a.finish {
        rerun.push("--finish".into());
    }
    rerun.push(format!("--if-version={version}"));
    let w = Write {
        method: if add { Method::Post } else { Method::Delete },
        path: format!("{}/links", card_path(&from)),
        body: body(&json!({"to": a.to, "kind": kind, "ifVersion": {"links": version}})),
        rerun,
        content: false,
        media: Media::Json,
    };
    Ok(Prepared::new(w, &a.write)?)
}

/// The line printed after a card or link write succeeds.
pub fn done_line(command: &Command, response: &Value, default: Option<&str>) -> Option<String> {
    let full =
        |card: &str| target::card(card, default).map_or_else(|_| card.to_owned(), |c| c.full());
    Some(match command {
        Command::Card(CardCommand::Add { plan, .. }) => {
            let code = output::cell(&response["code"]);
            match target::plan(plan, default) {
                Ok(plan) => format!("Added card {}/{code}", plan.project),
                Err(_) => format!("Added card {code}"),
            }
        }
        Command::Card(CardCommand::Edit { card, .. }) => format!("Edited {}", full(card)),
        Command::Card(CardCommand::Archive { card, .. }) => format!("Archived {}", full(card)),
        Command::Card(CardCommand::Unarchive { card, .. }) => {
            format!("Unarchived {}", full(card))
        }
        Command::Link(LinkCommand::Add(a)) => format!(
            "Linked {} to {} ({})",
            full(&a.from),
            a.to,
            if a.finish { "finish" } else { "start" }
        ),
        Command::Link(LinkCommand::Rm(a)) => {
            format!("Removed the link from {} to {}", full(&a.from), a.to)
        }
        _ => return None,
    })
}

mod edit;

pub use edit::{Edited, Editor, prepare as prepare_edit};

#[cfg(test)]
mod tests;
