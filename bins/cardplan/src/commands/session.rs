//! What a session and the owner read across plans (`next`, `blocked`, `inbox`), a card's
//! opening prompt, and settling an inbox item.

use super::card::{View, not_cardplan};
use super::{Get, Prepared};
use crate::cli::{Command, InboxCommand};
use crate::client::{Api, Failure, Method};
use crate::output;
use crate::state::CardFile;
use crate::target;
use crate::write::{Media, Write};
use serde_json::Value;
use std::io::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};

/// `next`, `blocked` and `inbox`; `None` for any other command.
pub fn view(command: &Command, get: &mut Get<'_>) -> Result<Option<View>, Failure> {
    let view = match command {
        Command::Next { who, phase } => {
            let listed = get(&next_path(*who, phase.as_deref()))?;
            let cards = list(&listed, "cards")?;
            View {
                text: next_table(cards),
                json: listed,
            }
        }
        Command::Blocked => {
            let listed = get("/api/v1/blocked")?;
            let text = blocked_text(list(&listed, "waiting")?, list(&listed, "active")?, now());
            View { text, json: listed }
        }
        Command::Inbox { command: None } => {
            let listed = get("/api/v1/inbox")?;
            View {
                text: inbox_table(list(&listed, "items")?),
                json: listed,
            }
        }
        _ => return Ok(None),
    };
    Ok(Some(view))
}

/// The path `next` reads.
fn next_path(who: Option<crate::cli::Who>, phase: Option<&str>) -> String {
    let mut query = Vec::new();
    if let Some(who) = who {
        query.push(format!("who={}", who.as_str()));
    }
    if let Some(phase) = phase {
        query.push(format!("phase={}", super::card::encode(phase)));
    }
    if query.is_empty() {
        "/api/v1/next".to_owned()
    } else {
        format!("/api/v1/next?{}", query.join("&"))
    }
}

/// The list `key` of a listing, every item an object; anything else is not cardplan's
/// answer.
fn list<'a>(listed: &'a Value, key: &str) -> Result<&'a [Value], Failure> {
    match listed[key].as_array() {
        Some(items) if items.iter().all(Value::is_object) => Ok(items),
        _ => Err(not_cardplan()),
    }
}

fn at(item: &Value, pointer: &str) -> String {
    output::cell(item.pointer(pointer).unwrap_or(&Value::Null))
}

fn next_table(cards: &[Value]) -> String {
    if cards.is_empty() {
        return "No card can start\n".into();
    }
    let rows: Vec<Vec<String>> = cards
        .iter()
        .map(|c| {
            let mut kind = at(c, "/type");
            if c["decide"] == true {
                kind.push_str(" (to decide)");
            }
            vec![
                at(c, "/ref"),
                at(c, "/plan"),
                at(c, "/lane"),
                at(c, "/phase"),
                kind,
                at(c, "/who"),
                at(c, "/unlocks"),
                at(c, "/title"),
            ]
        })
        .collect();
    output::table(
        &[
            "CARD", "PLAN", "LANE", "PHASE", "TYPE", "FOR", "UNLOCKS", "TITLE",
        ],
        &rows,
    )
}

/// The cards that wait, then the cards in progress, `now` seconds after the epoch.
fn blocked_text(waiting: &[Value], active: &[Value], now: Option<i64>) -> String {
    let mut out = String::new();
    if waiting.is_empty() {
        out.push_str("No card waits\n");
    } else {
        let rows: Vec<Vec<String>> = waiting
            .iter()
            .map(|c| {
                let on: Vec<String> = c["waits_on"]
                    .as_array()
                    .map_or(&[][..], Vec::as_slice)
                    .iter()
                    .map(|w| {
                        if w["hidden"] == true {
                            "(a card you cannot read)".to_owned()
                        } else {
                            format!("{} ({})", at(w, "/ref"), at(w, "/state"))
                        }
                    })
                    .collect();
                let on = if on.is_empty() {
                    "-".to_owned()
                } else {
                    on.join(", ")
                };
                vec![at(c, "/ref"), at(c, "/state"), on, at(c, "/title")]
            })
            .collect();
        out.push_str(&output::table(
            &["WAITING", "STATE", "WAITS ON", "TITLE"],
            &rows,
        ));
    }
    out.push('\n');
    if active.is_empty() {
        out.push_str("No card is in progress\n");
    } else {
        let rows: Vec<Vec<String>> = active
            .iter()
            .map(|c| {
                let claimed = if c["claimed"] == true && c["claimed_at"].is_null() {
                    "claimed".to_owned()
                } else if c["claimed"] == true {
                    let since = at(c, "/claimed_at");
                    match c["claimed_at"].as_str().and_then(|t| elapsed(t, now?)) {
                        Some(took) => format!("{took} (since {since})"),
                        None => format!("since {since}"),
                    }
                } else {
                    "not claimed".to_owned()
                };
                vec![at(c, "/ref"), at(c, "/state"), claimed, at(c, "/title")]
            })
            .collect();
        out.push_str(&output::table(
            &["IN PROGRESS", "STATE", "CLAIMED", "TITLE"],
            &rows,
        ));
    }
    out
}

