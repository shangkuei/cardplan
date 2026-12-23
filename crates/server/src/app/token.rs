//! Token operations.

use super::write::App;
use crate::store::{
    AdminStore, Change, Decision, EventRow, Identity, Outcome, ReadPlan, ReadStore, Reject,
    Rejection, Scope, Snapshot, StoreError, TOKEN_KEY, Target, TokenRow, WriteLogic, WriteRequest,
    WriteStore,
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;

/// Every secret starts with this.
pub const PREFIX: &str = "cpt_";

/// Longest lifetime a token can be issued with: ten years.
pub const MAX_TTL_SECONDS: i64 = 10 * 365 * 86_400;

/// Longest actor name, in characters.
pub const MAX_ACTOR_CHARS: usize = 64;

/// SHA-256 of a secret, the only form the store keeps.
pub fn hash(secret: &str) -> Vec<u8> {
    Sha256::digest(secret.as_bytes()).to_vec()
}

/// A new random secret.
fn new_secret() -> Result<String, StoreError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| StoreError::Internal(e.to_string()))?;
    let mut secret = String::with_capacity(PREFIX.len() + 64);
    secret.push_str(PREFIX);
    for b in bytes {
        let _ = write!(secret, "{b:02x}");
    }
    Ok(secret)
}

/// A token and its secret, shown once.
#[derive(Clone, PartialEq, Eq)]
pub struct Issued {
    /// Token id.
    pub id: i64,
    /// The secret.
    pub token: String,
}

impl std::fmt::Debug for Issued {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Issued")
            .field("id", &self.id)
            .field("token", &"<redacted>")
            .finish()
    }
}

/// Whether `c` may appear in an actor name: printable ASCII, a space, or an alphabetic
/// or numeric character of any script (which includes the vowel signs some scripts
/// need). Format, control and separator characters, other marks, and the Hangul fillers
/// that look blank are refused.
fn actor_char(c: char) -> bool {
    c == ' '
        || c.is_ascii_graphic()
        || (c.is_alphanumeric() && !matches!(c, '\u{115f}' | '\u{1160}' | '\u{3164}' | '\u{ffa0}'))
}

/// The actor name, trimmed of spaces, when it is usable.
pub fn actor_name(actor: &str) -> Option<&str> {
    let actor = actor.trim_matches(' ');
    let usable = !actor.is_empty()
        && actor.chars().count() <= MAX_ACTOR_CHARS
        && actor.chars().all(actor_char);
    usable.then_some(actor)
}

/// Creates an owner token directly in the store, without an event. Each call adds one,
/// whatever owner tokens exist, so it also recovers from lost or revoked owner tokens.
pub async fn bootstrap<S: AdminStore>(store: &S, actor: &str) -> Result<Issued, StoreError> {
    let actor = actor_name(actor).ok_or_else(|| {
        StoreError::Internal(format!(
            "the actor must be 1 to {MAX_ACTOR_CHARS} letters, digits, spaces or ASCII symbols"
        ))
    })?;
    let token = new_secret()?;
    let id = store.bootstrap_token(actor, &hash(&token)).await?;
    Ok(Issued { id, token })
}

/// The holder of a usable token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caller {
    /// Token id.
    pub token_id: i64,
    /// Display name recorded on events.
    pub actor: String,
    /// [`Scope::Owner`] or [`Scope::Session`].
    pub scope: Scope,
    /// Bindings of a session token.
    pub targets: Vec<Target>,
}

impl Caller {
    /// The owner as the web pages read for them: every web route is open only to the
    /// owner's Access token. For reads only; it holds no token, so it writes nothing.
    pub(crate) fn web_owner() -> Self {
        Self {
            token_id: 0,
            actor: "web".to_owned(),
            scope: Scope::Owner,
            targets: Vec::new(),
        }
    }

    /// The identity its writes carry.
    pub fn identity(&self, via: &str) -> Identity {
        Identity {
            token_id: Some(self.token_id),
            via: via.to_owned(),
            actor: self.actor.clone(),
        }
    }

