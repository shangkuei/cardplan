//! `plan show` and `plan edit`.
//!
//! `plan edit` sends a PATCH of the settings that change, with the plan's version: from
//! flags, or from the settings edited in `$EDITOR`. Lists (lanes, phases, links) are
//! sent whole.

use super::card::{Edited, Editor, View, not_cardplan};
use super::{Get, Prepared, args, body, read_body_file};
use crate::cli::{Command, PlanCommand, PlanEdit};
use crate::client::{Answer, Api, Failure, Method, parse};
use crate::editor;
use crate::output;
use crate::target::{self, PlanRef};
use crate::write::{self, Media, Write};
use serde_json::{Map, Value, json};

/// The settings a plan edit writes (the editor shows them sorted by name).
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

/// Settings `--unset` clears (null), and lists it empties.
const NULLABLE: [&str; 5] = ["kicker", "lede", "revision", "preamble", "op_preamble"];
const LISTS: [&str; 3] = ["lanes", "phases", "links"];

/// The plan's content as YAML, exactly as the server exports it.
pub fn export(api: &dyn Api, plan: &PlanRef) -> Result<String, Failure> {
    api.get_as(&format!("{}/export", plan_path(plan)), "application/yaml")
}

fn plan_path(plan: &PlanRef) -> String {
    format!("/api/v1/plans/{}/{}", plan.project, plan.plan)
}

/// The path an apply of `plan` posts to, a check's or a write's.
fn apply_path(plan: &PlanRef, check: bool, if_version: Option<u64>) -> String {
    let mut query = Vec::new();
    if check {
        query.push("check=1".to_owned());
    }
    if let Some(v) = if_version {
        query.push(format!("ifVersion={v}"));
    }
    let mut path = format!("{}/apply", plan_path(plan));
    if !query.is_empty() {
        path = format!("{path}?{}", query.join("&"));
    }
    path
}

/// `apply` as a write: the file's bytes, sent as they are, to the plan.
pub(super) fn apply_write(plan: &PlanRef, body: Vec<u8>, if_version: Option<u64>) -> Write {
    let mut rerun = args(&["apply"]);
    rerun.push(format!("--plan={}", plan.full()));
    if let Some(v) = if_version {
        rerun.push(format!("--if-version={v}"));
    }
    Write {
        method: Method::Post,
        path: apply_path(plan, false, if_version),
        body,
        rerun,
        content: true,
        media: Media::Yaml,
    }
}

/// `apply --check`: what the file would change, as the server answers it. A check writes
/// nothing, so it carries no write id and is simply sent again.
pub fn check(
    api: &dyn Api,
    plan: &PlanRef,
    body: &[u8],
    if_version: Option<u64>,
) -> Result<Value, Failure> {
    let path = apply_path(plan, true, if_version);
    let answer = match api.send_as(
        Method::Post,
        &path,
        Some(body),
        None,
        Media::Yaml.content_type(),
    ) {
        Answer::Definite { status, body } => parse(status, &body)?,
        Answer::NotSent { reason } => return Err(Failure::Local(reason)),
        Answer::Unknown { reason } => {
            return Err(Failure::Local(format!(
                "the check failed ({reason}); it writes nothing, so run it again"
            )));
        }
    };
    if !answer["changes"].is_object() {
        return Err(not_cardplan());
    }
    Ok(answer)
}

/// The lines naming what an apply's `changes` hold, two spaces in; none for no change.
fn change_lines(changes: &Value) -> Vec<String> {
    let names = |at: &str| -> Vec<String> {
        changes
            .pointer(at)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(output::cell)
            .collect()
    };
    let numbers: Vec<String> = changes
        .pointer("/cards/reserved")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|n| {
            format!(
                "{} {} {}",
                output::cell(&n["card"]),
                output::cell(&n["namespace"]),
                output::cell(&n["value"])
            )
        })
        .collect();
    let mut lines = Vec::new();
    for (label, items) in [
        ("plan", names("/plan")),
        ("schemas", names("/schemas")),
        ("milestones added", names("/milestones/added")),
        ("milestones changed", names("/milestones/changed")),
        ("decisions added", names("/decisions/added")),
        ("decisions superseded", names("/decisions/superseded")),
        ("findings added", names("/findings/added")),
        ("findings changed", names("/findings/changed")),
        ("cards added", names("/cards/added")),
        ("cards changed", names("/cards/changed")),
        ("numbers reserved", numbers),
    ] {
        if !items.is_empty() {
            lines.push(format!("  {label}: {}", items.join(", ")));
        }
    }
    lines
}

