//! `decision`, `milestone` and `finding`: the rows of a plan that the owner keeps.
//!
//! Each listing prints the ids that `decision supersede`, `milestone edit` and
//! `finding edit` take. Writes are content writes: the rerun line names the saved
//! request. Edits send the plan's version, read from the server when not given.

use super::card::View;
use super::plan::{read_plan, reference, version_of};
use super::{Get, Prepared, args, body, read_body_file};
use crate::cli::{Command, DecisionCommand, FindingCommand, MilestoneCommand, PlanArg};
use crate::client::{Failure, Method};
use crate::output;
use crate::target::{self, PlanRef};
use crate::write::{self, Media, Write};
use serde_json::{Map, Value, json};
use std::path::PathBuf;

/// The path of a plan's `rows` (decisions, milestones or findings).
fn rows_path(plan: &PlanRef, rows: &str) -> String {
    format!("/api/v1/plans/{}/{}/{rows}", plan.project, plan.plan)
}

/// The array a listing gives under `key`, or an error when the answer is not
/// cardplan's.
pub(super) fn items<'a>(listed: &'a Value, key: &str) -> Result<&'a [Value], Failure> {
    listed[key]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(super::card::not_cardplan)
}

/// `decision ls`, `milestone ls` and `finding ls`; `None` for any other command.
pub fn view(
    command: &Command,
    default: Option<&str>,
    get: &mut Get<'_>,
) -> Result<Option<View>, Failure> {
    let (plan, key) = match command {
        Command::Decision(DecisionCommand::Ls { plan }) => (plan, "decisions"),
        Command::Milestone(MilestoneCommand::Ls { plan }) => (plan, "milestones"),
        Command::Finding(FindingCommand::Ls { plan }) => (plan, "findings"),
        _ => return Ok(None),
    };
    let plan = target::plan(&plan.plan, default)?;
    let listed = get(&rows_path(&plan, key))?;
    let rows: Vec<Vec<String>> = items(&listed, key)?
        .iter()
        .map(|item| row(key, item))
        .collect();
    let headers: &[&str] = match key {
        "decisions" => &["ID", "NO", "TITLE", "CARD", "DECIDED", "STATE"],
        "milestones" => &["ID", "CODE", "TITLE", "LANE", "WAITS ON"],
        _ => &["ID", "NO", "ITEM", "RESULT", "CARD"],
    };
    let text = if rows.is_empty() {
        format!("Plan {} has no {key}\n", plan.full())
    } else {
        output::table(headers, &rows)
    };
    Ok(Some(View { text, json: listed }))
}

fn row(key: &str, item: &Value) -> Vec<String> {
    let cell = |k: &str| output::cell(&item[k]);
    // A decision's or finding's card: null both when it has none and when it is
    // gone. A milestone's deps use `reference` alone: a code, a card the caller
    // cannot read, or one that is no longer a card of the project.
    let card = |v: &Value| {
        if v.is_null() {
            "-".into()
        } else {
            reference(v)
        }
    };
    match key {
        "decisions" => {
            let state = match (&item["superseded_by"], item["reopened"] == true) {
                (Value::Null, false) => "in force".into(),
                (Value::Null, true) => "reopened".into(),
                (by, _) => format!("superseded by {}", output::cell(by)),
            };
            vec![
                cell("id"),
                cell("ord"),
                cell("title"),
                card(&item["card"]),
                cell("decided_at"),
                state,
            ]
        }
        "milestones" => {
            let deps = item["deps"]
                .as_array()
                .map(|deps| deps.iter().map(reference).collect::<Vec<_>>().join(", "))
                .unwrap_or_default();
            vec![
                cell("id"),
                cell("code"),
                cell("title"),
                cell("lane"),
                if deps.is_empty() { "-".into() } else { deps },
            ]
        }
        _ => vec![
            cell("id"),
            cell("ord"),
            cell("item"),
            cell("result"),
            card(&item["card"]),
        ],
    }
}

/// What a write names: its plan, flags and saved request.
struct Rows<'a> {
    plan: PlanRef,
    rows: &'static str,
    from_file: &'a Option<PathBuf>,
}

