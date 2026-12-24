//! What a session reads about its card: `prime` and the composed opening prompt.

use super::card::{Around, around, bad_card, card_json, class, link_json, load, merged, reserved};
use super::refs;
use super::secret::{claim_hash, hex};
use super::status::{card_of, data_schemas, end_of, types_of, workflow_in};
use super::token::Caller;
use crate::store::index::card_ref;
use crate::store::{CardHead, PlanRow, ReadStore, Rejection, SchemaRow, Scope, StoreError};
use cardplan_core::module::{
    self, CardModule, Link, LinkKind, Preamble, ReadView, Registry, RuleIssue, TypeDef, gates_open,
    missing_fields,
};
use cardplan_core::prompt::{Placeholders, PreambleKind, Preambles, compose};
use cardplan_core::readiness::{CardStatus, LinkTarget, Readiness, readiness};
use cardplan_core::schema::DataSchema;
use cardplan_core::workflow::{StateClass, Workflow};
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap};

/// Everything a session needs to start on the card `code` of `project`, in one read: the
/// card, its versions, who handles its type, roles, readiness, links, reservations, the
/// plan's live decisions and the moves the caller may make now.
pub async fn prime<S: ReadStore>(
    store: &S,
    registry: &Registry,
    caller: &Caller,
    project: &str,
    code: &str,
    claim_id: Option<&str>,
) -> Result<Result<Value, Rejection>, StoreError> {
    let read = checked_prime(store, registry, caller, project, code, claim_id).await?;
    Ok(read.map(|(prime, _)| prime))
}