/// What `apply --check` prints.
pub fn check_text(plan: &PlanRef, answer: &Value) -> String {
    let lines = change_lines(&answer["changes"]);
    if lines.is_empty() {
        return format!(
            "No changes to {} (version {})\n",
            plan.full(),
            output::cell(&answer["version"])
        );
    }
    // The version read, so an apply can pass it as `--if-version`.
    format!(
        "Applying the file to {} (version {}) would change:\n{}\n",
        plan.full(),
        output::cell(&answer["version"]),
        lines.join("\n")
    )
}

/// The line an apply prints once the server took it.
pub(super) fn applied_line(plan: &str, response: &Value, default: Option<&str>) -> String {
    let full = target::plan(plan, default).map_or_else(|_| plan.to_owned(), |p| p.full());
    let head = format!(
        "Applied to {full} (version {})",
        output::cell(&response["version"])
    );
    let lines = change_lines(&response["changes"]);
    if lines.is_empty() {
        return format!("{head}: no changes");
    }
    format!("{head}:\n{}", lines.join("\n"))
}

/// Reads the plan; refuses an answer without a plan object.
pub(super) fn read_plan(get: &mut Get<'_>, plan: &PlanRef) -> Result<Value, Failure> {
    let shown = get(&plan_path(plan))?;
    if !shown["plan"].is_object() {
        return Err(not_cardplan());
    }
    Ok(shown)
}

/// `plan show`; `None` for any other command.
pub fn view(
    command: &Command,
    default: Option<&str>,
    get: &mut Get<'_>,
) -> Result<Option<View>, Failure> {
    let Command::Plan(PlanCommand::Show { plan }) = command else {
        return Ok(None);
    };
    let plan = target::plan(plan, default)?;
    let shown = read_plan(get, &plan)?;
    Ok(Some(View {
        text: show(&plan, &shown),
        json: shown,
    }))
}

/// A card reference as the plan read gives it: a code, a hidden card or none.
pub(super) fn reference(value: &Value) -> String {
    if value["hidden"] == true {
        "(a card you cannot read)".into()
    } else if value.is_null() {
        "(no card of the project)".into()
    } else {
        output::cell(value)
    }
}

fn list<'a>(shown: &'a Value, key: &str) -> &'a [Value] {
    shown[key].as_array().map_or(&[], Vec::as_slice)
}

/// The workflows `--workflow` flags give: NAME for the default, TYPE=NAME for one type.
pub(super) fn workflows(args: &[String]) -> Result<Value, Failure> {
    let mut out = Map::new();
    for arg in args {
        let (ty, name) = match arg.contains('=') {
            true => pair("workflow", arg, "NAME or TYPE=NAME")?,
            false => ("default", arg.as_str()),
        };
        if out.insert(ty.to_owned(), Value::from(name)).is_some() {
            return Err(Failure::Local(format!("--workflow {ty} is given twice")));
        }
    }
    if !out.contains_key("default") {
        return Err(Failure::Local(
            "--workflow: give one without TYPE, for the cards of the other types".into(),
        ));
    }
    Ok(Value::Object(out))
}

/// The plan's default workflow, then those of single types: `merge (code: merge-pr)`.
pub(super) fn workflow_names(workflows: &Value) -> String {
    let own: Vec<String> = (workflows.as_object().into_iter().flatten())
        .filter(|(ty, _)| *ty != "default")
        .map(|(ty, name)| format!("{}: {}", output::cell(&json!(ty)), output::cell(name)))
        .collect();
    let default = output::cell(&workflows["default"]);
    match own.is_empty() {
        true => default,
        false => format!("{default} ({})", own.join(", ")),
    }
}

