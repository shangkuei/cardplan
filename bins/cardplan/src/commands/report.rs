//! `status` and `note`: a session's reports. Each one is kept in the card's state file
//! until the server answers it for sure, and a kept one goes first, alone, on the
//! card's next report.

use super::session;
use crate::cli::{Command, StatusArgs};
use crate::client::{Answer, Api, Failure, Method};
use crate::output;
use crate::state::{CardFile, CardState, Pending};
use crate::target::{self, CardRef};
use crate::write::{self, Media, Write};
use serde_json::{Map, Value, json};

/// The version key status and note writes check.
const WORKFLOW: &str = "workflow";

/// A status or note write, resolved but for its version and claim id.
#[derive(Clone, Debug)]
pub struct Report {
    pub card: CardRef,
    /// `status` or `note`.
    pub op: &'static str,
    /// The body without `ifVersion` and `claimId`.
    pub fields: Map<String, Value>,
    pub if_version: Option<u64>,
    /// `--claim`, or `CARDPLAN_CLAIM`.
    pub claim: Option<String>,
    /// `--no-claim`: send no claim id at all.
    pub no_claim: bool,
    pub write_id: String,
    /// The write id was given (`--write-id`): the server may answer from an earlier
    /// attempt's receipt, so the answer is read as a resend's.
    pub given_write_id: bool,
    /// The rerun arguments before the version.
    pub rerun: Vec<String>,
    /// A note's text: last on the rerun line, after `--`, so no text reads back as a
    /// flag.
    pub text: Option<String>,
}

/// How a report ended.
#[derive(Debug, PartialEq)]
pub enum Reported {
    /// This report was sent and answered: the server's answer.
    Sent(Value),
    /// A kept report went instead: `{replayed, executed: false}`.
    Replayed(Value),
}

/// The report `command` names; `None` for any other command.
pub fn resolve(
    command: &Command,
    default: Option<&str>,
    claim_env: Option<&str>,
) -> Result<Option<Report>, Failure> {
    let report = match command {
        Command::Status(args) => status(args, default, claim_env)?,
        Command::Note {
            card,
            text,
            if_version,
            claim,
            no_claim,
            write,
        } => {
            let card = target::card(card, default)?;
            let mut fields = Map::new();
            fields.insert("note".into(), Value::from(text.as_str()));
            Report {
                rerun: vec!["note".into(), card.full()],
                text: Some(text.clone()),
                card,
                op: "note",
                fields,
                if_version: *if_version,
                claim: claim_given(claim.as_deref(), claim_env, *no_claim)?,
                no_claim: *no_claim,
                write_id: write::write_id(write.write_id.as_deref())?,
                given_write_id: write.write_id.is_some(),
            }
        }
        _ => return Ok(None),
    };
    Ok(Some(report))
}

fn status(
    args: &StatusArgs,
    default: Option<&str>,
    claim_env: Option<&str>,
) -> Result<Report, Failure> {
    let card = target::card(&args.card, default)?;
    if args.state.starts_with('-') {
        return Err(Failure::Local(format!(
            "{} is not a state: a state never starts with '-'",
            args.state
        )));
    }
    let mut fields = Map::new();
    fields.insert("to".into(), Value::from(args.state.as_str()));
    let mut rerun = vec!["status".into(), card.full(), args.state.clone()];
    if let Some(note) = &args.note {
        fields.insert("note".into(), Value::from(note.as_str()));
        rerun.push(format!("--note={note}"));
    }
    if let Some(pr) = args.pr {
        fields.insert("pr".into(), Value::from(pr));
        rerun.push(format!("--pr={pr}"));
    } else if args.clear_pr {
        fields.insert("pr".into(), Value::Null);
        rerun.push("--clear-pr".into());
    }
    for (key, flag, items) in [("todo", "--todo", &args.todo), ("ask", "--ask", &args.ask)] {
        if !items.is_empty() {
            fields.insert(key.into(), json!(items));
            rerun.extend(items.iter().map(|t| format!("{flag}={t}")));
        }
    }
    for (key, flag, on) in [
        ("force", "--force", args.force),
        ("ignoreGates", "--ignore-gates", args.ignore_gates),
    ] {
        if on {
            fields.insert(key.into(), Value::Bool(true));
            rerun.push(flag.into());
        }
    }
    Ok(Report {
        card,
        op: "status",
        fields,
        if_version: args.if_version,
        claim: claim_given(args.claim.as_deref(), claim_env, args.no_claim)?,
        no_claim: args.no_claim,
        write_id: write::write_id(args.write.write_id.as_deref())?,
        given_write_id: args.write.write_id.is_some(),
        rerun,
        text: None,
    })
}

