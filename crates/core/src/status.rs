//! Status and note writes: what a write must read, and what it changes.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use crate::card::Card;
use crate::error::{Error, FieldError, FieldReason};
use crate::module::{
    CardChange, CardHead, Effect, HookError, InboxKind, IndexRow, LinkEnd, LinkGraph, LinkKind,
    LinkedCard, Operation, PlanSettings, ReadSpec, Registry, Reject, Snapshot, Source, TypeConfig,
    builtin_schema, gates_open, links_of,
};
use crate::readiness::{CardStatus, LinkTarget, check_ready, readiness};
use crate::schema::DataSchema;
use crate::workflow::{Actor, Move, StateClass, TransitionError, Workflow};

/// The `ifVersion` key of a status write.
const WORKFLOW_KEY: &str = "workflow";
/// Marks the readiness and gate refusals this module makes, apart from any
/// module's refusal with the same code.
const READINESS: &str = "core:readiness";

/// Who sends the write. Web writes act as the owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    Owner,
    Session,
}

/// The authorization the caller resolved for this write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Auth {
    pub caller: Caller,
    /// `false` for a revoked, expired or unknown token.
    pub token_valid: bool,
    /// Whether the token reaches the route's project.
    pub project_in_scope: bool,
    /// For a session bound to single plans, those plan ids; `None` when it
    /// reaches the whole project, and for the owner.
    pub plans: Option<Vec<i64>>,
}

/// The claim values the caller derives from its secret, since the core
/// neither hashes nor draws random values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimKeys {
    /// The hash of the request's `claimId`, when it carries one.
    pub presented: Option<String>,
    /// The claim id this write issues if it claims the card.
    pub issue_id: String,
    /// The hash of `issue_id`, stored on the card and in the receipt.
    pub issue_hash: String,
}

/// A status or note write as the client sent it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusRequest {
    /// The target state; `None` writes in place (note, PR, inbox items).
    pub to: Option<String>,
    /// The new note; `None` keeps it and `""` clears it.
    pub note: Option<String>,
    /// `None` keeps the PR, `Some(None)` clears it.
    pub pr: Option<Option<i64>>,
    pub todo: Vec<String>,
    pub ask: Vec<String>,
    pub if_version: BTreeMap<String, u64>,
    /// The owner's `--force`.
    pub force: bool,
    /// The owner's `--ignore-gates`.
    pub ignore_gates: bool,
}

/// What the write reads besides the card.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatusReads {
    /// The extra reads the modules ask for.
    pub specs: Vec<ReadSpec>,
    /// The cards to load into [`LinkGraph::ends`]: the targets of the card's
    /// links, sorted and without repeats. When `specs` holds
    /// [`ReadSpec::LinkSources`], the sources of the incoming edges join them.
    pub cards: Vec<i64>,
}

/// Everything [`decide`] looks at.
#[derive(Debug, Clone, Copy)]
pub struct StatusInput<'a> {
    pub auth: &'a Auth,
    /// The card as stored, or `None` when the route's code names no card.
    pub card: Option<&'a Card>,
    /// The workflow of the card's plan.
    pub workflow: &'a Workflow,
    /// The effective type settings of the card's plan.
    pub types: &'a TypeConfig,
    /// The link reads [`plan_reads`] asked for.
    pub links: &'a LinkGraph,
    /// Present when [`plan_reads`] asked for [`ReadSpec::PlanSettings`].
    pub plan: Option<&'a PlanSettings>,
    /// The merged data schemas the card's type applies, for validation and
    /// the card's full set of index rows.
    pub data: &'a [&'a DataSchema],
    pub claims: &'a ClaimKeys,
    /// The server time of the write, UTC with milliseconds.
    pub now: &'a str,
}

/// What an accepted write records on its event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusEvent {
    pub from_state: String,
    pub to_state: String,
    pub note: Option<String>,
    pub pr: Option<i64>,
    pub force: bool,
    pub ignore_gates: bool,
    /// The finish links `ignore_gates` let through.
    pub skipped_gates: Vec<LinkedCard>,
}

/// An accepted write.
#[derive(Debug, Clone, PartialEq)]
pub struct StatusDecision {
    /// The card to commit.
    pub card: Card,
    /// Decisions to record or reopen, then inbox items in request order
    /// (each `todo`, then each `ask`).
    pub effects: Vec<Effect>,
    pub index_rows: Vec<IndexRow>,
    /// The version keys this write bumped, with their new versions.
    pub versions: BTreeMap<String, u64>,
    /// The claim id issued to the caller, when the write claimed the card.
    pub claim_id: Option<String>,
    /// The hash of `claim_id`, for the receipt.
    pub claim_hash: Option<String>,
    /// `None` when the write changes nothing: only the receipt is stored.
    pub event: Option<StatusEvent>,
}