/// A plan for people: its head and settings, then each list, then its cards.
fn show(plan: &PlanRef, shown: &Value) -> String {
    let at = |p: &str| output::cell(shown.pointer(p).unwrap_or(&Value::Null));
    let mut out = format!("{}  {}\n", plan.full(), at("/plan/title"));
    for key in ["kicker", "revision"] {
        if !shown["plan"][key].is_null() {
            out.push_str(&format!("{key}: {}\n", at(&format!("/plan/{key}"))));
        }
    }
    out.push_str(&format!(
        "workflow: {}  status: {}  version: {}\n",
        workflow_names(&shown["plan"]["workflows"]),
        at("/plan/status"),
        at("/plan/version"),
    ));
    for (key, label) in [("preamble", "preamble"), ("op_preamble", "op preamble")] {
        if let Some(text) = shown["plan"][key].as_str() {
            out.push_str(&format!(
                "{label}: {} lines (--json shows it)\n",
                text.lines().count()
            ));
        }
    }
    if let Some(lede) = shown["plan"]["lede"].as_str() {
        // Line by line, so hidden characters print as `?` and the lines stay.
        out.push('\n');
        for line in lede.trim_end().lines() {
            // A tab is not hidden text: it indents.
            out.push_str(&output::cell(&Value::from(line.replace('\t', "    "))));
            out.push('\n');
        }
    }
    let links = list(shown, "links");
    if !links.is_empty() {
        out.push_str("\nlinks:\n");
        for l in links {
            out.push_str(&format!(
                "  {}  {}\n",
                output::cell(&l["label"]),
                output::cell(&l["url"])
            ));
        }
    }
    for (key, heading) in [
        (
            "lanes",
            match shown["plan"]["lane_label"].as_str() {
                Some(l) if !l.is_empty() => format!("lanes ({})", at("/plan/lane_label")),
                _ => "lanes".to_owned(),
            },
        ),
        ("phases", "phases".to_owned()),
    ] {
        let items = list(shown, key);
        if items.is_empty() {
            continue;
        }
        out.push_str(&format!("\n{heading}:\n"));
        let rows: Vec<Vec<String>> = items
            .iter()
            .map(|s| {
                ["key", "title", "note"]
                    .iter()
                    .map(|k| output::cell(&s[*k]))
                    .collect()
            })
            .collect();
        out.push_str(&indent(&output::table(&["KEY", "TITLE", "NOTE"], &rows)));
    }
    let milestones = list(shown, "milestones");
    if !milestones.is_empty() {
        out.push_str("\nmilestones:\n");
        let rows: Vec<Vec<String>> = milestones
            .iter()
            .map(|m| {
                let deps: Vec<String> = list(m, "deps").iter().map(reference).collect();
                vec![
                    output::cell(&m["code"]),
                    output::cell(&m["title"]),
                    output::cell(&m["lane"]),
                    deps.join(", "),
                ]
            })
            .collect();
        out.push_str(&indent(&output::table(
            &["CODE", "TITLE", "LANE", "WAITS ON"],
            &rows,
        )));
    }
    let decisions = list(shown, "decisions");
    if !decisions.is_empty() {
        out.push_str("\ndecisions:\n");
        for d in decisions {
            let reopened = if d["reopened"] == true {
                " (reopened)"
            } else {
                ""
            };
            out.push_str(&format!(
                "  {}{reopened}  {}  {}\n",
                output::cell(&d["title"]),
                output::cell(&d["decided_at"]),
                // A decision may have no card.
                if d["card"].is_null() {
                    "-".to_owned()
                } else {
                    reference(&d["card"])
                },
            ));
        }
    }
    let cards = list(shown, "cards");
    out.push_str(&format!("\ncards: {}\n", cards.len()));
    if shown["stats"].is_object() {
        let n = |k: &str| output::cell(&shown["stats"][k]);
        out.push_str(&format!(
            "open {} (ready {}, to decide {}, waiting {})  doing {}  later {}  closed {} (done {}, merged {})\n",
            n("open"),
            n("ready"),
            n("to_decide"),
            n("wait"),
            n("doing"),
            n("later"),
            n("closed"),
            n("done"),
            n("merged"),
        ));
        match shown["stats"]["unknown"].as_u64() {
            None | Some(0) => {}
            Some(1) => out.push_str(
                "1 card the server could not place (bad stored data; the server logs it)\n",
            ),
            Some(u) => out.push_str(&format!(
                "{u} cards the server could not place (bad stored data; the server logs them)\n"
            )),
        }
    }
    if !cards.is_empty() {
        let rows: Vec<Vec<String>> = cards
            .iter()
            .map(|c| {
                let cell = |p: &str| output::cell(c.pointer(p).unwrap_or(&Value::Null));
                vec![
                    cell("/code"),
                    cell("/title"),
                    cell("/fields/workflow/state"),
                    cell("/readiness"),
                    cell("/fields/plan/lane"),
                ]
            })
            .collect();
        out.push_str(&indent(&output::table(
            &["CODE", "TITLE", "STATE", "READINESS", "LANE"],
            &rows,
        )));
    }
    out
}