/// The claim id given: `--claim`, else `CARDPLAN_CLAIM`; refused unless it can be sent.
fn claim_given(
    flag: Option<&str>,
    env: Option<&str>,
    no_claim: bool,
) -> Result<Option<String>, Failure> {
    if no_claim {
        return Ok(None);
    }
    let (claim, from) = match (flag, env) {
        (Some(claim), _) => (claim, "--claim"),
        (None, Some(claim)) => (claim, "CARDPLAN_CLAIM"),
        (None, None) => return Ok(None),
    };
    if !session::is_claim_id(claim) {
        return Err(Failure::Local(format!(
            "{from} is not a claim id: it may hold only visible ASCII characters"
        )));
    }
    Ok(Some(claim.to_owned()))
}

/// The arguments that run `report` again with `version` and `claim`, as it was sent.
fn rerun_args(report: &Report, version: u64, claim: Option<&str>) -> Vec<String> {
    let mut rerun = report.rerun.clone();
    rerun.push(format!("--if-version={version}"));
    match claim {
        Some(claim) => rerun.push(format!("--claim={claim}")),
        None => rerun.push("--no-claim".into()),
    }
    if let Some(text) = &report.text {
        rerun.extend(["--".to_owned(), text.clone()]);
    }
    rerun
}

/// Sends `report`, unless a report for the card is still to be sent: that one goes
/// instead, alone.
pub fn send(api: &dyn Api, file: &CardFile, report: &Report) -> Result<Reported, Failure> {
    let mut kept = file.read()?;
    if let Some(pending) = kept.pending.take() {
        return kept_first(api, file, report, &pending);
    }
    let version = match report.if_version.or(kept.versions.get(WORKFLOW).copied()) {
        Some(v) => v,
        // A status write reads the version first; the read keeps it, as prime does.
        None if report.op == "status" => {
            let (primed, warnings) =
                session::prime(api, file, &report.card, report.claim.as_deref())?;
            for warning in warnings {
                errln!("warning: {warning}");
            }
            // The read may have kept or dropped the claim id.
            kept = file.read()?;
            primed
                .pointer("/versions/workflow")
                .and_then(Value::as_u64)
                .ok_or_else(super::card::not_cardplan)?
        }
        None => {
            return Err(Failure::Local(format!(
                "no workflow version is kept for {card}: run `cardplan prime {card}` first, or pass --if-version",
                card = report.card.full()
            )));
        }
    };
    let claim = match report.no_claim {
        true => None,
        false => report.claim.clone().or(kept.claim_id.clone()),
    };
    // `--claim` and CARDPLAN_CLAIM are checked already: only a kept one can be bad.
    if claim.as_deref().is_some_and(|c| !session::is_claim_id(c)) {
        return Err(Failure::Local(session::bad_kept_claim(&report.card)));
    }
    let mut body = report.fields.clone();
    body.insert("ifVersion".into(), json!({ WORKFLOW: version }));
    if let Some(claim) = &claim {
        body.insert("claimId".into(), Value::from(claim.as_str()));
    }
    let body = Value::Object(body).to_string();
    let rerun = rerun_args(report, version, claim.as_deref());
    let pending = Pending {
        write_id: report.write_id.clone(),
        method: Method::Post.as_str().to_owned(),
        path: format!("{}/status", super::card::card_path(&report.card)),
        body,
        summary: summary(report),
    };
    // Kept before it is sent; a report another run kept meanwhile goes instead.
    let raced = file.update(|st| match &st.pending {
        Some(other) => Some(other.clone()),
        None => {
            st.pending = Some(pending.clone());
            None
        }
    })?;
    if let Some(other) = raced {
        return kept_first(api, file, report, &other);
    }
    deliver(api, file, report, &pending, rerun, report.given_write_id)
}