impl Rows<'_> {
    /// A content write of `b` (or the saved request) to the rows, or to row `id`.
    fn write(
        &self,
        method: Method,
        id: Option<u64>,
        b: Option<Value>,
        words: &[&str],
        opts: &crate::cli::WriteOpts,
    ) -> Result<Prepared, Failure> {
        let bytes = match (self.from_file, b) {
            (Some(path), _) => read_body_file(path)?,
            (None, Some(b)) => body(&b),
            (None, None) => unreachable!("clap requires the fields or --from-file"),
        };
        let mut path = rows_path(&self.plan, self.rows);
        let mut rerun = args(words);
        if let Some(id) = id {
            path = format!("{path}/{id}");
            rerun.push(id.to_string());
        }
        rerun.push(format!("--plan={}", self.plan.full()));
        let w = Write {
            method,
            path,
            body: bytes,
            rerun,
            content: true,
            media: Media::Json,
        };
        Ok(Prepared {
            from_file: self.from_file.clone(),
            ..Prepared::new(w, opts)?
        })
    }
}

/// The plan's version: `given`, or read from the server.
fn version(get: &mut Get<'_>, plan: &PlanRef, given: Option<u64>) -> Result<u64, Failure> {
    match given {
        Some(v) => Ok(v),
        None => version_of(&read_plan(get, plan)?, "pass --if-version"),
    }
}

/// The edit body of [`changes`], with the plan's version.
fn edit_body(
    set: Map<String, Value>,
    unset: &[String],
    allowed: &[&str],
    cleared: impl Fn(&str) -> Value,
    get: &mut Get<'_>,
    plan: &PlanRef,
    if_version: Option<u64>,
) -> Result<Value, Failure> {
    let mut b = changes(set, unset, allowed, cleared)?;
    b.insert(
        "ifVersion".into(),
        json!({ "plan": version(get, plan, if_version)? }),
    );
    Ok(Value::Object(b))
}

/// What an edit changes: `set` (the flags given) and `unset` (the keys cleared, each to
/// `cleared(key)`); refuses an edit that names nothing, or a key both set and cleared.
pub(super) fn changes(
    set: Map<String, Value>,
    unset: &[String],
    allowed: &[&str],
    cleared: impl Fn(&str) -> Value,
) -> Result<Map<String, Value>, Failure> {
    let mut b = set;
    for key in unset {
        if !allowed.contains(&key.as_str()) {
            let (last, rest) = allowed.split_last().expect("keys to unset");
            return Err(Failure::Local(format!(
                "--unset {key}: only {} or {last} can be unset",
                rest.join(", ")
            )));
        }
        if b.insert(key.clone(), cleared(key)).is_some() {
            return Err(Failure::Local(format!(
                "{key} is set and unset, or unset twice; give it once"
            )));
        }
    }
    if b.is_empty() {
        return Err(Failure::Local(
            "name a change with a field flag or --unset; nothing was sent".into(),
        ));
    }
    Ok(b)
}

/// The fields of `pairs` that are given, as text.
pub(super) fn given(pairs: &[(&str, &Option<String>)]) -> Map<String, Value> {
    pairs
        .iter()
        .filter_map(|(k, v)| {
            v.as_ref()
                .map(|v| ((*k).to_owned(), Value::from(v.as_str())))
        })
        .collect()
}