    /// As of [`authenticate`]; authenticate each request so revokes and binds apply.
    ///
    /// What it may read in `project`: everything for owners and whole-project bindings,
    /// only the bound plans for a session bound to single plans, `None` when nothing.
    pub fn read_scope(&self, project: &str) -> Option<ReadScope> {
        if self.scope == Scope::Owner {
            return Some(ReadScope::All);
        }
        let mut plans = Vec::new();
        for target in self.targets.iter().filter(|t| t.project == project) {
            match &target.plan {
                None => return Some(ReadScope::All),
                Some(plan) => plans.push(plan.clone()),
            }
        }
        (!plans.is_empty()).then_some(ReadScope::Plans(plans))
    }
}

/// The part of a project a caller may read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadScope {
    /// Every plan.
    All,
    /// Only these plan slugs.
    Plans(Vec<String>),
}

/// The caller holding `secret`, when the token is usable now.
pub async fn authenticate<S: ReadStore>(
    store: &S,
    secret: &str,
) -> Result<Option<Caller>, StoreError> {
    let Some(row) = store.token_by_hash(&hash(secret)).await? else {
        return Ok(None);
    };
    if !row.valid {
        return Ok(None);
    }
    Ok(Some(Caller {
        token_id: row.id,
        actor: row.actor,
        scope: if row.scope == "owner" {
            Scope::Owner
        } else {
            Scope::Session
        },
        targets: row.targets,
    }))
}

/// Every token, for owners.
pub async fn list<S: ReadStore>(
    store: &S,
    caller: &Caller,
) -> Result<Result<Vec<TokenRow>, Rejection>, StoreError> {
    if caller.scope != Scope::Owner {
        return Ok(Err(Rejection::OutOfScope));
    }
    Ok(Ok(store.tokens().await?))
}

/// Issues a token: body `{actor, scope, plans?, ttl_seconds?}`. The secret is added to
/// an applied response only; the receipt, and so a replay, never holds it.
pub async fn issue<S: WriteStore>(
    app: &App<S>,
    request: &WriteRequest,
) -> Result<Outcome, StoreError> {
    let secret = new_secret()?;
    let logic = TokenLogic(Op::Issue {
        hash: hash(&secret),
    });
    let outcome = app.write(request, &logic).await?;
    Ok(match outcome {
        Outcome::Applied {
            status,
            mut response,
            claim_hash,
            events,
        } => {
            if let Some(obj) = response.as_object_mut() {
                obj.insert(TOKEN_KEY.to_owned(), Value::from(secret));
            }
            Outcome::Applied {
                status,
                response,
                claim_hash,
                events,
            }
        }
        other => other,
    })
}

/// Binds token `id` to more projects or plans: body `{plans}`.
pub async fn bind<S: WriteStore>(
    app: &App<S>,
    request: &WriteRequest,
    id: i64,
) -> Result<Outcome, StoreError> {
    app.write(request, &TokenLogic(Op::Bind { id })).await
}

/// Revokes token `id`.
pub async fn revoke<S: WriteStore>(
    app: &App<S>,
    request: &WriteRequest,
    id: i64,
) -> Result<Outcome, StoreError> {
    app.write(request, &TokenLogic(Op::Revoke { id })).await
}

enum Op {
    Issue { hash: Vec<u8> },
    Bind { id: i64 },
    Revoke { id: i64 },
}

struct TokenLogic(Op);

fn invalid(path: &str, reason: &str) -> Reject {
    Reject {
        status: 422,
        code: "field_invalid".into(),
        detail: json!({"path": path, "reason": reason}),
    }
}

fn reject(status: u16, code: &str) -> Reject {
    Reject {
        status,
        code: code.into(),
        detail: json!({}),
    }
}

/// The body as an object holding no keys but `allowed`.
fn body(request: &WriteRequest, allowed: &[&str]) -> Result<Map<String, Value>, Reject> {
    let Ok(Value::Object(m)) = serde_json::from_slice(&request.body) else {
        return Err(invalid("", "expected a JSON object"));
    };
    if let Some(key) = m.keys().find(|k| !allowed.contains(&k.as_str())) {
        let path = format!("/{}", key.replace('~', "~0").replace('/', "~1"));
        return Err(invalid(&path, "unknown field"));
    }
    Ok(m)
}

const ISSUE_FIELDS: &[&str] = &["actor", "scope", "plans", "ttl_seconds"];
const BIND_FIELDS: &[&str] = &["plans"];