/// Sends the kept report `kept` before `report`: as `report` itself when it has the
/// same write id (its rerun line, run where the state is still kept), else alone.
fn kept_first(
    api: &dyn Api,
    file: &CardFile,
    report: &Report,
    kept: &Pending,
) -> Result<Reported, Failure> {
    let sent: Value = serde_json::from_str(&kept.body).unwrap_or(Value::Null);
    let mut fields = sent.as_object().cloned().unwrap_or_default();
    fields.remove("ifVersion");
    fields.remove("claimId");
    let claim = sent["claimId"].as_str();
    // The same write id with other arguments is another command: the kept one goes.
    if kept.write_id != report.write_id || fields != report.fields || kept.method != "POST" {
        return replay(api, file, kept);
    }
    let version = sent
        .pointer("/ifVersion/workflow")
        .and_then(Value::as_u64)
        .unwrap_or_default();
    // No rerun line when the claim id sent cannot stand in one.
    let rerun = match claim.is_none_or(session::is_claim_id) {
        true => rerun_args(report, version, claim),
        false => Vec::new(),
    };
    deliver(api, file, report, kept, rerun, true)
}

/// Sends `pending`, kept already, as `report`; `rerun` runs it again, empty when no line
/// can.
fn deliver(
    api: &dyn Api,
    file: &CardFile,
    report: &Report,
    pending: &Pending,
    rerun: Vec<String>,
    resend: bool,
) -> Result<Reported, Failure> {
    let write = Write {
        method: Method::Post,
        path: pending.path.clone(),
        body: pending.body.clone().into_bytes(),
        rerun,
        content: false,
        media: Media::Json,
    };
    let answer = api.send(
        Method::Post,
        &pending.path,
        Some(pending.body.as_bytes()),
        Some(&pending.write_id),
    );
    match settle(
        api,
        file,
        pending,
        &report.card,
        answer,
        Some(&write),
        resend,
    )? {
        Ok(value) => Ok(Reported::Sent(value)),
        Err((status, body)) => Err(Failure::Api { status, body }),
    }
}

/// What a report was, for people and for `--json`: `{op, to, pr, note, todo, ask}`.
fn summary(report: &Report) -> Value {
    let mut out = Map::new();
    out.insert("op".into(), Value::from(report.op));
    for key in ["to", "pr", "note", "todo", "ask"] {
        if let Some(v) = report.fields.get(key) {
            out.insert(key.into(), v.clone());
        }
    }
    Value::Object(out)
}

/// Sends the kept report `kept` again, alone: an answer that settles it ends the
/// command with [`Reported::Replayed`], whatever it is.
fn replay(api: &dyn Api, file: &CardFile, kept: &Pending) -> Result<Reported, Failure> {
    let card = card_of(&kept.path)?;
    let method = match kept.method.as_str() {
        "POST" => Method::Post,
        other => {
            return Err(Failure::Local(format!(
                "the write kept for {} has method {other}, which the CLI does not send; run `cardplan cache clear {}` once you have checked it",
                card.full(),
                card.full()
            )));
        }
    };
    let answer = api.send(
        method,
        &kept.path,
        Some(kept.body.as_bytes()),
        Some(&kept.write_id),
    );
    let settled = settle(api, file, kept, &card, answer, None, true);
    let not_run = || {
        errln!(
            "This command was not run: a write still to be sent for {} went first ({}).",
            card.full(),
            session::summary(&kept.summary)
        );
    };
    let (status, result) = match settled {
        Err(failure) => {
            not_run();
            return Err(failure);
        }
        Ok(Ok(mut value)) => {
            // No claim id or credential in what is printed for a replay.
            if let Some(obj) = value.as_object_mut() {
                obj.remove("claimId");
            }
            (200, value)
        }
        // Still kept (401, 429, a body the server could not read): not settled.
        Ok(Err((status, body))) if still_kept(file, kept)? => {
            not_run();
            return Err(Failure::Api { status, body });
        }
        Ok(Err((status, body))) => (status, body),
    };
    let mut replayed = Map::new();
    for key in ["op", "to", "note"] {
        replayed.insert(
            key.into(),
            kept.summary.get(key).cloned().unwrap_or(Value::Null),
        );
    }
    // `pr` null only when the report removed the PR.
    if let Some(pr) = kept.summary.get("pr") {
        replayed.insert("pr".into(), pr.clone());
    }
    // The lists only when the report had them.
    for key in ["todo", "ask"] {
        if let Some(items) = kept.summary.get(key) {
            replayed.insert(key.into(), items.clone());
        }
    }
    replayed.insert("writeId".into(), Value::from(kept.write_id.as_str()));
    replayed.insert("status".into(), Value::from(status));
    replayed.insert("result".into(), result);
    Ok(Reported::Replayed(json!({
        "replayed": Value::Object(replayed),
        "executed": false,
    })))
}

