use serde_json::Value;

use crate::card::Card;
use crate::schema::{DataSchema, Role};

/// Which of a plan's two shared opening texts a card type uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PreambleKind {
    Preamble,
    OpPreamble,
}

impl PreambleKind {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "preamble" => Some(Self::Preamble),
            "op_preamble" => Some(Self::OpPreamble),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Preamble => "preamble",
            Self::OpPreamble => "op_preamble",
        }
    }
}

/// A plan's two shared opening texts. An empty text counts as unset.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Preambles<'a> {
    pub preamble: Option<&'a str>,
    pub op_preamble: Option<&'a str>,
}

impl<'a> Preambles<'a> {
    /// The text a type that names `kind` starts with; `None` when the type
    /// names none or the plan has not set that text.
    pub fn select(&self, kind: Option<PreambleKind>) -> Option<&'a str> {
        let text = match kind? {
            PreambleKind::Preamble => self.preamble,
            PreambleKind::OpPreamble => self.op_preamble,
        };
        text.filter(|t| !t.is_empty())
    }
}

/// Values for the placeholders that do not come from the card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placeholders<'a> {
    /// The project slug; `{PLAN}` is `project/plan`, `{REF}` is `project/CODE`.
    pub project: &'a str,
    /// The plan slug.
    pub plan: &'a str,
    /// `{PAGE_URL}`: the card's page.
    pub page_url: &'a str,
    /// `{DONE_STATE}`: the done-class state of the workflow the card follows.
    pub done_state: &'a str,
}

/// The opening prompt for `card`: the shared text its type selects, then
/// `Item <CODE>: <English title>` when a schema in `schemas` declares a
/// `title_en` role, then the `prompt` role's value, joined by blank lines,
/// with placeholders substituted. Leading blank lines and trailing
/// whitespace are trimmed from each part, and blank parts are left out.
/// `schemas` are the data schemas the card's type applies, then the roles its modules
/// provide ([`crate::module::Registry::role_schemas`]), already checked together.
///
/// The English title falls back to the card title when the `title_en` value
/// is blank; `{TITLE}` takes the same value. Placeholders are replaced in the
/// preamble and the prompt, in one pass, so text that a placeholder or the
/// item line brings in is never substituted again.
pub fn compose(
    card: &Card,
    schemas: &[&DataSchema],
    preamble: Option<&str>,
    places: &Placeholders<'_>,
) -> String {
    let roles = card.roles(schemas);
    let role_text = |role| roles.get(&role).and_then(Value::as_str);
    let has_title_en = schemas
        .iter()
        .flat_map(|s| s.fields.values())
        .any(|f| f.role == Some(Role::TitleEn));
    let title = role_text(Role::TitleEn)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or(&card.title);

    let fill = |text: &str| substitute(text, card.code(), title, places);
    let item = has_title_en.then(|| format!("Item {}: {}", card.code(), title));
    let parts = [preamble.map(fill), item, role_text(Role::Prompt).map(fill)];
    let parts: Vec<&str> = parts
        .iter()
        .flatten()
        .map(|p| drop_leading_blank_lines(p.trim_end()))
        .filter(|p| !p.is_empty())
        .collect();
    parts.join("\n\n")
}

/// `text` from its first line that is not blank, keeping that line's indent.
fn drop_leading_blank_lines(text: &str) -> &str {
    let lead = text.len() - text.trim_start().len();
    let start = text[..lead].rfind('\n').map_or(0, |i| i + 1);
    &text[start..]
}