/// [`prime`], with whether the stored data the card's moves depend on is sound; no move is
/// offered when it is not.
pub(super) async fn checked_prime<S: ReadStore>(
    store: &S,
    registry: &Registry,
    caller: &Caller,
    project: &str,
    code: &str,
    claim_id: Option<&str>,
) -> Result<Result<(Value, bool), Rejection>, StoreError> {
    let (set, readable, head) = match load(store, caller, project, code).await? {
        Ok(found) => found,
        Err(r) => return Ok(Err(r)),
    };
    let readable = readable.as_deref();
    let rows: Vec<&SchemaRow> = set.rows.iter().collect();
    let plan = plan_of(store, project, head.plan_id).await?;
    let workflow =
        workflow_in(&store.workflows(head.plan_id).await?, &head.type_name).map_err(internal)?;
    let card = card_of(&head).map_err(internal)?;
    let Around {
        mut others,
        blocked,
        bad_source,
    } = around(store, registry, &head, &rows).await?;
    // The start targets of the cards this one blocks, to tell which it unlocks.
    let sources: Vec<CardHead> = blocked
        .iter()
        .flatten()
        .filter_map(|b| others.get(&b.card).cloned())
        .collect();
    let wanted: Vec<i64> = sources
        .iter()
        .flat_map(|s| link_targets(s, LinkKind::Start))
        .filter(|id| !others.contains_key(id))
        .collect();
    for other in store.cards_by_ids(head.project_id, &wanted).await? {
        others.insert(other.id, other);
    }
    let (ready, out) =
        card_json(&head, &others, readable, true, Some(registry)).map_err(internal)?;
    let types = types_of(&rows, Some(head.plan_id));
    let def = types
        .as_ref()
        .map_err(|m| bad_card(&head, m))
        .ok()
        .and_then(|t| t.get(&head.type_name).cloned());
    let merged_schemas = applied_schemas(&rows, &head, def.as_ref());
    let schemas_ok = merged_schemas.is_ok();
    let schemas = merged_schemas.unwrap_or_default();
    let provided = def.as_ref().map(|d| registry.role_schemas(d));
    let provided = provided.unwrap_or_default();
    let roles: Map<String, Value> = card
        .roles(&schemas.iter().chain(&provided).collect::<Vec<_>>())
        .into_iter()
        .map(|(role, value)| (role.as_str().to_owned(), value))
        .collect();

    let mut seen = BTreeSet::new();
    let waits_on: Vec<Value> = ready
        .as_ref()
        .map_or(&[][..], Readiness::waits_on)
        .iter()
        .filter(|c| seen.insert(c.as_str()))
        .filter_map(|c| {
            let t = link_targets(&head, LinkKind::Start)
                .filter_map(|id| others.get(&id))
                .find(|t| t.code == *c)?;
            Some(with_state(link_json(project, t, readable, None), t))
        })
        .collect();
    let (gates, unknown) = open_gates(store, &head, &others, &rows).await?;
    let gates_json: Vec<Value> = gates
        .iter()
        .map(|t| with_state(link_json(project, t, readable, Some("finish")), t))
        .collect();
    let blocks: Value = match &blocked {
        Some(blocked) => blocked
            .iter()
            .filter_map(|b| {
                let from = others.get(&b.card)?;
                Some(link_json(project, from, readable, Some(b.kind.as_str())))
            })
            .collect(),
        None => Value::Null,
    };
    let unlocks: Vec<Value> = match ready {
        None | Some(Readiness::Closed) => vec![],
        _ => blocked
            .iter()
            .flatten()
            .filter(|b| b.kind == LinkKind::Start)
            .filter_map(|b| others.get(&b.card))
            // Whether a hidden card turns ready depends on cards the caller cannot read.
            .filter(|s| readable.is_none_or(|p| p.contains(&s.plan_id)))
            .filter(|s| unlocked_by(s, head.id, &others))
            .map(|s| link_json(project, s, readable, None))
            .collect(),
    };
    let reserved = reserved(store, head.id).await?;
    let decisions: Vec<Value> = store
        .decisions(head.plan_id)
        .await?
        .into_iter()
        .map(|(title, body)| json!({"title": title, "body": body}))
        .collect();
    // Bad stored data on the card's type settings, its workflow's rules or a linked card
    // makes every status write answer 500, so no move is offered.
    let bad_start = link_targets(&head, LinkKind::Start)
        .filter_map(|id| others.get(&id))
        .any(|t| end_of(t, &rows, &[]).map_err(|m| bad_card(t, &m)).is_err());
    let bad_rules = registry.check_rules(&workflow).err().unwrap_or_default();
    for RuleIssue { path, detail } in &bad_rules {
        bad_card(
            &head,
            &format!("workflow {}, {path}: {detail}", workflow.name()),
        );
    }
    let rules_ok = bad_rules.is_empty();
    let sound = types.is_ok() && schemas_ok && rules_ok && !unknown && !bad_source && !bad_start;
    let writable = sound && !head.archived && !merged(&head) && plan.status != "archived";
    // A session writes to an active card only with its claim: it holds the card only when
    // it presents the claim id whose hash the card stores.
    let session = caller.scope == Scope::Session;
    let held = head
        .fields
        .pointer("/workflow/claim_hash")
        .and_then(Value::as_str);
    let presented = claim_id.map(|c| hex(&claim_hash(c)));
    let holds = held.is_some_and(|h| presented.as_deref() == Some(h));
    let active = class(&head).is_ok_and(|c| c == StateClass::Active);
    let theirs = !(session && active && !holds);
    // A done card that links to an archived card that is not closed may not leave the
    // done class: the write answers `card_archived`. A module may refuse it too.
    let mut stuck = link_targets(&head, LinkKind::Start)
        .chain(link_targets(&head, LinkKind::Finish))
        .filter_map(|id| others.get(&id))
        .any(|t| t.archived && !merged(t) && class(t).is_ok_and(|c| c != StateClass::Done));
    // The modules whose checks run on the card.
    let shown = |m: &&dyn CardModule| {
        registry.plugin(m.name()).is_none()
            || m.every_type()
            || def.as_ref().is_some_and(|d| d.uses(m.name()))
    };
    // Read only for a card that some move takes out of the done class.
    let done = |s: &str| workflow.class_of(s) == Some(StateClass::Done);
    let mut states = workflow.states().iter();
    if !stuck
        && writable
        && done(&head.state)
        && states.any(|s| !done(&s.key) && workflow.transition(&head.state, &s.key).is_some())
    {
        let refs = refs::followed(store, registry, &head).await?;
        stuck = registry
            .modules()
            .filter(shown)
            .any(|m| m.stays_done(&refs));
    }
    let allowed_next = match (&ready, writable && theirs) {
        (Some(ready), true) => {
            let moves = allowed_next(&workflow, &head.state, ready, !gates.is_empty(), session);
            stay_done(&workflow, &head.state, moves, stuck)
        }
        _ => vec![],
    };
    // What each move still needs, for a write to send or an edit to fill in first.
    let allowed_next: Vec<Value> = (allowed_next.iter())
        .map(|to| json!({"to": to, "missing": missing_fields(&workflow, &card, to)}))
        .collect();

    let mut prime = json!({
        "ref": format!("{project}/{}", head.code),
        "plan": {
            "project": project,
            "plan": plan.slug,
            // The one this card follows.
            "workflow": workflow.name(),
            "done_state": workflow.done_state(),
        },
        "card": {"code": out["code"], "title": out["title"], "fields": out["fields"]},
        "versions": card.versions(),
        "handled_by": def.as_ref().map(|d| d.handled_by.as_str()),
        "roles": roles,
        "readiness": ready.as_ref().map(Readiness::as_str),
        "waits_on": waits_on,
        "gates_open": gates_json,
        "blocks": blocks,
        "unlocks": unlocks,
        "reserved": reserved,
        "decisions": decisions,
        "allowed_next": allowed_next,
    });
    let modules: Map<String, Value> = registry
        .modules()
        .filter(shown)
        .filter_map(|m| Some((m.name().to_owned(), m.decorate(&ReadView { card: &card })?)))
        .collect();
    if !modules.is_empty() {
        prime["modules"] = Value::Object(modules);
    }
    Ok(Ok((prime, sound)))
}