/// The write a decision, milestone or finding command makes; `None` for any other
/// command.
pub fn prepare(
    command: &Command,
    default: Option<&str>,
    get: &mut Get<'_>,
) -> Result<Option<Prepared>, Failure> {
    let rows = |plan: &PlanArg, rows, from_file| -> Result<Rows<'_>, Failure> {
        Ok(Rows {
            plan: target::plan(&plan.plan, default)?,
            rows,
            from_file,
        })
    };
    let prepared = match command {
        Command::Decision(DecisionCommand::Add {
            plan,
            title,
            body: text,
            reference,
            from_file,
            write,
        }) => {
            let r = rows(plan, "decisions", from_file)?;
            let b = from_file.is_none().then(|| {
                Value::Object(given(&[
                    ("title", title),
                    ("body", text),
                    ("ref", reference),
                ]))
            });
            r.write(Method::Post, None, b, &["decision", "add"], write)?
        }
        Command::Decision(DecisionCommand::Supersede {
            id,
            plan,
            by,
            if_version,
            from_file,
            write: opts,
        }) => {
            write::write_id(opts.write_id.as_deref())?;
            let r = rows(plan, "decisions", from_file)?;
            let b = match (from_file, by) {
                (Some(_), _) => None,
                (None, Some(by)) => Some(json!({
                    "superseded_by": by,
                    "ifVersion": {"plan": version(get, &r.plan, *if_version)?},
                })),
                (None, None) => unreachable!("clap requires --by or --from-file"),
            };
            r.write(
                Method::Patch,
                Some(*id),
                b,
                &["decision", "supersede"],
                opts,
            )?
        }
        Command::Milestone(MilestoneCommand::Add {
            code,
            plan,
            title,
            body: text,
            lane,
            deps,
            from_file,
            write,
        }) => {
            let r = rows(plan, "milestones", from_file)?;
            let b = from_file.is_none().then(|| {
                let mut b = given(&[
                    ("code", code),
                    ("title", title),
                    ("body", text),
                    ("lane", lane),
                ]);
                if !deps.is_empty() {
                    b.insert("deps".into(), json!(deps));
                }
                Value::Object(b)
            });
            r.write(Method::Post, None, b, &["milestone", "add"], write)?
        }
        Command::Milestone(MilestoneCommand::Edit {
            id,
            plan,
            code,
            title,
            body: text,
            lane,
            deps,
            unset,
            if_version,
            from_file,
            write: opts,
        }) => {
            write::write_id(opts.write_id.as_deref())?;
            let r = rows(plan, "milestones", from_file)?;
            let b = match from_file {
                Some(_) => None,
                None => {
                    let mut set = given(&[
                        ("code", code),
                        ("title", title),
                        ("body", text),
                        ("lane", lane),
                    ]);
                    if !deps.is_empty() {
                        set.insert("deps".into(), json!(deps));
                    }
                    let cleared = |k: &str| if k == "deps" { json!([]) } else { Value::Null };
                    Some(edit_body(
                        set,
                        unset,
                        &["body", "lane", "deps"],
                        cleared,
                        get,
                        &r.plan,
                        *if_version,
                    )?)
                }
            };
            r.write(Method::Patch, Some(*id), b, &["milestone", "edit"], opts)?
        }
        Command::Finding(FindingCommand::Add {
            item,
            plan,
            result,
            said,
            card,
            from_file,
            write,
        }) => {
            let r = rows(plan, "findings", from_file)?;
            let b = from_file.is_none().then(|| {
                Value::Object(given(&[
                    ("item", item),
                    ("result", result),
                    ("said", said),
                    ("card", card),
                ]))
            });
            r.write(Method::Post, None, b, &["finding", "add"], write)?
        }
        Command::Finding(FindingCommand::Edit {
            id,
            plan,
            item,
            result,
            said,
            card,
            unset,
            if_version,
            from_file,
            write: opts,
        }) => {
            write::write_id(opts.write_id.as_deref())?;
            let r = rows(plan, "findings", from_file)?;
            let b = match from_file {
                Some(_) => None,
                None => {
                    let set = given(&[
                        ("item", item),
                        ("result", result),
                        ("said", said),
                        ("card", card),
                    ]);
                    Some(edit_body(
                        set,
                        unset,
                        &["said", "card"],
                        |_| Value::Null,
                        get,
                        &r.plan,
                        *if_version,
                    )?)
                }
            };
            r.write(Method::Patch, Some(*id), b, &["finding", "edit"], opts)?
        }
        _ => return Ok(None),
    };
    Ok(Some(prepared))
}

/// The line printed after a decision, milestone or finding write succeeds; `None` for
/// any other command.
pub fn done_line(command: &Command, response: &Value, default: Option<&str>) -> Option<String> {
    let (plan, line) = match command {
        Command::Decision(DecisionCommand::Add { plan, .. }) => (
            plan,
            format!(
                "Added decision {} (number {})",
                output::cell(&response["id"]),
                output::cell(&response["ord"])
            ),
        ),
        // A saved body that changes nothing answers with the decision's own id.
        Command::Decision(DecisionCommand::Supersede { id, plan, .. })
            if response["id"].as_u64() == Some(*id) =>
        {
            (plan, format!("Decision {id} is unchanged"))
        }
        Command::Decision(DecisionCommand::Supersede { id, plan, .. }) => (
            plan,
            format!(
                "Decision {id} is superseded by decision {}",
                output::cell(&response["id"])
            ),
        ),
        Command::Milestone(MilestoneCommand::Add { plan, .. }) => (
            plan,
            format!("Added milestone {}", output::cell(&response["id"])),
        ),
        Command::Milestone(MilestoneCommand::Edit { id, plan, .. }) => {
            (plan, format!("Milestone {id} is as given"))
        }
        Command::Finding(FindingCommand::Add { plan, .. }) => (
            plan,
            format!(
                "Added finding {} (number {})",
                output::cell(&response["id"]),
                output::cell(&response["ord"])
            ),
        ),
        Command::Finding(FindingCommand::Edit { id, plan, .. }) => {
            (plan, format!("Finding {id} is as given"))
        }
        _ => return None,
    };
    let full = target::plan(&plan.plan, default).map_or_else(|_| plan.plan.clone(), |p| p.full());
    Some(format!(
        "{line}; plan {full} is at version {}",
        output::cell(&response["version"])
    ))
}

#[cfg(test)]
mod tests;