fn inbox_table(items: &[Value]) -> String {
    if items.is_empty() {
        return "The inbox is empty\n".into();
    }
    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|i| {
            vec![
                at(i, "/id"),
                at(i, "/kind"),
                at(i, "/card/ref"),
                at(i, "/pr"),
                at(i, "/created_at"),
                at(i, "/text"),
                at(i, "/note"),
            ]
        })
        .collect();
    output::table(
        &["ID", "KIND", "CARD", "PR", "ADDED", "TEXT", "NOTE"],
        &rows,
    )
}

/// Seconds since the epoch now, if the clock reads after it.
fn now() -> Option<i64> {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    i64::try_from(secs).ok()
}

/// How long ago the UTC time `at` (`2026-12-11T06:06:04.123Z`) was, as `3d 4h`, `2h 5m`
/// or `7m`; `None` when `at` does not read as one.
fn elapsed(at: &str, now: i64) -> Option<String> {
    let secs = (now - epoch_seconds(at)?).max(0);
    let (d, h, m) = (secs / 86_400, secs % 86_400 / 3_600, secs % 3_600 / 60);
    Some(match (d, h) {
        (0, 0) => format!("{m}m"),
        (0, _) => format!("{h}h {m}m"),
        _ => format!("{d}d {h}h"),
    })
}

/// Seconds since the epoch of a UTC time `YYYY-MM-DDTHH:MM:SS[.fff]Z`.
fn epoch_seconds(at: &str) -> Option<i64> {
    let b = at.as_bytes();
    let shape = b.len() >= 20
        && b[4] == b'-'
        && b[7] == b'-'
        && b[10] == b'T'
        && b[13] == b':'
        && b[16] == b':'
        && b[b.len() - 1] == b'Z';
    // Whole seconds, or a fraction of digits, then `Z`.
    if !shape {
        return None;
    }
    let fraction = match b[19] {
        b'Z' => b.len() == 20,
        b'.' => b.len() > 21 && b[20..b.len() - 1].iter().all(u8::is_ascii_digit),
        _ => false,
    };
    if !fraction {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let s = at.get(r)?;
        s.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| s.parse().ok())?
    };
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, s) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let month_days = match mo {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if !(1..=12).contains(&mo) || !(1..=month_days).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return None;
    }
    // Days from the civil date (Howard Hinnant's algorithm).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3_600 + mi * 60 + s)
}

/// Primes `card`: reads it with the claim id kept for it (`claim` wins when given), keeps
/// the versions and the card's workflow it answers, and drops the kept claim id once the
/// card is no longer claimed. Answers the server's JSON plus `pending`: the summary of
/// the write still to be sent again for this card, or null; and a warning for each key
/// the server answered lower than kept (its data was likely reset or rolled back).
pub fn prime(
    api: &dyn Api,
    file: &CardFile,
    card: &target::CardRef,
    claim: Option<&str>,
) -> Result<(Value, Vec<String>), Failure> {
    let path = format!("{}/prime", super::card::card_path(card));
    // What was kept before the request: an answer is compared with this, not with
    // what another run stored while the request was out.
    let before = file.read()?;
    let kept = before.claim_id.clone();
    let sent = match (claim, &kept) {
        (Some(claim), _) => Some((
            claim,
            "CARDPLAN_CLAIM is not a claim id: it may hold only visible ASCII characters"
                .to_owned(),
        )),
        (None, Some(kept)) => Some((kept.as_str(), bad_kept_claim(card))),
        (None, None) => None,
    };
    let mut primed = match sent {
        Some((claim, refusal)) => {
            if !is_claim_id(claim) {
                return Err(Failure::Local(refusal));
            }
            api.get_claimed(&path, claim)?
        }
        None => api.get(&path)?,
    };
    let Some(versions) = primed["versions"].as_object().cloned() else {
        return Err(not_cardplan());
    };
    if !primed["card"].is_object() {
        return Err(not_cardplan());
    }
    let workflow = primed.pointer("/plan/workflow").and_then(Value::as_str);
    let claimed = primed
        .pointer("/card/fields/workflow/claimed")
        .and_then(Value::as_bool);
    let (pending, behind) = file.update(|st| {
        let behind = st.merge_versions(&versions);
        if let Some(w) = workflow {
            st.workflow = Some(w.to_owned());
        }
        // Only a card no longer claimed drops the claim id: while it is held, a claim
        // taken over shows on the next write as `already_claimed`. And only the id read
        // before the request: one stored meanwhile is newer than this answer.
        if claimed == Some(false) && st.claim_id == kept {
            st.claim_id = None;
        }
        (st.pending.as_ref().map(|p| p.summary.clone()), behind)
    })?;
    primed["pending"] = pending.unwrap_or(Value::Null);
    let warnings = behind
        .iter()
        .filter(|b| before.versions.get(&b.key).is_some_and(|v| b.answered < *v))
        .map(|b| {
            format!(
                "the server answered {} version {} for {}/{}, lower than the {} kept here: \
                 its data may have been reset or rolled back; once you have checked, run \
                 `cardplan cache clear {}/{}` (it also forgets the card's claim id and any \
                 write still to be sent)",
                output::cell(&Value::from(b.key.as_str())),
                b.answered,
                card.project,
                card.code,
                before.versions[&b.key],
                card.project,
                card.code
            )
        })
        .collect();
    Ok((primed, warnings))
}