/// A refused write.
#[derive(Debug, Clone, PartialEq)]
pub enum StatusError {
    TokenInvalid,
    OutOfScope,
    NotFound,
    /// The card itself is archived. A link to an archived card that the
    /// write may not keep arrives as [`StatusError::Rejected`] with the
    /// same code and the cards it names.
    CardArchived,
    CardMerged,
    AlreadyClaimed,
    BadTransition {
        from: String,
        to: String,
    },
    /// `field_invalid` or an `ifVersion` refusal.
    Invalid(Error),
    /// The card waits on these start links, or is not in the open class.
    NotReady {
        cards: Vec<LinkedCard>,
    },
    GateOpen {
        cards: Vec<LinkedCard>,
    },
    /// Refused by a module, such as `pr_required` or `decision_empty`.
    Rejected(Reject),
    /// The input or a module broke a rule of the write path (500).
    Bug(String),
}

impl StatusError {
    /// The API error code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::TokenInvalid => "token_invalid",
            Self::OutOfScope => "out_of_scope",
            Self::NotFound => "not_found",
            Self::CardArchived => "card_archived",
            Self::CardMerged => "card_merged",
            Self::AlreadyClaimed => "already_claimed",
            Self::BadTransition { .. } => "bad_transition",
            Self::Invalid(e) => e.code(),
            Self::NotReady { .. } => "not_ready",
            Self::GateOpen { .. } => "gate_open",
            Self::Rejected(r) => r.code,
            Self::Bug(_) => "internal",
        }
    }

    /// The HTTP status that goes with [`StatusError::code`].
    pub fn status(&self) -> u16 {
        match self {
            Self::TokenInvalid => 401,
            Self::OutOfScope => 403,
            Self::NotFound => 404,
            Self::AlreadyClaimed => 409,
            Self::Invalid(e) => e.status(),
            Self::Rejected(r) if r.code == "conflict" => 409,
            Self::Bug(_) => 500,
            _ => 422,
        }
    }
}

/// What the store must load for this write, given the stored card.
pub fn plan_reads(
    registry: &Registry,
    card: Option<&Card>,
    request: &StatusRequest,
) -> StatusReads {
    let Some(card) = card else {
        return StatusReads::default();
    };
    let cards: BTreeSet<i64> = links_of(card).iter().map(|l| l.to).collect();
    StatusReads {
        specs: registry.reads(Operation::Status, &candidate(card, request)),
        cards: cards.into_iter().collect(),
    }
}