/// The card a kept report's path names.
fn card_of(path: &str) -> Result<CardRef, Failure> {
    let parts: Vec<&str> = path
        .trim_start_matches("/api/v1/cards/")
        .split('/')
        .collect();
    match parts.as_slice() {
        [project, code, "status"] => Ok(CardRef {
            project: (*project).to_owned(),
            code: (*code).to_owned(),
        }),
        _ => Err(Failure::Local(format!(
            "the write kept for this card has the path {path}, which is not a card's status"
        ))),
    }
}

/// Settles `pending` by `answer`, in the card's lock: a success keeps the versions and
/// the claim id and drops the report; a refusal that proves it was not applied drops
/// it, but a resend answered 401 or 429, or that did not get out, stays kept;
/// anything else keeps it for the card's next report. `write` is the report as first
/// sent, for its rerun line (none is printed when `rerun` is empty); a replay has none.
fn settle(
    api: &dyn Api,
    file: &CardFile,
    pending: &Pending,
    card: &CardRef,
    answer: Answer,
    write: Option<&Write>,
    resend: bool,
) -> Result<Result<Value, (u16, Value)>, Failure> {
    let kept_line = format!(
        "The CLI keeps this write and sends it again, alone, on {}'s next status or note.",
        card.full()
    );
    let (status, body) = match answer {
        Answer::Unknown { reason } => {
            match write {
                Some(write) if !write.rerun.is_empty() => errln!(
                    "The write's outcome is unknown ({reason}). {kept_line} Where this machine's state is gone, run this exact line again with the same token instead:\n  {}",
                    write::rerun_line(api.server().as_str(), write, &pending.write_id, None)
                ),
                _ => errln!("The write's outcome is still unknown ({reason}). {kept_line}"),
            }
            return Err(Failure::Unknown);
        }
        Answer::NotSent { reason } => {
            // A kept write that did not get out this time is still to be sent.
            if !resend {
                drop_pending(file, pending, false)?;
            } else {
                errln!("{kept_line}");
            }
            return Err(Failure::Local(reason));
        }
        Answer::Definite { status, body } => (status, body),
    };
    let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if !value.is_object() {
        // A first send refused by something in front of cardplan was not applied.
        if !resend && !(200..300).contains(&status) {
            drop_pending(file, pending, false)?;
        } else {
            errln!("{kept_line}");
        }
        return Err(Failure::Local(format!(
            "{} answered {status} without cardplan's JSON, so this is not cardplan's answer: check the server address",
            api.server().as_str()
        )));
    }
    let code = value["code"].as_str().unwrap_or("");
    match status {
        200..=299 => {
            let Some(versions) = value["versions"].as_object() else {
                errln!("{kept_line}");
                return Err(super::card::not_cardplan());
            };
            let sent: Value = serde_json::from_str(&pending.body).unwrap_or(Value::Null);
            let to = sent["to"].as_str();
            if value["claimId"]
                .as_str()
                .is_some_and(|c| !session::is_claim_id(c))
            {
                errln!(
                    "warning: the server answered with a claim id that is not one, so it is not kept; if the next write to {} answers already_claimed, ask the owner to take the card over",
                    card.full()
                );
            }
            // Only one that can be sent back is kept.
            let claim = [&value["claimId"], &sent["claimId"]]
                .into_iter()
                .filter_map(Value::as_str)
                .find(|c| session::is_claim_id(c))
                .map(str::to_owned);
            file.update(|st| {
                if !owns(st, pending) {
                    return;
                }
                // A resend answered behind what is kept is answered from the write's
                // receipt: its claim id may be stale, so it changes nothing but the
                // write. A first send's answer is fresh.
                let behind = st.merge_versions(versions);
                if behind.is_empty() || !resend {
                    if claim.is_some() {
                        st.claim_id = claim;
                    }
                    if to.is_some_and(|to| !stays_active(st, to)) {
                        st.claim_id = None;
                    }
                } else if st.claim_id.is_none() {
                    // Stale or not, the receipt's claim id is the only one there is.
                    st.claim_id = claim;
                }
                st.pending = None;
            })?;
            Ok(Ok(value))
        }
        403 | 409 if status == 403 || code == "claim_lost" => {
            drop_pending(file, pending, status == 409)?;
            let sent: Value = serde_json::from_str(&pending.body).unwrap_or(Value::Null);
            let code = output::clean(code);
            let message = if status == 409 {
                format!(
                    "the write to {} was applied, but its claim cannot be rebuilt: ask the owner to take the card over",
                    card.full()
                )
            } else if sent["force"] == true || sent["ignoreGates"] == true {
                format!(
                    "{} refused this write ({status} {code}): only the owner may use --force or --ignore-gates",
                    api.server().as_str()
                )
            } else if !resend {
                format!(
                    "the token does not reach {} ({status} {code}): the write was not applied",
                    card.full()
                )
            } else {
                format!(
                    "the token no longer reaches {} ({status} {code}), so whether this write was applied cannot be checked: ask the owner to check the card's events and inbox",
                    card.full()
                )
            };
            // A replay ends with its answer, like any other definite one.
            if write.is_none() {
                errln!("{message}");
                return Ok(Err((status, value)));
            }
            Err(Failure::Local(message))
        }
        // Not applied; a first send is run again by hand, a kept write stays kept.
        401 | 429 if !resend => {
            drop_pending(file, pending, false)?;
            errln!("The write was not applied and is not kept: run the command again.");
            Ok(Err((status, value)))
        }
        401 | 429 => {
            errln!("{kept_line}");
            Ok(Err((status, value)))
        }
        // The body did not reach the server whole: a kept write is still to be sent.
        400 if code == "body_invalid" && resend => {
            errln!("{kept_line}");
            Ok(Err((status, value)))
        }
        _ => {
            drop_pending(file, pending, false)?;
            if code == "version_conflict" {
                errln!(
                    "The card changed since the version kept here: run `cardplan prime {}` to read it again.",
                    card.full()
                );
            }
            Ok(Err((status, value)))
        }
    }
}