fn substitute(text: &str, code: &str, title: &str, places: &Placeholders<'_>) -> String {
    let plan = format!("{}/{}", places.project, places.plan);
    let reference = format!("{}/{}", places.project, code);
    let value = |name: &str| -> Option<&str> {
        Some(match name {
            "CODE" => code,
            "TITLE" => title,
            "PAGE_URL" => places.page_url,
            "PLAN" => &plan,
            "REF" => &reference,
            "DONE_STATE" => places.done_state,
            _ => return None,
        })
    };
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        // A name is a run of uppercase letters and underscores, so the scan
        // never runs past the next character that cannot be in one.
        let len = after
            .bytes()
            .take_while(|b| b.is_ascii_uppercase() || *b == b'_')
            .count();
        match after[len..]
            .starts_with('}')
            .then(|| value(&after[..len]))
            .flatten()
        {
            Some(v) => {
                out.push_str(v);
                rest = &after[len + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Expands to how both progress sections describe the optional inbox flags
/// of the final status command.
macro_rules! inbox_flags {
    () => {
        "     adding one --todo \"<thing left for me>\" per thing left for me and one
     --ask \"<question>\" per question I still need to answer (each lands in
     my inbox); none if nothing is.
"
    };
}

/// How both progress sections describe the optional inbox flags.
pub const INBOX_FLAGS: &str = inbox_flags!();

/// Expands to the failure handling both progress sections end with, so the
/// two cannot drift apart.
macro_rules! on_failure {
    () => {
        "When a command fails:
  - It timed out or the connection dropped: run the same command again.
  - Exit code 3: the CLI only resent an earlier unconfirmed write for this card
    and did not run your command; it prints that write and its result. If that
    write is what you were doing, its result is your result: success means done,
    an error is handled like that error below. Otherwise run your command again.
  - out_of_scope: stop and tell me.
  - busy: wait a few seconds and run the same command again.
  - version_conflict: run cardplan prime {REF} and retry once.
  - already_claimed after your container restarted: retry once with
    CARDPLAN_CLAIM=<the claim_id you kept>; otherwise stop and tell me.
  - gate_open: stop and tell me which cards in detail.cards are still missing.
  - Anything else: stop and tell me. Never use --force or --ignore-gates.
Never edit card content."
    };
}

/// What a session does when a cardplan command fails; shared by both
/// progress sections.
pub const ON_FAILURE: &str = on_failure!();

/// The progress section for a plan's `preamble` text, for cards that report
/// a PR. [`compose`] does not add it: it is part of the preamble the plan stores.
pub const CODE_PROGRESS: &str = concat!(
    "Keep this card's progress current with the cardplan CLI (already on PATH;
CARDPLAN_SERVER, CARDPLAN_TOKEN and the Cloudflare Access credentials are set
in this environment). Only touch card {REF}. In order:
  1. Run cardplan prime {REF} --json, then ask me every \"ask first\" item with
     AskUserQuestion before changing anything.
  2. Claim the card: cardplan status {REF} doing --json, and keep the returned claim_id.
     If it is refused as not_ready, stop and tell me; for already_claimed,
     see below.
  3. Right after you open the PR:
     cardplan status {REF} review --pr N --note \"PR #N\"
     If it is refused as field_required, run it again with the right --pr N.
  4. Only after I explicitly say to merge and the squash commit is read back
     from main:
     cardplan status {REF} {DONE_STATE} --note \"已合併 PR #N\"
     If it is refused as field_required, run it again with --pr N.
",
    inbox_flags!(),
    "Never merge the PR yourself unless I say so.
",
    on_failure!()
);

/// The progress section for a plan's `op_preamble` text, for cards without
/// a PR. [`compose`] does not add it: it is part of the preamble the plan stores.
pub const OP_PROGRESS: &str = concat!(
    "Keep this card's progress current with the cardplan CLI (already on PATH;
CARDPLAN_SERVER, CARDPLAN_TOKEN and the Cloudflare Access credentials are set
in this environment). Only touch card {REF}. This card has no PR. In order:
  1. Run cardplan prime {REF} --json, then ask me every \"ask first\" item with
     AskUserQuestion before changing anything.
  2. Claim the card: cardplan status {REF} doing --json, and keep the returned claim_id.
     If it is refused as not_ready, stop and tell me; for already_claimed,
     see below.
  3. Op card: prepare the steps. Do the ones you can do here; anything that needs
     my accounts, my devices or other people, write down as steps for me and wait
     for me to report back. Decide card: lay out the options and ask me with
     AskUserQuestion. Then:
     cardplan status {REF} review --note \"<what was done, or the options>\"
  4. Only after I confirm the result (op) or give my answer (decide):
     cardplan status {REF} {DONE_STATE} --note \"<result, or my decision in my words>\"
",
    inbox_flags!(),
    "     A decide card's note becomes the plan's decision and cannot be empty.
",
    on_failure!()
);