fn indent(table: &str) -> String {
    table.lines().map(|l| format!("  {l}\n")).collect()
}

/// The settings of the plan read that a PATCH writes, as the editor shows them.
fn projection(shown: &Value) -> Result<Value, Failure> {
    let mut out = Map::new();
    for key in SETTINGS {
        let value = if LISTS.contains(&key) {
            let Some(items) = shown[key].as_array() else {
                return Err(not_cardplan());
            };
            Value::Array(items.clone())
        } else {
            shown["plan"].get(key).cloned().unwrap_or(Value::Null)
        };
        out.insert(key.into(), value);
    }
    Ok(Value::Object(out))
}

/// The plan's version in its read; `hint` says what to do when it is not a whole
/// number.
pub(super) fn version_of(shown: &Value, hint: &str) -> Result<u64, Failure> {
    shown["plan"]["version"]
        .as_u64()
        .ok_or_else(|| Failure::Local(format!("the plan's version is not a whole number; {hint}")))
}

/// The PATCH body: the settings of `edited` that differ from `original`, and the
/// version. `None` when nothing changed.
fn patch(original: &Value, edited: &Value, version: u64) -> Result<Option<Value>, Failure> {
    let Some(edited) = edited.as_object() else {
        return Err(Failure::Local(
            "the edited file must hold one JSON object of plan settings; nothing was sent".into(),
        ));
    };
    if let Some(key) = edited.keys().find(|k| !SETTINGS.contains(&k.as_str())) {
        return Err(Failure::Local(format!(
            "`{key}` is not a plan setting an edit can write (the settings are {}); nothing was sent",
            SETTINGS.join(", ")
        )));
    }
    let mut b = Map::new();
    for key in SETTINGS {
        let before = &original[key];
        // A setting taken out of the file stays as it is.
        let Some(after) = edited.get(key) else {
            continue;
        };
        if after != before {
            b.insert(key.into(), after.clone());
        }
    }
    if b.is_empty() {
        return Ok(None);
    }
    b.insert("ifVersion".into(), json!({ "plan": version }));
    Ok(Some(Value::Object(b)))
}

/// `KEY=VALUE` of a `flag`.
pub(super) fn pair<'a>(
    flag: &str,
    arg: &'a str,
    form: &str,
) -> Result<(&'a str, &'a str), Failure> {
    arg.split_once('=')
        .filter(|(k, v)| !k.is_empty() && !v.is_empty())
        .ok_or_else(|| Failure::Local(format!("--{flag} `{arg}` is not {form}")))
}