/// Whether `claim` can go in a header as is: 1 or more visible ASCII characters.
pub(super) fn is_claim_id(claim: &str) -> bool {
    !claim.is_empty() && claim.bytes().all(|b| b.is_ascii_graphic())
}

/// The refusal of a claim id kept for `card` that is not one (see [`is_claim_id`]).
pub(super) fn bad_kept_claim(card: &target::CardRef) -> String {
    format!(
        "the claim id kept for this card is not a claim id: it may hold only visible ASCII characters; set CARDPLAN_CLAIM to the right one, or run `cardplan cache clear {card}` to forget this card's kept state",
        card = card.full()
    )
}

/// A primed card for people.
pub fn prime_text(primed: &Value) -> String {
    let field = |p: &str| at(primed, p);
    let list = |p: &str| -> Vec<&Value> {
        primed
            .pointer(p)
            .and_then(Value::as_array)
            .map(|a| a.iter().collect())
            .unwrap_or_default()
    };
    let refs = |p: &str| -> String {
        let items: Vec<String> = list(p)
            .iter()
            .map(|c| {
                if c["hidden"] == true {
                    "(a card you cannot read)".to_owned()
                } else {
                    let mut out = at(c, "/ref");
                    for key in ["state", "kind"] {
                        if let Some(v) = c.get(key).filter(|v| !v.is_null()) {
                            out.push_str(&format!(" ({})", output::cell(v)));
                        }
                    }
                    out
                }
            })
            .collect();
        if items.is_empty() {
            "-".into()
        } else {
            items.join(", ")
        }
    };
    let mut out = format!("{}  {}\n", field("/ref"), field("/card/title"));
    out.push_str(&format!(
        "plan: {}/{} (workflow {}, done state {})\n",
        field("/plan/project"),
        field("/plan/plan"),
        field("/plan/workflow"),
        field("/plan/done_state")
    ));
    out.push_str(&format!(
        "type: {}  handled by: {}\n",
        field("/card/fields/type/name"),
        field("/handled_by")
    ));
    let claimed = if primed.pointer("/card/fields/workflow/claimed") == Some(&Value::Bool(true)) {
        match primed.pointer("/card/fields/workflow/claimed_at") {
            Some(at) if !at.is_null() => format!("claimed since {}", output::cell(at)),
            _ => "claimed".into(),
        }
    } else {
        "not claimed".into()
    };
    out.push_str(&format!(
        "state: {}  readiness: {}  {claimed}\n",
        field("/card/fields/workflow/state"),
        field("/readiness")
    ));
    for (label, pointer) in [
        ("waits on", "/waits_on"),
        ("gates open", "/gates_open"),
        ("blocks", "/blocks"),
        ("unlocks", "/unlocks"),
    ] {
        // Null is the server saying it could not work the list out.
        if primed.pointer(pointer).is_some_and(Value::is_null) {
            out.push_str(&format!(
                "{label}: unknown (the server could not work it out)\n"
            ));
        } else {
            out.push_str(&format!("{label}: {}\n", refs(pointer)));
        }
    }
    let next: Vec<String> = list("/allowed_next")
        .into_iter()
        .map(|m| {
            let missing = m["missing"].as_array().into_iter().flatten();
            let missing: Vec<String> = missing.map(output::cell).collect();
            // An older server lists plain state names.
            let to = output::cell(m.get("to").unwrap_or(m));
            match missing.is_empty() {
                true => to,
                false => format!("{to} (needs {})", missing.join(", ")),
            }
        })
        .collect();
    out.push_str(&format!(
        "allowed next: {}\n",
        if next.is_empty() {
            "-".into()
        } else {
            next.join(", ")
        }
    ));
    if let Some(roles) = primed["roles"].as_object().filter(|r| !r.is_empty()) {
        out.push_str("roles:\n");
        for (role, value) in roles {
            let role = output::cell(&Value::from(role.as_str()));
            match value.as_array() {
                Some(items) => {
                    out.push_str(&format!("  {role}:\n"));
                    for item in items {
                        out.push_str(&format!("    - {}\n", output::cell(item)));
                    }
                }
                None => out.push_str(&format!("  {role}: {}\n", output::cell(value))),
            }
        }
    }
    let decisions = list("/decisions");
    if !decisions.is_empty() {
        out.push_str("decisions:\n");
        for d in decisions {
            // A body keeps its line breaks, each line indented under the title.
            match d["body"].as_str() {
                Some(body) => {
                    out.push_str(&format!("  - {}:\n", at(d, "/title")));
                    for line in clean(body).lines() {
                        let pad = if line.is_empty() { "" } else { "      " };
                        out.push_str(&format!("{pad}{line}\n"));
                    }
                }
                None => out.push_str(&format!("  - {}: {}\n", at(d, "/title"), at(d, "/body"))),
            }
        }
    }
    if let Some(versions) = primed["versions"].as_object() {
        let all: Vec<String> = versions
            .iter()
            .map(|(k, v)| {
                format!(
                    "{}={}",
                    output::cell(&Value::from(k.as_str())),
                    output::cell(v)
                )
            })
            .collect();
        out.push_str(&format!("versions: {}\n", all.join(" ")));
    }
    match &primed["pending"] {
        Value::Null => {}
        pending => out.push_str(&format!(
            "pending: {} (the card's next status or note sends it again first)\n",
            summary(pending)
        )),
    }
    out
}

