//! `workflow`: the built-in workflows and a project's own.
//!
//! `workflow show --json` prints what `workflow add` and `workflow edit` read, so a change
//! is that file, edited. Writes are content writes: the rerun line names the saved request.

use super::card::{View, encode, not_cardplan};
use super::plan::pair;
use super::rows::items;
use super::{Get, Prepared, args, body, read_body_file, read_file};
use crate::cli::{Command, WorkflowCommand};
use crate::client::{Failure, Method};
use crate::output;
use crate::target;
use crate::write::{self, Media, Write};
use cardplan_core::workflow::Workflow;
use serde_json::{Map, Value, json};
use std::path::Path;

/// The parts of a workflow a file holds.
const PARTS: [&str; 3] = ["initial", "states", "transitions"];

/// The workflows of `project`, built-in ones first.
pub(super) fn listed(get: &mut Get<'_>, project: &str) -> Result<Value, Failure> {
    let listed = get(&path(project))?;
    items(&listed, "workflows")?;
    Ok(listed)
}

fn path(project: &str) -> String {
    format!("/api/v1/workflows/{}", encode(project))
}

fn find(get: &mut Get<'_>, project: &str, name: &str) -> Result<Value, Failure> {
    let listed = listed(get, project)?;
    let found = items(&listed, "workflows")?
        .iter()
        .find(|w| w["name"] == name);
    found.cloned().ok_or_else(|| {
        Failure::Local(format!(
            "{project} has no workflow {name}; see `workflow ls`"
        ))
    })
}

/// `workflow ls` and `workflow show`; `None` for any other command.
pub fn view(
    command: &Command,
    default: Option<&str>,
    get: &mut Get<'_>,
) -> Result<Option<View>, Failure> {
    let view = match command {
        Command::Workflow(WorkflowCommand::Ls { project }) => {
            let project = target::project(project.as_deref(), default)?;
            let json = listed(get, &project)?;
            let rows: Vec<Vec<String>> = items(&json, "workflows")?.iter().map(row).collect();
            let text = output::table(&["WORKFLOW", "KIND", "VERSION", "STATES"], &rows);
            View { text, json }
        }
        Command::Workflow(WorkflowCommand::Show { name, project }) => {
            let project = target::project(project.as_deref(), default)?;
            let json = find(get, &project, name)?;
            View {
                text: text(&json)?,
                json,
            }
        }
        _ => return Ok(None),
    };
    Ok(Some(view))
}

fn kind(workflow: &Value) -> &'static str {
    match workflow["builtin"] == true {
        true => "built-in",
        false => "project",
    }
}

fn row(workflow: &Value) -> Vec<String> {
    let states = workflow["states"].as_array().into_iter().flatten();
    let states: Vec<String> = states.map(|s| output::cell(&s["key"])).collect();
    vec![
        output::cell(&workflow["name"]),
        kind(workflow).into(),
        output::cell(&workflow["version"]),
        states.join(", "),
    ]
}

/// A workflow for people: its states, then its moves.
fn text(workflow: &Value) -> Result<String, Failure> {
    let cell = |v: &Value, key: &str| output::cell(&v[key]);
    let states: Vec<Vec<String>> = items(workflow, "states")?
        .iter()
        .map(|s| {
            vec![
                cell(s, "key"),
                cell(s, "label"),
                cell(s, "class"),
                rules(&s["rules"]),
            ]
        })
        .collect();
    let moves: Vec<Vec<String>> = items(workflow, "transitions")?
        .iter()
        .map(|t| {
            let by = t["by"].as_array().into_iter().flatten();
            let by: Vec<String> = by.map(output::cell).collect();
            vec![
                cell(t, "from"),
                cell(t, "to"),
                by.join(", "),
                rules(&t["rules"]),
            ]
        })
        .collect();
    Ok(format!(
        "{}  {}  version: {}  new cards start in: {}\n\n{}\n{}",
        cell(workflow, "name"),
        kind(workflow),
        cell(workflow, "version"),
        cell(workflow, "initial"),
        output::table(&["STATE", "LABEL", "CLASS", "RULES"], &states),
        output::table(&["FROM", "TO", "BY", "RULES"], &moves),
    ))
}

/// Rules on one line: `require_field field=workflow.pr; record_decision`.
fn rules(rules: &Value) -> String {
    let one = |rule: &Value| {
        let settings = rule.as_object().into_iter().flatten();
        let settings = settings.filter(|(key, _)| *key != "rule");
        let settings =
            settings.map(|(key, v)| format!(" {}={}", output::cell(&json!(key)), output::cell(v)));
        output::cell(&rule["rule"]) + &settings.collect::<String>()
    };
    let rules: Vec<String> = rules.as_array().into_iter().flatten().map(one).collect();
    rules.join("; ")
}

/// The states `--move` flags give, by the state cards leave.
pub(super) fn state_map(moves: &[String]) -> Result<Value, Failure> {
    let mut out = Map::new();
    for arg in moves {
        let (from, to) = pair("move", arg, "FROM=TO")?;
        if out.insert(from.to_owned(), to.into()).is_some() {
            return Err(Failure::Local(format!("--move {from} is given twice")));
        }
    }
    Ok(Value::Object(out))
}