/// The opening prompt of the card `code` of `project`: the shared text its type selects,
/// the item line and the card's own prompt, with placeholders filled in. `{PAGE_URL}`
/// is the card page, `/cards/{project}/{code}`, under `public_url` (the path alone when
/// `None`).
pub async fn prompt<S: ReadStore>(
    store: &S,
    registry: &Registry,
    caller: &Caller,
    project: &str,
    code: &str,
    public_url: Option<&str>,
) -> Result<Result<String, Rejection>, StoreError> {
    let (set, _, head) = match load(store, caller, project, code).await? {
        Ok(found) => found,
        Err(r) => return Ok(Err(r)),
    };
    let rows: Vec<&SchemaRow> = set.rows.iter().collect();
    let plan = plan_of(store, project, head.plan_id).await?;
    let workflow =
        workflow_in(&store.workflows(head.plan_id).await?, &head.type_name).map_err(internal)?;
    let card = card_of(&head).map_err(internal)?;
    // Type settings that do not parse leave the prompt without a preamble or roles.
    let types = types_of(&rows, Some(head.plan_id))
        .map_err(|m| bad_card(&head, &m))
        .ok();
    let def = types.as_ref().and_then(|t| t.get(&head.type_name));
    let mut schemas = applied_schemas(&rows, &head, def).unwrap_or_default();
    schemas.extend(def.map(|d| registry.role_schemas(d)).unwrap_or_default());
    let (preamble, op_preamble) = store.preambles(head.plan_id).await?;
    let preambles = Preambles {
        preamble: preamble.as_deref(),
        op_preamble: op_preamble.as_deref(),
    };
    let kind = def.and_then(|d| d.preamble).map(|p| match p {
        Preamble::Preamble => PreambleKind::Preamble,
        Preamble::OpPreamble => PreambleKind::OpPreamble,
    });
    let page_url = format!(
        "{}/cards/{project}/{}",
        public_url.unwrap_or_default(),
        head.code
    );
    let places = Placeholders {
        project,
        plan: &plan.slug,
        page_url: &page_url,
        done_state: workflow.done_state(),
    };
    let text = compose(
        &card,
        &schemas.iter().collect::<Vec<_>>(),
        preambles.select(kind),
        &places,
    );
    Ok(Ok(text))
}

/// The server's public base URL, which page links start with: `http://` or `https://`
/// (written lowercase); a host, either dot-separated labels of ASCII letters, digits and
/// hyphens that neither start nor end with a hyphen (one trailing dot allowed) or an IPv6
/// address in brackets; an optional port from 1 to 65535; and an optional path, where `%`
/// only starts an escape of two hex digits. No query, fragment, `@` or trailing slash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicUrl(String);

impl PublicUrl {
    /// `raw` as a public URL; `None` when it is not one.
    pub fn parse(raw: &str) -> Option<Self> {
        public_url(raw).map(Self)
    }

