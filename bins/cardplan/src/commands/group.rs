//! `group`: named groups of cards, such as cycles, that projects share.
//!
//! `group ls` prints the ids that `group edit` takes. Writes are content writes: the rerun
//! line names the saved request. An edit sends the group's version, read from the server
//! when not given.

use super::card::{View, encode, not_cardplan};
use super::rows::{changes, given, items};
use super::{Get, Prepared, args, body, read_body_file};
use crate::cli::{Command, GroupCommand, GroupFields, WriteOpts};
use crate::client::{Failure, Method};
use crate::output;
use crate::target;
use crate::write::{self, Media, Write};
use serde_json::{Map, Value, json};
use std::path::PathBuf;

const GROUPS: &str = "/api/v1/groups";

/// `group ls`; `None` for any other command.
pub fn view(command: &Command, get: &mut Get<'_>) -> Result<Option<View>, Failure> {
    let Command::Group(GroupCommand::Ls { dimension, project }) = command else {
        return Ok(None);
    };
    let mut query = Vec::new();
    if let Some(dimension) = dimension {
        query.push(format!("dimension={}", encode(dimension)));
    }
    if let Some(project) = project {
        query.push(format!("project={}", target::project(Some(project), None)?));
    }
    let listed = get(&if query.is_empty() {
        GROUPS.to_owned()
    } else {
        format!("{GROUPS}?{}", query.join("&"))
    })?;
    let rows: Vec<Vec<String>> = items(&listed, "groups")?.iter().map(row).collect();
    let text = if rows.is_empty() {
        "No groups\n".to_owned()
    } else {
        output::table(
            &[
                "ID",
                "DIMENSION",
                "ORDER",
                "KEY",
                "TITLE",
                "FROM",
                "TO",
                "STATE",
                "PROJECTS",
            ],
            &rows,
        )
    };
    Ok(Some(View { text, json: listed }))
}

fn row(group: &Value) -> Vec<String> {
    let cell = |key: &str| output::cell(&group[key]);
    let projects = group["projects"]
        .as_array()
        .map(|slugs| slugs.iter().map(output::cell).collect::<Vec<_>>())
        .unwrap_or_default();
    let state = if group["closed"] == true {
        "closed"
    } else {
        "open"
    };
    vec![
        cell("id"),
        cell("dimension"),
        cell("order"),
        cell("key"),
        cell("title"),
        cell("starts_on"),
        cell("ends_on"),
        state.into(),
        projects.join(", "),
    ]
}

/// The fields given, under the names of their flags.
fn set(title: &Option<String>, fields: &GroupFields) -> Result<Map<String, Value>, Failure> {
    let mut set = given(&[
        ("title", title),
        ("body", &fields.body),
        ("from", &fields.from),
        ("to", &fields.to),
    ]);
    if let Some(order) = fields.order {
        set.insert("order".into(), order.into());
    }
    if !fields.projects.is_empty() {
        let slugs = fields
            .projects
            .iter()
            .map(|p| target::project(Some(p), None))
            .collect::<Result<Vec<_>, _>>()?;
        set.insert("projects".into(), json!(slugs));
    }
    Ok(set)
}

/// `b` with the dates under the names the server takes.
fn named(mut b: Map<String, Value>) -> Map<String, Value> {
    for (flag, key) in [("from", "starts_on"), ("to", "ends_on")] {
        if let Some(date) = b.remove(flag) {
            b.insert(key.into(), date);
        }
    }
    b
}

/// The version of group `id`, read from the server.
fn version(get: &mut Get<'_>, id: u64) -> Result<u64, Failure> {
    let listed = get(GROUPS)?;
    let group = items(&listed, "groups")?
        .iter()
        .find(|g| g["id"].as_u64() == Some(id))
        .ok_or_else(|| {
            Failure::Local(format!(
                "there is no group {id} that this token reads; see `group ls`"
            ))
        })?;
    group["version"].as_u64().ok_or_else(not_cardplan)
}

/// A content write of `b`, or of the saved request.
fn write(
    method: Method,
    path: String,
    b: Option<Map<String, Value>>,
    rerun: Vec<String>,
    from_file: Option<&PathBuf>,
    opts: &WriteOpts,
) -> Result<Prepared, Failure> {
    let body = match (from_file, b) {
        (Some(path), _) => read_body_file(path)?,
        (None, Some(b)) => body(&Value::Object(b)),
        (None, None) => unreachable!("only a saved request comes without a body"),
    };
    let w = Write {
        method,
        path,
        body,
        rerun,
        content: true,
        media: Media::Json,
    };
    Ok(Prepared {
        from_file: from_file.cloned(),
        ..Prepared::new(w, opts)?
    })
}

/// `group add` and `group edit`; `None` for any other command.
pub fn prepare(
    command: &Command,
    default: Option<&str>,
    get: &mut Get<'_>,
) -> Result<Option<Prepared>, Failure> {
    let prepared = match command {
        Command::Group(GroupCommand::Add {
            dimension,
            key,
            title,
            fields,
            from_file,
            write: opts,
        }) => {
            let b = if from_file.is_some() {
                None
            } else {
                let mut b = named(set(title, fields)?);
                b.append(&mut given(&[("dimension", dimension), ("key", key)]));
                if !b.contains_key("projects") {
                    b.insert("projects".into(), json!([target::project(None, default)?]));
                }
                Some(b)
            };
            let rerun = args(&["group", "add"]);
            write(
                Method::Post,
                GROUPS.into(),
                b,
                rerun,
                from_file.as_ref(),
                opts,
            )?
        }
        Command::Group(GroupCommand::Edit {
            id,
            title,
            fields,
            close,
            reopen,
            unset,
            if_version,
            from_file,
            write: opts,
        }) => {
            // Before the version is read, so a bad id costs no request.
            write::write_id(opts.write_id.as_deref())?;
            let b = if from_file.is_some() {
                None
            } else {
                let mut set = set(title, fields)?;
                if *close || *reopen {
                    set.insert("closed".into(), (*close).into());
                }
                let mut b = named(changes(set, unset, &["body", "from", "to"], |_| {
                    Value::Null
                })?);
                let version = match if_version {
                    Some(v) => *v,
                    None => version(get, *id)?,
                };
                b.insert("ifVersion".into(), json!({ "group": version }));
                Some(b)
            };
            let rerun = args(&["group", "edit", &id.to_string()]);
            let path = format!("{GROUPS}/{id}");
            write(Method::Patch, path, b, rerun, from_file.as_ref(), opts)?
        }
        _ => return Ok(None),
    };
    Ok(Some(prepared))
}

/// The line printed after a group write succeeds; `None` for any other command.
pub fn done_line(command: &Command, response: &Value) -> Option<String> {
    let version = output::cell(&response["version"]);
    match command {
        Command::Group(GroupCommand::Add { .. }) => {
            Some(format!("Added group {}", output::cell(&response["id"])))
        }
        Command::Group(GroupCommand::Edit { id, .. }) => Some(format!(
            "Group {id} is as given; it is at version {version}"
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