/// `project/*` or `project/plan`.
fn parse_target(value: &Value) -> Option<Target> {
    let (project, plan) = value.as_str()?.split_once('/')?;
    if project.is_empty() || plan.is_empty() || plan.contains('/') {
        return None;
    }
    Some(Target {
        project: project.to_owned(),
        plan: (plan != "*").then(|| plan.to_owned()),
    })
}

/// The `plans` list, which must not be empty when `required`.
fn targets(body: &Map<String, Value>, required: bool) -> Result<Vec<Target>, Reject> {
    let list = match body.get("plans") {
        None | Some(Value::Null) => &Vec::new(),
        Some(Value::Array(list)) => list,
        Some(_) => return Err(invalid("/plans", "expected a list")),
    };
    if required && list.is_empty() {
        return Err(invalid(
            "/plans",
            "a session token needs at least one binding",
        ));
    }
    list.iter()
        .enumerate()
        .map(|(i, v)| {
            parse_target(v).ok_or_else(|| {
                invalid(&format!("/plans/{i}"), "expected project/* or project/plan")
            })
        })
        .collect()
}

/// The resolved ids of the requested targets, in their order.
fn resolve(snapshot: &Snapshot, asked: &[Target]) -> Result<Vec<(i64, Option<i64>)>, Reject> {
    asked
        .iter()
        .enumerate()
        .map(|(i, target)| {
            let found = snapshot.targets.iter().find(|r| &r.target == target);
            match found {
                Some(r) => match (r.project_id, &target.plan, r.plan_id) {
                    (Some(project), None, _) => Ok((project, None)),
                    (Some(project), Some(_), Some(plan)) => Ok((project, Some(plan))),
                    _ => Err(invalid(&format!("/plans/{i}"), "no such project or plan")),
                },
                None => Err(invalid(&format!("/plans/{i}"), "no such project or plan")),
            }
        })
        .collect()
}

fn names(targets: &[Target]) -> Value {
    targets.iter().map(|t| Value::from(t.to_string())).collect()
}

fn event(payload: Value) -> Change {
    Change::Event(EventRow {
        kind: "token".into(),
        payload: Some(payload),
        ..EventRow::default()
    })
}

fn binds(token: i64, ids: &[(i64, Option<i64>)]) -> impl Iterator<Item = Change> + '_ {
    ids.iter()
        .map(move |&(project_id, plan_id)| Change::BindToken {
            token,
            project_id,
            plan_id,
        })
}

struct IssueBody {
    actor: String,
    scope: &'static str,
    targets: Vec<Target>,
    ttl: Option<i64>,
}

fn issue_body(request: &WriteRequest) -> Result<IssueBody, Reject> {
    let body = body(request, ISSUE_FIELDS)?;
    let actor = body
        .get("actor")
        .and_then(Value::as_str)
        .and_then(actor_name)
        .ok_or_else(|| invalid("/actor", "expected a name"))?;
    let scope = match body.get("scope").and_then(Value::as_str) {
        Some("owner") => "owner",
        Some("session") => "session",
        _ => return Err(invalid("/scope", "expected owner or session")),
    };
    let targets = targets(&body, scope == "session")?;
    if scope == "owner" && !targets.is_empty() {
        return Err(invalid("/plans", "an owner token has no bindings"));
    }
    let ttl = match body.get("ttl_seconds") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_i64()
                .filter(|s| (1..=MAX_TTL_SECONDS).contains(s))
                .ok_or_else(|| {
                    invalid("/ttl_seconds", "expected whole seconds, at most ten years")
                })?,
        ),
    };
    Ok(IssueBody {
        actor: actor.to_owned(),
        scope,
        targets,
        ttl,
    })
}