/// Decides a status or note write. The checks run in a fixed order and the
/// first one that fails is returned: token, scope, card exists, archived,
/// merged, claim, `ifVersion`, transition, the request's field values,
/// module checks, readiness, gates, then the modules' `on_change` (decision
/// content) and validation. A snapshot that lacks a read [`plan_reads`]
/// asked for is a [`StatusError::Bug`].
pub fn decide(
    registry: &Registry,
    input: &StatusInput<'_>,
    request: &StatusRequest,
) -> Result<StatusDecision, StatusError> {
    let auth = input.auth;
    let session = auth.caller == Caller::Session;
    if !auth.token_valid {
        return Err(StatusError::TokenInvalid);
    }
    if !auth.project_in_scope || (session && (request.force || request.ignore_gates)) {
        return Err(StatusError::OutOfScope);
    }
    if session && let Some(plans) = &auth.plans {
        let plan = input.card.and_then(plan_of);
        if !plan.is_some_and(|p| plans.contains(&p)) {
            return Err(StatusError::OutOfScope);
        }
    }
    let card = input.card.ok_or(StatusError::NotFound)?;
    if marked(card, "archived_at") {
        return Err(StatusError::CardArchived);
    }
    if marked(card, "merged_into") {
        return Err(StatusError::CardMerged);
    }

    let workflow = input.workflow;
    let old = CardHead::of(card);
    let from = old.state.clone().unwrap_or_default();
    let target = request.to.clone().unwrap_or_else(|| from.clone());
    let from_class = workflow.class_of(&from);
    let to_class = workflow.class_of(&target);

    if from_class.is_none() {
        return Err(StatusError::Bug(format!(
            "stored state {from:?} is not in the workflow"
        )));
    }
    if session {
        check_claim(card, input.claims, &from, &target, from_class, to_class)?;
    }

    let applied: Vec<&str> = old
        .type_name
        .as_deref()
        .and_then(|t| input.types.get(t))
        .map(|d| d.schemas.iter().map(String::as_str).collect())
        .unwrap_or_default();
    card.check_if_version(
        &applied,
        &BTreeSet::from([WORKFLOW_KEY.to_owned()]),
        &request.if_version,
    )
    .map_err(StatusError::Invalid)?;

    if request.to.is_some() && to_class.is_none() {
        return Err(StatusError::Invalid(Error::FieldInvalid(vec![
            FieldError {
                path: "/to".into(),
                reason: FieldReason::NotInEnum,
            },
        ])));
    }
    let force = request.force;
    let actor = match (force, session) {
        (true, _) => Actor::OwnerForce,
        (false, true) => Actor::Session,
        (false, false) => Actor::Owner,
    };
    let mv = workflow
        .check_transition(&from, &target, actor)
        .map_err(|e| match e {
            TransitionError::BadTransition { from, to } => StatusError::BadTransition { from, to },
            other => StatusError::Bug(format!("stored state: {other}")),
        })?;

    let mut draft = card.clone();
    let claim = write_workflow(&mut draft, request, input, mv, force, from_class, to_class)?;

    let links = links_of(card);
    let ends = &input.links.ends;
    if let Some(l) = links.iter().find(|l| !ends.iter().any(|e| e.id == l.to)) {
        return Err(StatusError::Bug(format!(
            "the snapshot lacks link target {}",
            l.to
        )));
    }
    let open_gates = if mv.enters(StateClass::Done) {
        gates_open(&links, ends)
    } else {
        vec![]
    };

    for spec in registry.reads(Operation::Status, &CardHead::of(&draft)) {
        let present = match spec {
            ReadSpec::PlanSettings => input.plan.is_some(),
            // The snapshot has no place for these yet.
            ReadSpec::PlanDecisions => false,
            _ => true,
        };
        if !present {
            return Err(StatusError::Bug(format!(
                "the snapshot lacks the {spec:?} read a module asked for"
            )));
        }
    }
    let change = CardChange {
        op: Operation::Status,
        source: Source::Normal,
        force,
        pr_in_request: request.pr.is_some(),
        old: old.clone(),
        new: CardHead::of(&draft),
    };
    let snap = Snapshot {
        card,
        workflow,
        types: input.types,
        plan: input.plan,
        links: Some(input.links),
    };
    let readiness_and_gates = || {
        let start: Vec<(&LinkEnd, LinkTarget)> = links
            .iter()
            .filter(|l| l.kind == LinkKind::Start)
            .filter_map(|l| ends.iter().find(|e| e.id == l.to))
            .map(|e| (e, target_of(e)))
            .collect();
        let targets: Vec<LinkTarget> = start.iter().map(|(_, t)| t.clone()).collect();
        let status = CardStatus {
            class: from_class.unwrap_or(StateClass::Open),
            merged: false,
        };
        if check_ready(mv, &readiness(status, &targets), actor).is_err() {
            let cards = start
                .iter()
                .filter(|(_, t)| !t.is_closed())
                .map(|(e, _)| linked(e, LinkKind::Start))
                .collect();
            return Err(Reject::new(READINESS, "not_ready").with_cards(cards));
        }
        if !request.ignore_gates && !open_gates.is_empty() {
            return Err(Reject::new(READINESS, "gate_open").with_cards(open_gates.clone()));
        }
        Ok(())
    };
    let decided = registry
        .run(&snap, &change, draft, input.data, readiness_and_gates)
        .map_err(|e| match e {
            HookError::Reject(r) => match r.code {
                "not_ready" if r.module == READINESS => StatusError::NotReady { cards: r.cards },
                "gate_open" if r.module == READINESS => StatusError::GateOpen { cards: r.cards },
                _ => StatusError::Rejected(r),
            },
            HookError::Invalid(e) => StatusError::Invalid(e),
            HookError::Bug(s) => StatusError::Bug(s),
        })?;

    let mut effects = decided.effects;
    let inbox = request
        .todo
        .iter()
        .map(|t| (InboxKind::Todo, t))
        .chain(request.ask.iter().map(|a| (InboxKind::Ask, a)));
    for (kind, text) in inbox {
        effects.push(Effect::AddInbox {
            kind,
            text: text.clone(),
        });
    }

    let before = card.versions();
    let versions: BTreeMap<String, u64> = decided
        .card
        .versions()
        .into_iter()
        .filter(|(k, v)| before.get(k) != Some(v))
        .collect();
    let changed = decided.card != *card || !effects.is_empty();
    let event = changed.then(|| {
        let head = CardHead::of(&decided.card);
        StatusEvent {
            from_state: from.clone(),
            to_state: target.clone(),
            note: head.note,
            pr: head.pr,
            force,
            ignore_gates: request.ignore_gates,
            skipped_gates: if request.ignore_gates {
                open_gates.clone()
            } else {
                vec![]
            },
        }
    });
    Ok(StatusDecision {
        card: decided.card,
        effects,
        index_rows: decided.index_rows,
        versions,
        claim_id: claim.then(|| input.claims.issue_id.clone()),
        claim_hash: claim.then(|| input.claims.issue_hash.clone()),
        event,
    })
}