/// Lanes or phases from `--lane`/`--phase` flags; a key the plan has keeps its note.
fn sections(flag: &str, args: &[String], current: &[Value]) -> Result<Value, Failure> {
    let mut out: Vec<Value> = Vec::new();
    for arg in args {
        let (key, title) = pair(flag, arg, "KEY=TITLE")?;
        if out.iter().any(|s| s["key"] == key) {
            return Err(Failure::Local(format!("--{flag} {key} is given twice")));
        }
        let note = current
            .iter()
            .find(|s| s["key"] == key)
            .map_or(Value::Null, |s| s["note"].clone());
        out.push(json!({"key": key, "title": title, "note": note}));
    }
    Ok(Value::Array(out))
}

fn read_text(path: &std::path::Path) -> Result<String, Failure> {
    std::fs::read_to_string(path)
        .map_err(|e| Failure::Local(format!("cannot read {}: {e}", path.display())))
}

/// The PATCH `plan edit` makes; `None` for any other command.
pub fn prepare(
    command: &Command,
    default: Option<&str>,
    get: &mut Get<'_>,
    editor: &mut dyn Editor,
) -> Result<Option<Edited>, Failure> {
    let Command::Plan(PlanCommand::Edit(edit)) = command else {
        return Ok(None);
    };
    let PlanEdit {
        plan,
        title,
        kicker,
        lede,
        revision,
        workflows: given_workflows,
        moves,
        lane_label,
        preamble_file,
        op_preamble_file,
        lanes,
        phases,
        links,
        unset,
        if_version,
        from_file,
        write,
    } = edit.as_ref();
    // A bad --write-id is refused before any read.
    write::write_id(write.write_id.as_deref())?;
    let plan = target::plan(plan, default)?;
    let texts = [
        ("title", title),
        ("kicker", kicker),
        ("lede", lede),
        ("revision", revision),
        ("lane_label", lane_label),
    ];
    let files = [
        ("preamble", preamble_file),
        ("op_preamble", op_preamble_file),
    ];
    let flags = !given_workflows.is_empty()
        || texts.iter().any(|(_, v)| v.is_some())
        || files.iter().any(|(_, v)| v.is_some())
        || !lanes.is_empty()
        || !phases.is_empty()
        || !links.is_empty()
        || !unset.is_empty();
    let mut edit_file = None;
    let bytes = match from_file {
        Some(file) => read_body_file(file)?,
        None if flags => {
            let mut b = Map::new();
            // The arguments first: checking them needs no read.
            for key in unset {
                if !NULLABLE.contains(&key.as_str()) && !LISTS.contains(&key.as_str()) {
                    return Err(Failure::Local(format!(
                        "--unset {key}: only kicker, lede, revision, preamble, op_preamble, lanes, phases or links can be unset"
                    )));
                }
                let value = if LISTS.contains(&key.as_str()) {
                    json!([])
                } else {
                    Value::Null
                };
                if b.insert(key.clone(), value).is_some() {
                    return Err(Failure::Local(format!("--unset {key} is given twice")));
                }
            }
            let mut set = |key: &str, value: Value| -> Result<(), Failure> {
                if b.insert(key.into(), value).is_some() {
                    return Err(Failure::Local(format!(
                        "{key} is both set and unset; give one"
                    )));
                }
                Ok(())
            };
            for (key, value) in texts {
                if let Some(v) = value {
                    set(key, Value::from(v.as_str()))?;
                }
            }
            if !given_workflows.is_empty() {
                set("workflows", workflows(given_workflows)?)?;
            }
            if !moves.is_empty() {
                set("state_map", super::workflow::state_map(moves)?)?;
            }
            for (key, file) in files {
                if file.is_some() && unset.iter().any(|u| u == key) {
                    return Err(Failure::Local(format!(
                        "{key} is both set and unset; give one"
                    )));
                }
            }
            for (key, file) in files {
                if let Some(path) = file {
                    set(key, Value::from(read_text(path)?))?;
                }
            }
            let mut link_items = Vec::new();
            for arg in links {
                let (label, url) = pair("link", arg, "LABEL=URL")?;
                link_items.push(json!({"label": label, "url": url}));
            }
            if !links.is_empty() {
                set("links", Value::Array(link_items))?;
            }
            // Checked before the read: an empty plan has no notes to keep.
            sections("lane", lanes, &[])?;
            sections("phase", phases, &[])?;
            for (key, given) in [("lanes", lanes), ("phases", phases)] {
                if !given.is_empty() && unset.iter().any(|u| u == key) {
                    return Err(Failure::Local(format!(
                        "{key} is both set and unset; give one"
                    )));
                }
            }
            // Lanes and phases keep the notes the plan has, so they need the read; so
            // does a version left out.
            let read = if if_version.is_none() || !lanes.is_empty() || !phases.is_empty() {
                Some(read_plan(get, &plan)?)
            } else {
                None
            };
            let version = match (if_version, &read) {
                (Some(v), None) => *v,
                (given, Some(r)) => {
                    let hint = if lanes.is_empty() && phases.is_empty() {
                        "pass --if-version"
                    } else {
                        "--lane and --phase need it to keep the notes; check the server address"
                    };
                    let read = version_of(r, hint)?;
                    // The notes kept are the read's: sent with another version they
                    // could write over a newer edit.
                    if let Some(v) = given.filter(|v| *v != read) {
                        return Err(Failure::Local(format!(
                            "the plan is at version {read}, not {v}; the CLI sends the notes of the lanes and phases it read at version {read}, so check the plan and pass --if-version {read}"
                        )));
                    }
                    read
                }
                (None, None) => unreachable!("a version left out is read"),
            };
            for (key, flag, given) in [("lanes", "lane", lanes), ("phases", "phase", phases)] {
                if given.is_empty() {
                    continue;
                }
                let current = match read.as_ref().map(|r| &r[key]) {
                    Some(Value::Array(items)) => items.as_slice(),
                    _ => return Err(not_cardplan()),
                };
                set(key, sections(flag, given, current)?)?;
            }
            b.insert("ifVersion".into(), json!({ "plan": version }));
            body(&Value::Object(b))
        }
        None => {
            if if_version.is_some() {
                return Err(Failure::Local(
                    "--if-version goes with setting flags; the editor takes the version of the plan it opens".into(),
                ));
            }
            editor.ready().map_err(|e| match e {
                Failure::Local(_) => Failure::Local(
                    "EDITOR is not set (cardplan reads EDITOR only): set it, or name the changes with flags such as --title, --lane or --unset".into(),
                ),
                other => other,
            })?;
            let shown = read_plan(get, &plan)?;
            let version = version_of(&shown, "name the change with flags and pass --if-version")?;
            let original = projection(&shown)?;
            let saved = editor.edit(&original)?;
            match patch(&original, &saved.value, version) {
                Err(Failure::Local(m)) => {
                    return Err(Failure::Local(format!(
                        "{m}; your edit is kept in {}",
                        saved.file.display()
                    )));
                }
                Err(e) => return Err(e),
                Ok(None) => {
                    editor::remove(&saved.file);
                    return Ok(Some(Edited::Unchanged(format!("plan {}", plan.full()))));
                }
                Ok(Some(b)) => {
                    edit_file = Some(saved.file);
                    body(&b)
                }
            }
        }
    };
    let w = Write {
        method: Method::Patch,
        path: plan_path(&plan),
        body: bytes,
        rerun: args(&["plan", "edit", &plan.full()]),
        content: true,
        media: Media::Json,
    };
    Ok(Some(Edited::Write(Prepared {
        from_file: from_file.clone(),
        edit_file,
        ..Prepared::new(w, write)?
    })))
}

/// The line printed after a plan edit succeeds. It names only the version: a write that
/// changed nothing answers the version it had.
pub fn done_line(plan: &str, response: &Value, default: Option<&str>) -> String {
    let full = target::plan(plan, default).map_or_else(|_| plan.to_owned(), |p| p.full());
    format!(
        "Plan {full} is at version {}",
        output::cell(&response["version"])
    )
}

#[cfg(test)]
mod tests;