/// A pending write's summary in one line: `status to review, PR 118, note "…"`.
pub fn summary(pending: &Value) -> String {
    let mut parts = vec![at(pending, "/op")];
    if let Some(to) = pending["to"].as_str() {
        parts[0] = format!("{} to {}", parts[0], output::cell(&Value::from(to)));
    }
    match pending.get("pr") {
        Some(Value::Null) => parts.push("PR removed".to_owned()),
        Some(_) => parts.push(format!("PR {}", at(pending, "/pr"))),
        None => {}
    }
    if let Some(note) = pending["note"].as_str() {
        parts.push(format!("note \"{}\"", output::cell(&Value::from(note))));
    }
    for (key, label) in [("todo", "todo"), ("ask", "ask")] {
        if let Some(n) = pending[key].as_array().map(Vec::len).filter(|n| *n > 0) {
            parts.push(format!("{n} {label}"));
        }
    }
    parts.join(", ")
}

/// The opening prompt of `card`, as the server composes it.
pub fn prompt(api: &dyn Api, card: &target::CardRef) -> Result<String, Failure> {
    api.get_text(&format!("{}/prompt", super::card::card_path(card)))
}

/// `text` as a terminal shows it safely: line breaks (CRLF read as LF) and tabs kept,
/// every other character that moves or hides text shown as `?`, and a final line break.
pub fn printable(text: &str) -> String {
    let mut out = clean(text);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// `text` with line breaks (CRLF read as LF) and tabs kept and every other character
/// that moves or hides text, such as an escape sequence that would end a terminal's
/// bracketed paste, shown as `?`.
pub fn clean(text: &str) -> String {
    text.replace("\r\n", "\n")
        .split('\n')
        .map(|line| {
            line.split('\t')
                .map(|part| output::cell(&Value::from(part)))
                .collect::<Vec<_>>()
                .join("\t")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A clipboard program: its name, its arguments, and the environment it needs to be
/// worth trying.
struct Clipboard {
    program: &'static str,
    args: &'static [&'static str],
    needs: Option<&'static str>,
}

/// The clipboard programs tried in order.
fn clipboards() -> &'static [Clipboard] {
    const MACOS: &[Clipboard] = &[Clipboard {
        program: "pbcopy",
        args: &[],
        needs: None,
    }];
    const WINDOWS: &[Clipboard] = &[Clipboard {
        program: "clip",
        args: &[],
        needs: None,
    }];
    const OTHERS: &[Clipboard] = &[
        Clipboard {
            program: "wl-copy",
            args: &[],
            needs: Some("WAYLAND_DISPLAY"),
        },
        Clipboard {
            program: "xclip",
            args: &["-selection", "clipboard"],
            needs: Some("DISPLAY"),
        },
        Clipboard {
            program: "xsel",
            args: &["--clipboard", "--input"],
            needs: Some("DISPLAY"),
        },
    ];
    if cfg!(target_os = "macos") {
        MACOS
    } else if cfg!(windows) {
        WINDOWS
    } else {
        OTHERS
    }
}

/// The bytes `program` reads `text` from: UTF-16LE with a byte order mark for
/// Windows' `clip`, which reads other input in the console's code page; UTF-8 otherwise.
fn clipboard_bytes(program: &str, text: &str) -> Vec<u8> {
    if program == "clip" {
        let mut out = vec![0xFF, 0xFE];
        out.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        out
    } else {
        text.as_bytes().to_vec()
    }
}

/// Puts `text` on the clipboard through the first clipboard program that takes it.
pub fn copy(text: &str, env: &crate::settings::Env) -> Result<(), Failure> {
    let mut failed = Vec::new();
    for clip in clipboards() {
        if clip.needs.is_some_and(|var| env.var(var).is_none()) {
            failed.push(format!(
                "{} (no {})",
                clip.program,
                clip.needs.unwrap_or("")
            ));
            continue;
        }
        let mut command = std::process::Command::new(clip.program);
        if clip.program == "pbcopy" {
            // pbcopy reads UTF-8 only under a UTF-8 locale, and LC_ALL wins over LC_CTYPE.
            command.env_remove("LC_ALL").env("LC_CTYPE", "UTF-8");
        }
        let child = command
            .args(clip.args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        let mut child = match child {
            Ok(child) => child,
            Err(e) => {
                failed.push(format!("{} ({e})", clip.program));
                continue;
            }
        };
        let bytes = clipboard_bytes(clip.program, text);
        let written = child.stdin.take().map(|mut stdin| stdin.write_all(&bytes));
        match (written, child.wait()) {
            (Some(Ok(())), Ok(status)) if status.success() => return Ok(()),
            (Some(Err(e)), _) => failed.push(format!("{} ({e})", clip.program)),
            (_, Ok(status)) => failed.push(format!("{} ({status})", clip.program)),
            (_, Err(e)) => failed.push(format!("{} ({e})", clip.program)),
        }
    }
    Err(Failure::Local(format!(
        "no clipboard program took the text: {}; run without --copy and copy it yourself",
        failed.join(", ")
    )))
}

/// `inbox done`; `None` for any other command.
pub fn prepare(command: &Command) -> Result<Option<Prepared>, Failure> {
    let Command::Inbox {
        command: Some(InboxCommand::Done { id, write }),
    } = command
    else {
        return Ok(None);
    };
    let w = Write {
        method: Method::Post,
        path: format!("/api/v1/inbox/{id}/done"),
        body: b"{}".to_vec(),
        rerun: vec!["inbox".into(), "done".into(), id.to_string()],
        content: false,
        media: Media::Json,
    };
    Ok(Some(Prepared::new(w, write)?))
}

/// The line printed after `inbox done`.
pub fn done_line(response: &Value) -> String {
    format!(
        "Inbox item {} handled at {}",
        output::cell(&response["id"]),
        output::cell(&response["handled_at"])
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A server that answers prime with `claimed` and records the claim id each read
    /// sent; `meanwhile` runs between the read and the answer.
    struct Priming<'a> {
        server: crate::settings::Server,
        claimed: bool,
        sent: std::cell::RefCell<Vec<Option<String>>>,
        meanwhile: Box<dyn Fn() + 'a>,
    }

    impl Priming<'_> {
        fn answer(&self, claim: Option<&str>) -> Result<Value, Failure> {
            self.sent.borrow_mut().push(claim.map(str::to_owned));
            (self.meanwhile)();
            Ok(json!({
                "ref": "demo/C1",
                "plan": {"workflow": "merge"},
                "card": {"fields": {"workflow": {"state": "doing", "claimed": self.claimed}}},
                "versions": {"workflow": 2},
            }))
        }
    }

    impl Api for Priming<'_> {
        fn send_as(
            &self,
            _: crate::client::Method,
            path: &str,
            _: Option<&[u8]>,
            _: Option<&str>,
            _: &str,
        ) -> crate::client::Answer {
            panic!("prime reads through get or get_claimed, not {path}")
        }

        fn server(&self) -> &crate::settings::Server {
            &self.server
        }

        fn get(&self, path: &str) -> Result<Value, Failure> {
            assert_eq!(path, "/api/v1/cards/demo/C1/prime");
            self.answer(None)
        }

        fn get_claimed(&self, path: &str, claim_id: &str) -> Result<Value, Failure> {
            assert_eq!(path, "/api/v1/cards/demo/C1/prime");
            self.answer(Some(claim_id))
        }
    }

    /// A card's state file in a fresh cache, removed when dropped.
    struct Kept(std::path::PathBuf, crate::state::CardFile);

    impl Drop for Kept {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn kept(claim: Option<&str>) -> Kept {
        let root = std::env::temp_dir().join(format!("cardplan-prime-{}", uuid::Uuid::now_v7()));
        let env = crate::settings::Env::from_vars(std::collections::BTreeMap::from([(
            "XDG_CACHE_HOME".to_owned(),
            root.to_str().unwrap().to_owned(),
        )]));
        let server = crate::settings::Server::parse("https://plan.example").unwrap();
        let file = crate::state::Local::new(&env, &server, "t")
            .unwrap()
            .card(&c1());
        if let Some(claim) = claim {
            file.update(|st| st.claim_id = Some(claim.to_owned()))
                .unwrap();
        }
        Kept(root, file)
    }

    fn c1() -> target::CardRef {
        target::CardRef {
            project: "demo".into(),
            code: "C1".into(),
        }
    }

    fn priming<'a>(claimed: bool, meanwhile: impl Fn() + 'a) -> Priming<'a> {
        Priming {
            server: crate::settings::Server::parse("https://plan.example").unwrap(),
            claimed,
            sent: Default::default(),
            meanwhile: Box::new(meanwhile),
        }
    }

    #[test]
    fn prime_sends_the_kept_claim_id_and_keeps_it_while_the_card_is_claimed() {
        let k = kept(Some("c-kept"));
        let api = priming(true, || {});
        let (primed, _) = prime(&api, &k.1, &c1(), None).unwrap();
        assert_eq!(*api.sent.borrow(), [Some("c-kept".to_owned())]);
        assert_eq!(primed["pending"], Value::Null);
        let st = k.1.read().unwrap();
        assert_eq!(st.claim_id.as_deref(), Some("c-kept"));
        assert_eq!(st.versions["workflow"], 2);
        assert_eq!(st.workflow.as_deref(), Some("merge"));
    }

    #[test]
    fn prime_text_names_missing_fields_and_unknown_lists_and_keeps_decision_lines() {
        let primed = json!({
            "ref": "demo/C1",
            "plan": {"project": "demo", "plan": "r", "workflow": "merge"},
            "card": {"title": "One", "fields": {"workflow": {"state": "todo", "claimed": false}}},
            "waits_on": [],
            "allowed_next": [{"to": "doing", "missing": []},
                             {"to": "done", "missing": ["workflow.pr", "workflow.note"]}],
            "blocks": null,
            "decisions": [{"title": "Storage", "body": "Use SQLite.\n\nReason:\tsmall."}],
            "versions": {},
            "pending": null,
        });
        let text = prime_text(&primed);
        assert!(
            text.contains("blocks: unknown (the server could not work it out)\n"),
            "{text}"
        );
        assert!(text.contains("waits on: -\n"), "{text}");
        let next = "allowed next: doing, done (needs workflow.pr, workflow.note)\n";
        assert!(text.contains(next), "{text}");
        let mut older = primed.clone();
        older["allowed_next"] = json!(["doing", "done"]);
        let text_of_older = prime_text(&older);
        assert!(text_of_older.contains("allowed next: doing, done\n"));
        assert!(
            text.contains("  - Storage:\n      Use SQLite.\n\n      Reason:\tsmall.\n"),
            "{text}"
        );
    }

    #[test]
    fn prime_shows_the_write_still_to_be_sent() {
        let k = kept(None);
        let summary = json!({"op": "status", "to": "review", "pr": 118});
        k.1.update(|st| {
            st.pending = Some(crate::state::Pending {
                write_id: "w".into(),
                method: "POST".into(),
                path: "/api/v1/cards/demo/C1/status".into(),
                body: "{}".into(),
                summary: summary.clone(),
            })
        })
        .unwrap();
        let (primed, _) = prime(&priming(true, || {}), &k.1, &c1(), None).unwrap();
        assert_eq!(primed["pending"], summary);
        let text = prime_text(&primed);
        assert!(text.contains("pending: status to review, PR 118"), "{text}");
    }

    #[test]
    fn prime_warns_when_the_server_answers_a_version_lower_than_the_kept_one() {
        let k = kept(None);
        k.1.update(|st| {
            st.versions.insert("workflow".into(), 7);
        })
        .unwrap();
        let (primed, warnings) = prime(&priming(true, || {}), &k.1, &c1(), None).unwrap();
        assert_eq!(primed["versions"]["workflow"], 2);
        assert_eq!(k.1.read().unwrap().versions["workflow"], 7);
        assert_eq!(
            warnings,
            [
                "the server answered workflow version 2 for demo/C1, lower than the 7 kept here: \
              its data may have been reset or rolled back; once you have checked, run \
              `cardplan cache clear demo/C1` (it also forgets the card's claim id and any \
              write still to be sent)"
            ]
        );
    }

    #[test]
    fn prime_does_not_warn_about_a_version_stored_while_its_read_was_out() {
        let k = kept(None);
        let file = k.1.clone();
        let api = priming(true, move || {
            file.update(|st| {
                st.versions.insert("workflow".into(), 3);
            })
            .unwrap();
        });
        let (_, warnings) = prime(&api, &k.1, &c1(), None).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(k.1.read().unwrap().versions["workflow"], 3);
    }

    #[test]
    fn a_claim_with_no_time_reads_claimed() {
        let primed = json!({
            "card": {"fields": {"workflow": {"state": "doing", "claimed": true, "claimed_at": null}}},
            "pending": null,
        });
        let text = prime_text(&primed);
        assert!(text.contains("  claimed\n"), "{text}");
    }

    #[test]
    fn prime_drops_the_kept_claim_id_once_the_card_is_not_claimed() {
        let k = kept(Some("c-kept"));
        prime(&priming(false, || {}), &k.1, &c1(), None).unwrap();
        assert_eq!(k.1.read().unwrap().claim_id, None);
    }

    #[test]
    fn prime_without_a_claim_id_sends_none() {
        let k = kept(None);
        let api = priming(true, || {});
        prime(&api, &k.1, &c1(), None).unwrap();
        assert_eq!(*api.sent.borrow(), [None]);
        assert_eq!(k.1.read().unwrap().claim_id, None);
    }

    #[test]
    fn cardplan_claim_wins_over_the_kept_claim_id() {
        let k = kept(Some("c-kept"));
        let api = priming(true, || {});
        prime(&api, &k.1, &c1(), Some("c-env")).unwrap();
        assert_eq!(*api.sent.borrow(), [Some("c-env".to_owned())]);
        assert_eq!(k.1.read().unwrap().claim_id.as_deref(), Some("c-kept"));
    }

    #[test]
    fn prime_keeps_a_claim_id_stored_while_its_read_was_out() {
        let k = kept(Some("c-old"));
        let file = k.1.clone();
        let api = priming(false, move || {
            file.update(|st| st.claim_id = Some("c-new".into()))
                .unwrap();
        });
        prime(&api, &k.1, &c1(), None).unwrap();
        assert_eq!(k.1.read().unwrap().claim_id.as_deref(), Some("c-new"));
    }

    #[test]
    fn a_claim_id_that_cannot_go_in_a_header_names_where_it_came_from() {
        let k = kept(Some("c\tkept"));
        let api = priming(true, || {});
        let Err(Failure::Local(e)) = prime(&api, &k.1, &c1(), Some("c env")) else {
            panic!("refused")
        };
        assert!(e.starts_with("CARDPLAN_CLAIM is not a claim id"), "{e}");
        let Err(Failure::Local(e)) = prime(&api, &k.1, &c1(), None) else {
            panic!("refused")
        };
        assert!(
            e.starts_with("the claim id kept for this card is not"),
            "{e}"
        );
        assert!(e.contains("cardplan cache clear demo/C1"), "{e}");
        assert!(api.sent.borrow().is_empty());
    }

    #[test]
    fn utc_times_read_as_seconds_since_the_epoch() {
        assert_eq!(epoch_seconds("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(epoch_seconds("2000-03-01T00:00:00Z"), Some(951_868_800));
        assert_eq!(
            epoch_seconds("2026-12-11T06:06:04.123Z"),
            Some(1_796_969_164)
        );
        for bad in [
            "",
            "2026-12-11",
            "2026-13-01T00:00:00Z",
            "2026-12-11T06:06:04+08:00",
        ] {
            assert_eq!(epoch_seconds(bad), None, "{bad}");
        }
    }

    #[test]
    fn elapsed_time_is_short() {
        let at = "2026-12-11T06:00:00.000Z";
        let t = epoch_seconds(at).unwrap();
        assert_eq!(elapsed(at, t + 7 * 60).as_deref(), Some("7m"));
        assert_eq!(elapsed(at, t + 2 * 3600 + 300).as_deref(), Some("2h 5m"));
        assert_eq!(
            elapsed(at, t + 3 * 86_400 + 4 * 3600).as_deref(),
            Some("3d 4h")
        );
        // A clock behind the server's shows no negative time.
        assert_eq!(elapsed(at, t - 60).as_deref(), Some("0m"));
    }

    #[test]
    fn next_sends_its_filters_encoded() {
        use crate::cli::Who;
        assert_eq!(next_path(None, None), "/api/v1/next");
        assert_eq!(
            next_path(Some(Who::Agent), Some("m v&p")),
            "/api/v1/next?who=agent&phase=m%20v%26p"
        );
    }

    #[test]
    fn next_lists_each_card_with_who_it_is_for() {
        let cards = [
            json!({"ref": "demo/C2", "plan": "demo/r", "title": "Build", "lane": "1", "phase": null,
                   "type": "code", "who": "agent", "decide": false, "unlocks": 2}),
            json!({"ref": "demo/D1", "plan": "demo/r", "title": "Pick", "lane": null, "phase": "mvp",
                   "type": "decide", "who": "you", "decide": true, "unlocks": 0}),
        ];
        assert_eq!(
            next_table(&cards),
            "CARD     PLAN    LANE  PHASE  TYPE                FOR    UNLOCKS  TITLE\n\
             demo/C2  demo/r  1     -      code                agent  2        Build\n\
             demo/D1  demo/r  -     mvp    decide (to decide)  you    0        Pick\n"
        );
        assert_eq!(next_table(&[]), "No card can start\n");
    }

    #[test]
    fn blocked_shows_what_each_card_waits_on_and_how_long_cards_are_claimed() {
        let waiting = [json!({"ref": "demo/C3", "title": "Wait", "state": "todo",
            "waits_on": [{"ref": "demo/C2", "state": "review"}, {"hidden": true}]})];
        let active = [
            json!({"ref": "demo/C2", "title": "Build", "state": "review", "claimed": true,
                   "claimed_at": "2026-12-11T06:00:00.000Z"}),
            json!({"ref": "demo/C4", "title": "Left", "state": "doing", "claimed": false,
                   "claimed_at": null}),
        ];
        let now = epoch_seconds("2026-12-11T08:30:00Z");
        let text = blocked_text(&waiting, &active, now);
        assert!(
            text.contains("demo/C3  todo   demo/C2 (review), (a card you cannot read)  Wait"),
            "{text}"
        );
        assert!(
            text.contains("demo/C2      review  2h 30m (since 2026-12-11T06:00:00.000Z)  Build"),
            "{text}"
        );
        assert!(text.contains("demo/C4      doing   not claimed"), "{text}");
        let untimed = [json!({"ref": "demo/C6", "title": "T", "state": "doing",
            "claimed": true, "claimed_at": null})];
        assert!(blocked_text(&[], &untimed, now).contains("demo/C6      doing  claimed  T"));
        let unknown = [json!({"ref": "demo/C5", "title": "Odd", "state": "todo", "waits_on": []})];
        assert!(blocked_text(&unknown, &[], now).contains("demo/C5  todo   -         Odd"));
        assert_eq!(
            blocked_text(&[], &[], now),
            "No card waits\n\nNo card is in progress\n"
        );
    }

    #[test]
    fn the_inbox_lists_items_with_their_card() {
        let items = [json!({"id": 7, "kind": "ask", "text": "Which wall?",
            "created_at": "2026-12-11T06:00:00.000Z",
            "card": {"ref": "demo/C2", "code": "C2", "title": "Build"},
            "plan": "demo/r", "pr": 118, "note": "PR #118"})];
        assert_eq!(
            inbox_table(&items),
            "ID  KIND  CARD     PR   ADDED                     TEXT         NOTE\n\
             7   ask   demo/C2  118  2026-12-11T06:00:00.000Z  Which wall?  PR #118\n"
        );
        assert_eq!(inbox_table(&[]), "The inbox is empty\n");
    }

    #[test]
    fn a_listing_without_its_list_is_not_cardplans_answer() {
        assert!(list(&json!({"cards": [1]}), "cards").is_err());
        assert!(list(&json!({}), "cards").is_err());
        assert!(list(&json!({"cards": []}), "cards").is_ok());
    }

    #[test]
    fn a_printed_prompt_keeps_its_lines_and_tabs_only() {
        assert_eq!(printable("a\tb\r\nc\x1b[2Jd\r"), "a\tb\nc?[2Jd?\n");
        assert_eq!(printable("done\n"), "done\n");
        assert_eq!(clean("a\x1b[201~\nb"), "a?[201~\nb");
    }

    #[test]
    fn windows_clip_reads_utf16_with_a_byte_order_mark() {
        assert_eq!(
            clipboard_bytes("clip", "示a"),
            [0xFF, 0xFE, 0x3A, 0x79, 0x61, 0x00]
        );
        assert_eq!(clipboard_bytes("pbcopy", "示"), "示".as_bytes());
    }

    #[test]
    fn a_pending_write_reads_in_one_line() {
        let pending = json!({"op": "status", "to": "review", "pr": 118, "note": "PR #118",
            "todo": ["a", "b"], "ask": []});
        assert_eq!(
            summary(&pending),
            "status to review, PR 118, note \"PR #118\", 2 todo"
        );
        assert_eq!(
            summary(&json!({"op": "note", "note": "x"})),
            "note, note \"x\""
        );
    }

    #[test]
    fn inbox_done_reruns_with_the_item_id() {
        let cli = crate::cli::Cli::parse_args(["cardplan", "inbox", "done", "7"]).unwrap();
        let p = prepare(&cli.command).unwrap().unwrap();
        assert_eq!(p.write.path, "/api/v1/inbox/7/done");
        assert_eq!(p.write.body, b"{}");
        assert_eq!(p.write.rerun, ["inbox", "done", "7"]);
        for bad in ["x", "0", "9223372036854775808"] {
            assert!(crate::cli::Cli::parse_args(["cardplan", "inbox", "done", bad]).is_err());
        }
    }
}