/// A card's status as a status-only import writes it: the source's state and note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedStatus {
    pub to: String,
    pub note: String,
}

/// Decides a status-only import of one card: writes the source's state and note as
/// they are, with no claim, and checks no transition, readiness, gate or PR rule. The
/// card must exist and not be archived (a merged card takes its source status too),
/// and the state must be in the workflow;
/// the modules' `on_change` still runs, so a decision card entering done needs a note
/// (`decision_empty`) and records its decision.
pub fn import(
    registry: &Registry,
    input: &StatusInput<'_>,
    status: &ImportedStatus,
) -> Result<StatusDecision, StatusError> {
    let card = input.card.ok_or(StatusError::NotFound)?;
    if marked(card, "archived_at") {
        return Err(StatusError::CardArchived);
    }
    let old = CardHead::of(card);
    let from = old.state.clone().unwrap_or_default();
    if input.workflow.class_of(&from).is_none() {
        return Err(StatusError::Bug(format!(
            "stored state {from:?} is not in the workflow"
        )));
    }
    if input.workflow.class_of(&status.to).is_none() {
        return Err(StatusError::Invalid(Error::FieldInvalid(vec![
            FieldError {
                path: "/to".into(),
                reason: FieldReason::NotInEnum,
            },
        ])));
    }
    let mut draft = card.clone();
    // An empty source note writes none: the merge write keeps the stored note. The
    // server imports only into clean cards, which hold none.
    let mut value = serde_json::json!({
        "state": status.to,
        "claim_hash": null,
        "claimed_at": null,
    });
    if !status.note.is_empty() {
        value["note"] = Value::from(status.note.as_str());
    }
    builtin_schema(WORKFLOW_KEY)
        .expect("workflow is a built-in schema")
        .write(&mut draft, &value, true)
        .map_err(|e| StatusError::Invalid(request_paths(e)))?;

    for spec in registry.reads(Operation::Status, &CardHead::of(&draft)) {
        let present = match spec {
            ReadSpec::PlanSettings => input.plan.is_some(),
            ReadSpec::PlanDecisions => false,
            _ => true,
        };
        if !present {
            return Err(StatusError::Bug(format!(
                "the snapshot lacks the {spec:?} read a module asked for"
            )));
        }
    }
    let change = CardChange {
        op: Operation::Status,
        source: Source::Import,
        force: false,
        pr_in_request: false,
        old,
        new: CardHead::of(&draft),
    };
    let snap = Snapshot {
        card,
        workflow: input.workflow,
        types: input.types,
        plan: input.plan,
        links: Some(input.links),
    };
    let decided = registry
        .run(&snap, &change, draft, input.data, || Ok(()))
        .map_err(|e| match e {
            HookError::Reject(r) => StatusError::Rejected(r),
            HookError::Invalid(e) => StatusError::Invalid(e),
            HookError::Bug(s) => StatusError::Bug(s),
        })?;
    let before = card.versions();
    let versions: BTreeMap<String, u64> = decided
        .card
        .versions()
        .into_iter()
        .filter(|(k, v)| before.get(k) != Some(v))
        .collect();
    let changed = decided.card != *card || !decided.effects.is_empty();
    let event = changed.then(|| {
        let head = CardHead::of(&decided.card);
        StatusEvent {
            from_state: from,
            to_state: status.to.clone(),
            note: head.note,
            pr: head.pr,
            force: false,
            ignore_gates: false,
            skipped_gates: vec![],
        }
    });
    Ok(StatusDecision {
        card: decided.card,
        effects: decided.effects,
        index_rows: decided.index_rows,
        versions,
        claim_id: None,
        claim_hash: None,
        event,
    })
}