/// The workflow a file holds, whole.
fn from_file(path: &Path) -> Result<Map<String, Value>, Failure> {
    let read: Value = serde_json::from_slice(&read_file(path)?)
        .map_err(|e| format!("{} is not JSON: {e}", path.display()))?;
    match read {
        Value::Object(map) => Ok(map),
        _ => Err(Failure::Local(format!(
            "{} does not hold a workflow (a JSON object)",
            path.display()
        ))),
    }
}

/// The parts of `file`; a key that is neither one nor in what `workflow show` prints is
/// refused, so a misspelt part is not left out in silence. The refusal cleans the key: a
/// file saved from `workflow show --json` holds the server's text.
fn parts(file: Map<String, Value>) -> Result<Map<String, Value>, Failure> {
    let known = ["name", "builtin", "version"];
    let unknown = |k: &&String| !PARTS.contains(&k.as_str()) && !known.contains(&k.as_str());
    if let Some(key) = file.keys().find(unknown) {
        return Err(Failure::Local(format!(
            "the file has `{}`: a workflow holds initial, states and transitions",
            output::clean(key)
        )));
    }
    let part = |(k, _): &(String, Value)| PARTS.contains(&k.as_str());
    Ok(file.into_iter().filter(part).collect())
}

/// `workflow add` and `workflow edit`; `None` for any other command.
pub fn prepare(
    command: &Command,
    default: Option<&str>,
    get: &mut Get<'_>,
) -> Result<Option<Prepared>, Failure> {
    let (verb, name, project, saved, opts) = match command {
        Command::Workflow(WorkflowCommand::Add {
            name,
            project,
            from_file,
            write,
            ..
        }) => ("add", name, project, from_file, write),
        Command::Workflow(WorkflowCommand::Edit {
            name,
            project,
            from_file,
            write,
            ..
        }) => ("edit", name, project, from_file, write),
        _ => return Ok(None),
    };
    // Before any file or version is read, so a bad id costs nothing.
    write::write_id(opts.write_id.as_deref())?;
    let project = target::project(project.as_deref(), default)?;
    let bytes = match (saved, command) {
        (Some(path), _) => read_body_file(path)?,
        (None, Command::Workflow(WorkflowCommand::Add { copy_of, file, .. })) => {
            let mut b = match (copy_of, file) {
                (None, Some(path)) => parts(from_file(path)?)?,
                (source, _) => Map::from_iter([("copy_of".to_owned(), json!(source))]),
            };
            b.insert("name".into(), json!(name));
            body(&Value::Object(b))
        }
        (
            None,
            Command::Workflow(WorkflowCommand::Edit {
                file,
                moves,
                if_version,
                ..
            }),
        ) => {
            let map = state_map(moves)?;
            let path = file.as_deref().expect("clap requires -f or --from-file");
            let read = from_file(path)?;
            // The version the file was printed at, so a later change is not written over.
            // Another workflow's says nothing about this one.
            let other = read.get("name").is_some_and(|n| *n != name.as_str())
                || read.get("builtin") == Some(&Value::Bool(true));
            let shown = match read
                .get("version")
                .filter(|_| !other && if_version.is_none())
            {
                None => None,
                Some(v) => Some(v.as_u64().ok_or_else(|| {
                    let v = output::clean(&v.to_string());
                    Failure::Local(format!("the file's version is {v}, not a whole number"))
                })?),
            };
            let mut b = parts(read)?;
            let version = match if_version.or(shown) {
                Some(v) => v,
                None => find(get, &project, name)?["version"]
                    .as_u64()
                    .ok_or_else(not_cardplan)?,
            };
            if !moves.is_empty() {
                b.insert("state_map".into(), map);
            }
            b.insert("ifVersion".into(), json!({"workflow": version}));
            body(&Value::Object(b))
        }
        _ => unreachable!("matched above"),
    };
    let w = Write {
        method: if verb == "add" {
            Method::Post
        } else {
            Method::Patch
        },
        path: match verb {
            "add" => path(&project),
            _ => format!("{}/{}", path(&project), encode(name)),
        },
        body: bytes,
        rerun: args(&["workflow", verb, name, &format!("--project={project}")]),
        content: true,
        media: Media::Json,
    };
    Ok(Some(Prepared {
        from_file: saved.clone(),
        ..Prepared::new(w, opts)?
    }))
}

/// The line printed after a workflow write succeeds; `None` for any other command.
pub fn done_line(command: &Command, response: &Value) -> Option<String> {
    let name = output::cell(&response["name"]);
    let version = output::cell(&response["version"]);
    match command {
        Command::Workflow(WorkflowCommand::Add { .. }) => Some(format!("Added workflow {name}")),
        Command::Workflow(WorkflowCommand::Edit { .. }) => Some(format!(
            "Workflow {name} is as given; it is at version {version}"
        )),
        _ => None,
    }
}

/// The initial state of the workflow `name`: a built-in one's, or as `listed` has it.
pub(super) fn initial(listed: Option<&Value>, name: &str) -> Option<String> {
    let builtins = Workflow::builtins();
    if let Some(w) = builtins.iter().find(|w| w.name() == name) {
        return Some(w.initial().to_owned());
    }
    let mut own = listed?["workflows"].as_array()?.iter();
    let own = own.find(|w| w["name"] == name)?;
    own["initial"].as_str().map(str::to_owned)
}

#[cfg(test)]
mod tests;