impl WriteLogic for TokenLogic {
    fn plan_reads(&self, _: &crate::store::Base, request: &WriteRequest) -> ReadPlan {
        match &self.0 {
            Op::Issue { .. } => ReadPlan {
                targets: issue_body(request).map(|b| b.targets).unwrap_or_default(),
                next_token_id: true,
                ..ReadPlan::default()
            },
            Op::Bind { id } => ReadPlan {
                tokens: vec![*id],
                targets: body(request, BIND_FIELDS)
                    .and_then(|b| targets(&b, true))
                    .unwrap_or_default(),
                ..ReadPlan::default()
            },
            Op::Revoke { id } => ReadPlan {
                tokens: vec![*id],
                ..ReadPlan::default()
            },
        }
    }

    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        let auth = &snapshot.base.auth;
        if auth.scope == Scope::Session {
            return Err(reject(403, "out_of_scope"));
        }
        let decision = |changes, status, response| Decision {
            changes,
            status,
            response,
            claim_hash: None,
        };
        match &self.0 {
            Op::Issue { hash } => {
                let b = issue_body(request)?;
                let ids = resolve(snapshot, &b.targets)?;
                let id = snapshot
                    .next_token_id
                    .ok_or_else(|| reject(500, "internal"))?;
                let expires_at = match b.ttl {
                    Some(ttl) => {
                        Some(add_seconds(&auth.now, ttl).ok_or_else(|| reject(500, "internal"))?)
                    }
                    None => None,
                };
                let plans = names(&b.targets);
                let mut changes = vec![Change::InsertToken {
                    id,
                    actor: b.actor.clone(),
                    hash: hash.clone().into(),
                    scope: b.scope.to_owned(),
                    expires_at: expires_at.clone(),
                }];
                changes.extend(binds(id, &ids));
                changes.push(event(json!({
                    "op": "issue", "token_id": id, "actor": b.actor, "scope": b.scope,
                    "plans": plans, "expires_at": expires_at,
                })));
                let response = json!({
                    "id": id, "actor": b.actor, "scope": b.scope, "plans": plans,
                    "expires_at": expires_at,
                });
                Ok(decision(changes, 201, response))
            }
            Op::Bind { id } => {
                let asked = targets(&body(request, BIND_FIELDS)?, true)?;
                let token = snapshot
                    .tokens
                    .iter()
                    .find(|t| t.id == *id)
                    .ok_or_else(|| reject(404, "not_found"))?;
                if token.revoked_at.is_some() || token.expired {
                    return Err(reject(404, "not_found"));
                }
                if token.scope != "session" {
                    return Err(invalid("/plans", "an owner token has no bindings"));
                }
                let ids = resolve(snapshot, &asked)?;
                let plans = names(&asked);
                let mut changes: Vec<Change> = binds(*id, &ids).collect();
                changes.push(event(json!({"op": "bind", "token_id": id, "plans": plans})));
                Ok(decision(changes, 200, json!({"id": id, "plans": plans})))
            }
            Op::Revoke { id } => {
                if !request.body.is_empty() {
                    body(request, &[])?;
                }
                let token = snapshot
                    .tokens
                    .iter()
                    .find(|t| t.id == *id)
                    .ok_or_else(|| reject(404, "not_found"))?;
                if let Some(at) = &token.revoked_at {
                    return Ok(decision(vec![], 200, json!({"id": id, "revoked_at": at})));
                }
                let changes = vec![
                    Change::RevokeToken { id: *id },
                    event(json!({"op": "revoke", "token_id": id})),
                ];
                Ok(decision(
                    changes,
                    200,
                    json!({"id": id, "revoked_at": auth.now}),
                ))
            }
        }
    }
}

/// `from` (UTC with milliseconds, as the store writes times) plus `seconds`.
pub fn add_seconds(from: &str, seconds: i64) -> Option<String> {
    let b = from.as_bytes();
    if b.len() != 24 || [4, 7, 10, 13, 16, 19, 23].map(|i| b[i]) != *b"--T::.Z" {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let s = from.get(r)?;
        s.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| s.parse().ok())?
    };
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, s, ms) = (num(11..13)?, num(14..16)?, num(17..19)?, num(20..23)?);
    if !(1..=12).contains(&mo) || d < 1 || d > days_in_month(y, mo) || h > 23 || mi > 59 || s > 59 {
        return None;
    }
    let total =
        (days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + s).checked_add(seconds)?;
    let (days, rem) = (total.div_euclid(86_400), total.rem_euclid(86_400));
    let (y, mo, d) = civil_from_days(days);
    if !(0..=9999).contains(&y) {
        return None;
    }
    Some(format!(
        "{y:04}-{mo:02}-{d:02}T{:02}:{:02}:{:02}.{ms:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    ))
}

fn is_leap(y: i64) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        2 if is_leap(y) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 (proleptic Gregorian).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        if m <= 2 {
            yoe + era * 400 + 1
        } else {
            yoe + era * 400
        },
        m,
        d,
    )
}