/// A session writes to an active card only with its claim, and to any other
/// card only to claim it or to move it between the open and parked classes.
fn check_claim(
    card: &Card,
    claims: &ClaimKeys,
    from: &str,
    target: &str,
    from_class: Option<StateClass>,
    to_class: Option<StateClass>,
) -> Result<(), StatusError> {
    use StateClass::{Active, Open, Parked};
    if from_class == Some(Active) {
        let held = card
            .live(WORKFLOW_KEY)
            .and_then(|w| w.get("claim_hash"))
            .and_then(Value::as_str);
        return match (held, claims.presented.as_deref()) {
            (Some(held), Some(presented)) if held == presented => Ok(()),
            _ => Err(StatusError::AlreadyClaimed),
        };
    }
    let allowed = from != target
        && match (from_class, to_class) {
            // An unknown target is refused by the transition check.
            (_, None) | (_, Some(Active)) => true,
            (Some(Open), Some(Parked)) | (Some(Parked), Some(Open)) => true,
            _ => false,
        };
    if allowed {
        Ok(())
    } else {
        Err(StatusError::BadTransition {
            from: from.to_owned(),
            to: target.to_owned(),
        })
    }
}

/// Writes the request into the draft's workflow, with the claim changes the
/// move causes. Returns whether the write issued a claim.
fn write_workflow(
    draft: &mut Card,
    request: &StatusRequest,
    input: &StatusInput<'_>,
    mv: Move,
    force: bool,
    from_class: Option<StateClass>,
    to_class: Option<StateClass>,
) -> Result<bool, StatusError> {
    let mut value = Map::new();
    if let Some(to) = &request.to {
        value.insert("state".into(), Value::from(to.as_str()));
    }
    if let Some(note) = &request.note {
        value.insert("note".into(), Value::from(note.as_str()));
    }
    if let Some(pr) = request.pr {
        value.insert("pr".into(), pr.map_or(Value::Null, Value::from));
    }
    let active = |c: Option<StateClass>| c == Some(StateClass::Active);
    let takeover = force && active(from_class) && active(to_class);
    let issue = mv.enters(StateClass::Active) || takeover;
    let leaves = active(from_class) && !active(to_class);
    if issue {
        value.insert(
            "claim_hash".into(),
            Value::from(input.claims.issue_hash.as_str()),
        );
        value.insert("claimed_at".into(), Value::from(input.now));
    } else if leaves {
        value.insert("claim_hash".into(), Value::Null);
        value.insert("claimed_at".into(), Value::Null);
    }
    builtin_schema(WORKFLOW_KEY)
        .expect("workflow is a built-in schema")
        .write(draft, &Value::Object(value), true)
        .map_err(|e| StatusError::Invalid(request_paths(e)))?;
    Ok(issue)
}

/// Names refused workflow fields by their request keys (`/note`, `/pr`).
fn request_paths(error: Error) -> Error {
    match error {
        Error::FieldInvalid(errors) => Error::FieldInvalid(
            errors
                .into_iter()
                .map(|mut e| {
                    if let Some(key) = e.path.strip_prefix("/fields/workflow/") {
                        let key = if key == "state" { "to" } else { key };
                        e.path = format!("/{key}");
                    }
                    e
                })
                .collect(),
        ),
        other => other,
    }
}

/// The head after the request is applied, before any check.
fn candidate(card: &Card, request: &StatusRequest) -> CardHead {
    let mut head = CardHead::of(card);
    if let Some(to) = &request.to {
        head.state = Some(to.clone());
    }
    if let Some(note) = &request.note {
        head.note = Some(note.clone());
    }
    if let Some(pr) = request.pr {
        head.pr = pr;
    }
    head
}

fn plan_of(card: &Card) -> Option<i64> {
    card.live("plan")?.get("plan_id")?.as_i64()
}

fn marked(card: &Card, field: &str) -> bool {
    card.live("lifecycle")
        .and_then(|v| v.get(field))
        .is_some_and(|v| !v.is_null())
}

fn target_of(end: &LinkEnd) -> LinkTarget {
    LinkTarget {
        // Only the class and marks matter here; codes are the API layer's.
        code: String::new(),
        class: end.class,
        merged: end.merged,
        valid_decision: end.valid_decision,
    }
}

fn linked(end: &LinkEnd, kind: LinkKind) -> LinkedCard {
    LinkedCard {
        card: end.id,
        state: end.state.clone(),
        kind,
    }
}