    /// The URL, without a trailing slash.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn public_url(raw: &str) -> Option<String> {
    let (scheme, rest) = raw.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return None;
    }
    let authority = rest.split('/').next().unwrap_or_default();
    // A bracketed IPv6 host keeps its colons; any other host has none, and no brackets.
    let (host, port, brackets) = match authority.strip_prefix('[') {
        Some(inner) => {
            let (ip, after) = inner.split_once(']')?;
            ip.parse::<std::net::Ipv6Addr>().ok()?;
            let port = after
                .strip_prefix(':')
                .or((!after.is_empty()).then_some("x"));
            (ip, port, 2)
        }
        None => match authority.split_once(':') {
            Some((host, port)) => (host, Some(port), 0),
            None => (authority, None, 0),
        },
    };
    let port_ok = port.is_none_or(|p| {
        p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok_and(|n| n != 0)
    });
    // A name host is ASCII letters, digits, dots and hyphens (an IDN in its xn-- form).
    // Each label is non-empty and neither starts nor ends with a hyphen; one trailing dot
    // (a fully qualified name) is fine.
    let host_ok = brackets == 2
        || host
            .strip_suffix('.')
            .unwrap_or(host)
            .split('.')
            .all(|label| {
                !label.is_empty()
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            });
    // A `%` starts an escape of two hex digits.
    let escapes_ok = rest
        .split('%')
        .skip(1)
        .all(|after| after.len() >= 2 && after.as_bytes()[..2].iter().all(u8::is_ascii_hexdigit));
    let clean = |c: char| c.is_ascii_graphic() && !"?#@\"<>\\^`{|}".contains(c);
    let only_host_brackets = rest.matches(['[', ']']).count() == brackets;
    (!host.is_empty()
        && host_ok
        && escapes_ok
        && port_ok
        && only_host_brackets
        && rest.chars().all(clean))
    .then(|| format!("{scheme}://{}", rest.trim_end_matches('/')))
}

fn internal(message: impl ToString) -> StoreError {
    StoreError::Internal(message.to_string())
}

/// The plan `id` of `project`.
async fn plan_of<S: ReadStore>(store: &S, project: &str, id: i64) -> Result<PlanRow, StoreError> {
    store
        .plans(Some(project))
        .await?
        .into_iter()
        .find(|p| p.id == id)
        .ok_or_else(|| internal(format!("no plan {id} in project {project}")))
}

/// The data schemas the card's type applies, merged in its plan; `Err` (logged) when
/// they do not merge.
pub(super) fn applied_schemas(
    rows: &[&SchemaRow],
    head: &CardHead,
    def: Option<&TypeDef>,
) -> Result<Vec<DataSchema>, ()> {
    let names = def.map(|d| d.schemas.clone()).unwrap_or_default();
    data_schemas(rows, Some(head.plan_id), &names).map_err(|m| bad_card(head, &m))
}

/// The ids `head` links to with `kind`, in link order.
pub(super) fn link_targets(head: &CardHead, kind: LinkKind) -> impl Iterator<Item = i64> + '_ {
    head.fields
        .pointer("/links/items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(move |item| item.get("kind").and_then(Value::as_str) == Some(kind.as_str()))
        .filter_map(|item| item.get("to").and_then(card_ref))
}

/// `link` with the linked card's state, unless it is hidden.
fn with_state(mut link: Value, card: &CardHead) -> Value {
    if link.get("hidden").is_none() {
        link["state"] = Value::from(card.state.clone());
    }
    link
}

/// The finish-link targets of `head` whose gate is not met yet, in link order, and
/// whether a target was left out (logged) because it is missing or its stored data is
/// bad.
async fn open_gates<'a, S: ReadStore>(
    store: &S,
    head: &CardHead,
    others: &'a HashMap<i64, CardHead>,
    rows: &[&SchemaRow],
) -> Result<(Vec<&'a CardHead>, bool), StoreError> {
    let links: Vec<Link> = link_targets(head, LinkKind::Finish)
        .map(|to| Link {
            to,
            kind: LinkKind::Finish,
        })
        .collect();
    let mut ends = Vec::new();
    let mut unknown = false;
    for link in &links {
        let Some(target) = others.get(&link.to) else {
            eprintln!(
                "cardplan-server: card {} has a finish link to no card of the project",
                head.id
            );
            unknown = true;
            continue;
        };
        let decided = match target.decides && store.valid_decision(target.id).await? {
            true => vec![target.id],
            false => vec![],
        };
        match end_of(target, rows, &decided) {
            Ok(end) => ends.push(end),
            Err(m) => {
                bad_card(target, &m);
                unknown = true;
            }
        }
    }
    let open = gates_open(&links, &ends)
        .iter()
        .filter_map(|c| others.get(&c.card))
        .collect();
    Ok((open, unknown))
}