/// Whether the report kept in `st` is still `pending`: a `cache clear`, or another
/// run settling it, leaves the answer nothing to change.
fn owns(st: &CardState, pending: &Pending) -> bool {
    st.pending
        .as_ref()
        .is_some_and(|p| p.write_id == pending.write_id)
}

/// Whether `pending` is still the card's kept report.
fn still_kept(file: &CardFile, pending: &Pending) -> Result<bool, Failure> {
    Ok(owns(&file.read()?, pending))
}

/// Drops `pending` if it is still the kept report, with the claim id when `claim`.
fn drop_pending(file: &CardFile, pending: &Pending, claim: bool) -> Result<(), Failure> {
    file.update(|st| {
        if owns(st, pending) {
            st.pending = None;
            if claim {
                st.claim_id = None;
            }
        }
    })?;
    Ok(())
}

/// Whether `to` is an active state of the card's workflow, as prime named it. An
/// unknown workflow or state keeps the claim id; the next prime drops it once the card
/// is no longer claimed.
fn stays_active(st: &CardState, to: &str) -> bool {
    use cardplan_core::workflow::{StateClass, Workflow};
    let Some(name) = st.workflow.as_deref() else {
        return true;
    };
    Workflow::builtins()
        .into_iter()
        .find(|w| w.name() == name)
        .and_then(|w| w.class_of(to))
        .is_none_or(|class| class == StateClass::Active)
}

/// What a report prints for people.
pub fn text(reported: &Reported, op: &str, card: &CardRef) -> String {
    match reported {
        Reported::Sent(value) => {
            let mut out = match (op, value.get("claimId")) {
                ("note", _) => format!("Saved the note of {}", card.full()),
                (_, Some(_)) => format!("Moved {} and claimed it", card.full()),
                _ => format!("Moved {}", card.full()),
            };
            out.push('\n');
            out
        }
        Reported::Replayed(value) => {
            let replayed = &value["replayed"];
            let status = replayed["status"].as_u64().unwrap_or(0);
            let result = if (200..300).contains(&status) {
                format!("{status} ok")
            } else {
                format!(
                    "{status} {}: {}",
                    output::cell(&replayed["result"]["code"]),
                    output::cell(&replayed["result"]["message"])
                )
            };
            format!(
                "A write still to be sent for {} went first, and this command was not run:\n  {}\n  answer: {result}\nRun your command again if it is still needed.\n",
                card.full(),
                session::summary(replayed)
            )
        }
    }
}

#[cfg(test)]
mod tests;