/// Whether `source`, which waits on the card `this`, turns ready once `this` closes: it
/// is not started and every other start target is closed.
pub(super) fn unlocked_by(source: &CardHead, this: i64, others: &HashMap<i64, CardHead>) -> bool {
    let Ok(own) = class(source) else {
        return false;
    };
    let mut start = Vec::new();
    for id in link_targets(source, LinkKind::Start) {
        if id == this {
            continue;
        }
        let Some(target) = others.get(&id) else {
            return false;
        };
        let Ok(class) = class(target) else {
            return false;
        };
        start.push(LinkTarget {
            code: target.code.clone(),
            class,
            merged: merged(target),
            valid_decision: None,
        });
    }
    let status = CardStatus {
        class: own,
        merged: merged(source),
    };
    readiness(status, &start) == Readiness::Ready
}

/// `moves` from `state`, less those out of the done class when the card is `stuck`.
fn stay_done(workflow: &Workflow, state: &str, moves: Vec<String>, stuck: bool) -> Vec<String> {
    let done = |s: &str| workflow.class_of(s) == Some(StateClass::Done);
    if !(stuck && done(state)) {
        return moves;
    }
    moves.into_iter().filter(|m| done(m)).collect()
}

/// The states a status write without force or `ignoreGates` may move the card to from
/// `state`: the workflow's transitions, less a move into the active class unless the card
/// is ready, a move into the done class while gates are open, and, for a session, the
/// moves its claim rule refuses (from outside the active class only a claim or a move
/// between the open and parked classes); in the workflow's state order. A card that waits
/// on others may not start, but may make the other moves. The caller checks the rest:
/// whether a session holds an active card's claim, links that keep a done card done, and
/// bad stored data (an unknown gate included), which leaves no move. A move that a rule
/// refuses until a field has a value (`field_required`, `decision_empty`) is listed; the
/// caller names those fields.
pub(super) fn allowed_next(
    workflow: &Workflow,
    state: &str,
    ready: &Readiness,
    gated: bool,
    session: bool,
) -> Vec<String> {
    use StateClass::{Active, Done, Open, Parked};
    let caller = if session {
        module::Caller::Session
    } else {
        module::Caller::Owner
    };
    let Some(from) = workflow.class_of(state) else {
        return vec![];
    };
    workflow
        .states()
        .iter()
        .filter(|s| workflow.allows(state, &s.key, caller))
        .filter(|s| !(s.class == Active && from != Active && *ready != Readiness::Ready))
        .filter(|s| !(gated && s.class == Done && from != Done))
        .filter(|s| {
            !session
                || from == Active
                || s.class == Active
                || matches!((from, s.class), (Open, Parked) | (Parked, Open))
        })
        .map(|s| s.key.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use cardplan_core::workflow::{StateDef, TransitionDef, WorkflowDef};

    #[test]
    fn public_urls_are_http_with_a_host() {
        assert_eq!(
            public_url("https://plan.example.com/").as_deref(),
            Some("https://plan.example.com")
        );
        assert_eq!(
            public_url("http://[::1]/cp").as_deref(),
            Some("http://[::1]/cp")
        );
        assert_eq!(
            public_url("http://[::1]:9000").as_deref(),
            Some("http://[::1]:9000")
        );
        assert_eq!(
            public_url("http://localhost:9000/cp").as_deref(),
            Some("http://localhost:9000/cp")
        );
        assert_eq!(
            public_url("https://xn--r8jz45g.jp./a%20b").as_deref(),
            Some("https://xn--r8jz45g.jp./a%20b")
        );
        assert_eq!(
            public_url("HTTPS://Plan.example.com").as_deref(),
            Some("https://Plan.example.com")
        );
        for bad in [
            "",
            "plan.example.com",
            "ftp://x",
            "https://",
            "https:///x",
            "https://a b",
            "https://x/?q=1",
            "https://x/#f",
            "https://u@x",
            "https://:8080",
            "https://x:abc",
            "https://x:",
            "https://x:1:2",
            "https://x:99999",
            "https://[::1",
            "https://[::1]x",
            "https://x/{a}",
            "https://a]b",
            "https://a[b",
            "http://[zz]",
            "http://[::1]/[x]",
            "https://a'b",
            "https://%zz",
            "https://x:0",
            "https://例え.jp",
            "https://-",
            "https://..",
            "https://a..b",
            "https://-a.b",
            "https://a-.b",
            "https://x/%zz",
            "https://x/%4",
        ] {
            assert_eq!(public_url(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_waiting_card_may_not_start_but_may_make_other_moves() {
        let wf = Workflow::deferrable();
        let wait = Readiness::Wait(vec!["A1".into()]);
        assert_eq!(allowed_next(&wf, "todo", &wait, false, true), ["deferred"]);
        assert_eq!(allowed_next(&wf, "todo", &wait, false, false), ["deferred"]);
        assert_eq!(
            allowed_next(&wf, "todo", &Readiness::Ready, false, true),
            ["doing", "deferred"]
        );
        assert_eq!(
            allowed_next(&wf, "review", &Readiness::Doing, true, true),
            ["doing"]
        );
        assert_eq!(
            allowed_next(&wf, "review", &Readiness::Doing, false, true),
            ["doing", "done"]
        );
        assert!(allowed_next(&wf, "nowhere", &Readiness::Ready, false, true).is_empty());
    }

    /// A custom workflow with session moves from open to done and between done states.
    fn custom() -> Workflow {
        let state = |key: &str, class| StateDef {
            key: key.into(),
            label: key.into(),
            class,
            rules: vec![],
        };
        let move_ = |from: &str, to: &str| TransitionDef {
            from: from.into(),
            to: to.into(),
            by: vec![module::Caller::Session, module::Caller::Owner],
            rules: vec![],
        };
        Workflow::new(WorkflowDef {
            name: "custom".into(),
            states: vec![
                state("todo", StateClass::Open),
                state("doing", StateClass::Active),
                state("done", StateClass::Done),
                state("released", StateClass::Done),
            ],
            initial: "todo".into(),
            transitions: vec![
                move_("todo", "doing"),
                move_("todo", "done"),
                move_("done", "released"),
                move_("done", "todo"),
            ],
        })
        .unwrap()
    }

    #[test]
    fn a_session_gets_only_what_its_claim_rule_allows() {
        let wf = custom();
        let ready = Readiness::Ready;
        assert_eq!(allowed_next(&wf, "todo", &ready, false, true), ["doing"]);
        assert_eq!(
            allowed_next(&wf, "todo", &ready, false, false),
            ["doing", "done"]
        );
        assert!(allowed_next(&wf, "done", &Readiness::Closed, false, true).is_empty());
        assert_eq!(
            allowed_next(&wf, "done", &Readiness::Closed, false, false),
            ["todo", "released"]
        );
    }

    #[test]
    fn a_done_card_linked_to_an_archived_unfinished_card_stays_done() {
        let wf = custom();
        let moves = allowed_next(&wf, "done", &Readiness::Closed, false, false);
        assert_eq!(stay_done(&wf, "done", moves.clone(), true), ["released"]);
        assert_eq!(stay_done(&wf, "done", moves, false), ["todo", "released"]);
        let moves = allowed_next(&wf, "todo", &Readiness::Ready, false, false);
        assert_eq!(stay_done(&wf, "todo", moves, true), ["doing", "done"]);
    }

    #[test]
    fn gates_only_hold_back_a_move_into_the_done_class() {
        let wf = custom();
        assert_eq!(
            allowed_next(&wf, "done", &Readiness::Closed, true, false),
            ["todo", "released"]
        );
        assert_eq!(
            allowed_next(&wf, "todo", &Readiness::Ready, true, false),
            ["doing"]
        );
    }

    #[test]
    fn a_move_only_the_owner_may_make_is_not_offered_to_a_session() {
        let mut def = Workflow::deferrable().to_def();
        let finish = def.transitions.iter_mut().find(|t| t.to == "done").unwrap();
        finish.by = vec![module::Caller::Owner];
        let wf = Workflow::new(def).unwrap();
        let next = |session| allowed_next(&wf, "review", &Readiness::Doing, false, session);
        assert_eq!(next(true), ["doing"]);
        assert_eq!(next(false), ["doing", "done"]);
    }
}
