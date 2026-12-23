//! SQLite write path.

use super::index::index_rows;
use super::sqlite::{
    Tokens, db, groups, head, plan_decisions, plan_detail, plan_findings, plan_milestones,
    reachable, token_rows, write_index,
};
use super::{
    Auth, Base, CardHead, CardRef, Change, Constraint, DEFAULT, Decision, Edge, IMPORT_VIA,
    Identity, InboxItem, NumberItem, Outcome, PlacedCard, PlacedCards, PlanUse, PlanWorkflowRows,
    Receipt, RefStart, Rejection, Resolved, SchemaRow, Scope, Snapshot, SqliteStore, StateRow,
    StoreError, TransitionRow, WorkflowNames, WorkflowRows, WriteLogic, WriteRequest, WriteStore,
};
use serde_json::{Map, Value};
use sqlx::sqlite::SqliteRow;
use sqlx::{Connection, Row, SqliteConnection};
use std::collections::{BTreeMap, HashSet};

/// Cards reindexed per statement: their fields are held in memory together.
const REINDEX_BATCH: usize = 500;

/// Failure classes inside a write, before they become outcomes or store errors.
#[derive(Debug)]
enum Failure {
    Conflict(Constraint),
    Store(StoreError),
}

impl From<sqlx::Error> for Failure {
    fn from(e: sqlx::Error) -> Self {
        if let sqlx::Error::Database(d) = &e
            && let Some(c) = constraint_of(d.message())
        {
            return Self::Conflict(c);
        }
        Self::Store(db(e))
    }
}

impl From<StoreError> for Failure {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}

fn internal(message: impl Into<String>) -> Failure {
    Failure::Store(StoreError::Internal(message.into()))
}

/// Maps a SQLite unique-violation message to the named constraint. Unknown keys give
/// `None`, which the caller answers with 500.
pub fn constraint_of(message: &str) -> Option<Constraint> {
    let key = message.strip_prefix("UNIQUE constraint failed: ")?;
    Some(match key {
        "project.slug" => Constraint::ProjectSlugTaken,
        "plan.project_id, plan.slug" => Constraint::PlanSlugTaken,
        "card.project_id, card.code" => Constraint::CardCodeTaken,
        "card_group.dimension, card_group.key" => Constraint::GroupKeyTaken,
        "workflow.name" => Constraint::WorkflowNameTaken,
        "milestone.plan_id, milestone.code" => Constraint::MilestoneCodeTaken,
        "decision.plan_id, decision.ord" => Constraint::DecisionOrdTaken,
        "finding.plan_id, finding.ord" => Constraint::FindingOrdTaken,
        "reservation.namespace, reservation.value_key" => Constraint::ReservationTaken,
        "token_scope.token_id, token_scope.project_id"
        | "token_scope.token_id, token_scope.plan_id" => Constraint::TokenScopeTaken,
        "milestone_dep.milestone_id, milestone_dep.card_id" => Constraint::MilestoneDepExists,
        "index 'schema_def_name'" => Constraint::SchemaNameTaken,
        _ => return None,
    })
}

impl WriteStore for SqliteStore {
    async fn execute(
        &self,
        request: &WriteRequest,
        logic: &dyn WriteLogic,
    ) -> Result<Outcome, StoreError> {
        answered(run(self, request, logic, false).await)
    }

    async fn check(
        &self,
        request: &WriteRequest,
        logic: &dyn WriteLogic,
    ) -> Result<Outcome, StoreError> {
        answered(run(self, request, logic, true).await)
    }
}

fn answered(run: Result<Outcome, Failure>) -> Result<Outcome, StoreError> {
    match run {
        Ok(outcome) => Ok(outcome),
        Err(Failure::Conflict(c)) => Ok(Outcome::Rejected(Rejection::Conflict(c))),
        Err(Failure::Store(e)) => Err(e),
    }
}

/// One write in one `BEGIN IMMEDIATE` transaction, in the store's write turn. A `check`
/// skips the receipt and rolls back after writing, so unique keys answer as they would.
async fn run(
    store: &SqliteStore,
    request: &WriteRequest,
    logic: &dyn WriteLogic,
    check: bool,
) -> Result<Outcome, Failure> {
    let mut slot = store.write_slot().await?;
    let (outcome, clean) = transaction(&mut slot.conn, request, logic, check).await;
    store.end_write(slot, clean).await;
    outcome
}

/// Commits an applied write and rolls back anything else (and a check), waiting for either
/// to finish so that SQLite's lock is free before the turn passes on. Also says whether
/// the transaction ended cleanly: after a failed commit or rollback the connection is
/// closed.
async fn transaction(
    conn: &mut SqliteConnection,
    request: &WriteRequest,
    logic: &dyn WriteLogic,
    check: bool,
) -> (Result<Outcome, Failure>, bool) {
    let mut tx = match conn.begin_with("BEGIN IMMEDIATE").await {
        Ok(tx) => tx,
        // No transaction opened, so the connection is clean.
        Err(e) => return (Err(e.into()), true),
    };
    let outcome = decide(&mut tx, request, logic, check).await;
    match outcome {
        Ok(Outcome::Applied {
            status, response, ..
        }) if check => match tx.rollback().await {
            Ok(()) => (
                Ok(Outcome::Applied {
                    status,
                    response,
                    claim_hash: None,
                    events: Vec::new(),
                }),
                true,
            ),
            Err(e) => (Err(e.into()), false),
        },
        Ok(Outcome::Applied { .. }) => match tx.commit().await {
            Ok(()) => (outcome, true),
            Err(e) => (Err(e.into()), false),
        },
        // A rejection or a replay stands even if its rollback fails.
        _ => {
            let clean = tx.rollback().await.is_ok();
            (outcome, clean)
        }
    }
}

/// Authorizes, looks up the receipt (unless a check), reads, decides and writes, without
/// ending the transaction.
async fn decide(
    tx: &mut SqliteConnection,
    request: &WriteRequest,
    logic: &dyn WriteLogic,
    check: bool,
) -> Result<Outcome, Failure> {
    let (auth, card_id, route_plan, inbox, reservation) = match authorize(tx, request).await? {
        Ok(found) => found,
        Err(rejection) => return Ok(Outcome::Rejected(rejection)),
    };
    if !check
        && let Some(row) = q!("receipt")
            .bind(&request.write_id)
            .fetch_optional(&mut *tx)
            .await?
    {
        return replay(&row, request);
    }
    let card = match card_id {
        Some(id) => Some(
            card_head(tx, id)
                .await?
                .ok_or_else(|| internal(format!("card {id} not readable")))?,
        ),
        None => None,
    };
    // The plan the write is about: the route card's, the one the route names, or the
    // plan of the card of the route's inbox item or reserved number.
    let home_plan = card
        .as_ref()
        .map(|c| c.plan_id)
        .or(route_plan)
        .or(inbox.as_ref().map(|i| i.plan_id))
        .or(reservation.as_ref().map(|r| r.plan_id));
    let plan_archived = match home_plan {
        Some(id) => q!("plan_archived")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?
            .try_get(0)?,
        None => false,
    };
    let base_schemas = match auth.project_id {
        Some(project) => schemas(tx, project, home_plan).await?,
        None => Vec::new(),
    };
    let base = Base {
        auth,
        card,
        plan: route_plan,
        plan_archived,
        schemas: base_schemas,
        inbox,
        reservation,
    };
    let mut plan = logic.plan_reads(&base, request);
    for ids in [
        &mut plan.cards,
        &mut plan.reachable_from,
        &mut plan.incoming,
        &mut plan.plans,
        &mut plan.tokens,
    ] {
        ids.sort_unstable();
        ids.dedup();
    }
    let project = base.auth.project_id;
    let mut cards = Vec::with_capacity(plan.cards.len());
    for id in &plan.cards {
        if let Some(card) = card_head(tx, *id).await?
            && Some(card.project_id) == project
        {
            cards.push(card);
        }
    }
    plan.codes.sort_unstable();
    plan.codes.dedup();
    if let Some(project) = project {
        for code in &plan.codes {
            let id: Option<i64> = q!("card_id_by_code")
                .bind(project)
                .bind(code)
                .fetch_optional(&mut *tx)
                .await?
                .map(|r| r.try_get(0))
                .transpose()?;
            let Some(id) = id else { continue };
            if plan.codes_reachable {
                plan.reachable_from.push(id);
            }
            if !cards.iter().any(|c: &CardHead| c.id == id)
                && let Some(card) = card_head(tx, id).await?
            {
                cards.push(card);
            }
        }
    }
    let mut merge_chain = Vec::new();
    let mut merge_plan_archived = false;
    if let (Some(project), Some(code)) = (project, &plan.merge_code) {
        let id: Option<i64> = q!("card_id_by_code")
            .bind(project)
            .bind(code)
            .fetch_optional(&mut *tx)
            .await?
            .map(|r| r.try_get(0))
            .transpose()?;
        if let Some(id) = id {
            if !cards.iter().any(|c: &CardHead| c.id == id)
                && let Some(card) = card_head(tx, id).await?
            {
                cards.push(card);
            }
            if let Some(target) = cards.iter().find(|c| c.id == id) {
                merge_plan_archived = q!("plan_archived")
                    .bind(target.plan_id)
                    .fetch_one(&mut *tx)
                    .await?
                    .try_get(0)?;
            }
            for row in q!("merge_chain").bind(id).fetch_all(&mut *tx).await? {
                merge_chain.push((row.try_get(0)?, row.try_get(1)?));
            }
        }
    }
    let mut ref_chains = Vec::new();
    for (path, start) in &plan.ref_chains {
        let mut next: Option<i64> = match start {
            None => None,
            Some(RefStart::Id(id)) => Some(*id),
            Some(RefStart::NamedBy(id)) => {
                let row = q!("ref_next").bind(id).bind(path);
                let row = row.fetch_optional(&mut *tx).await?;
                row.map(|r| r.try_get(0)).transpose()?
            }
            Some(RefStart::Code(code)) => q!("card_id_by_code")
                .bind(project)
                .bind(code)
                .fetch_optional(&mut *tx)
                .await?
                .map(|r| r.try_get(0))
                .transpose()?,
        };
        let mut chain = Vec::new();
        while let Some(id) = next.filter(|id| !chain.contains(id)) {
            if !cards.iter().any(|c: &CardHead| c.id == id) {
                match card_head(tx, id).await? {
                    Some(card) if Some(card.project_id) == project => cards.push(card),
                    _ => break,
                }
            }
            chain.push(id);
            // What the route's card names is the write's to change.
            if base.card.as_ref().is_some_and(|c| c.id == id) {
                break;
            }
            let row = q!("ref_next").bind(id).bind(path);
            let row = row.fetch_optional(&mut *tx).await?;
            next = row.map(|r| r.try_get(0)).transpose()?;
        }
        ref_chains.push((path.clone(), chain));
    }
    let mut referrers = Vec::new();
    for (path, to) in &plan.referrers {
        let mut ids = Vec::new();
        for row in q!("referrers")
            .bind(to)
            .bind(path)
            .fetch_all(&mut *tx)
            .await?
        {
            let card = head(&row)?;
            if Some(card.project_id) != project {
                break;
            }
            ids.push(card.id);
            if !cards.iter().any(|c: &CardHead| c.id == card.id) {
                cards.push(card);
            }
        }
        referrers.push((path.clone(), ids));
    }
    plan.reachable_from.sort_unstable();
    plan.reachable_from.dedup();
    let mut edges = Vec::new();
    for from in &plan.reachable_from {
        if let Some(card) = card_head(tx, *from).await?
            && Some(card.project_id) == project
        {
            edges.extend(reachable(tx, *from).await?);
        }
    }
    edges.sort();
    edges.dedup();
    // The cards on those edges, so a refusal can name every card of a cycle.
    if plan.codes_reachable {
        for id in edges.iter().flat_map(|e| [e.from, e.to]) {
            if !cards.iter().any(|c: &CardHead| c.id == id)
                && let Some(card) = card_head(tx, id).await?
                && Some(card.project_id) == project
            {
                cards.push(card);
            }
        }
    }
    let mut incoming = Vec::new();
    for to in &plan.incoming {
        if let Some(card) = card_head(tx, *to).await?
            && Some(card.project_id) == project
        {
            incoming.extend(edges_into(tx, *to).await?);
        }
    }
    incoming.sort();
    incoming.dedup();
    for edge in &incoming {
        if !cards.iter().any(|c| c.id == edge.from)
            && let Some(card) = card_head(tx, edge.from).await?
            && Some(card.project_id) == project
        {
            cards.push(card);
        }
    }
    if plan.project_cards
        && let Some(project) = project
    {
        let known: HashSet<i64> = cards.iter().map(|c| c.id).collect();
        for row in q!("cards_of_project")
            .bind(project)
            .fetch_all(&mut *tx)
            .await?
        {
            let card = head(&row)?;
            if !known.contains(&card.id) {
                cards.push(card);
            }
        }
    }
    cards.sort_by_key(|c| c.id);
    let mut plans = plan.plans.clone();
    if plan.card_plans {
        plans.extend(cards.iter().map(|c| c.plan_id));
        plans.sort_unstable();
        plans.dedup();
    }
    let workflows = match (home_plan, plan.workflows) {
        (Some(id), true) => Some(workflows(tx, id).await?),
        _ => None,
    };
    let project_workflows = match (project, plan.project_workflows) {
        (Some(id), true) => workflows_of_project(tx, id).await?,
        _ => Vec::new(),
    };
    let placed_cards = match (project, &plan.placed_cards, home_plan) {
        (Some(id), Some(PlacedCards::Workflow(name)), _) => {
            placed(tx, id, None, Some(name)).await?
        }
        (Some(id), Some(PlacedCards::Plan), Some(plan)) => placed(tx, id, Some(plan), None).await?,
        _ => Vec::new(),
    };
    let (mut lanes, mut phases) = (Vec::new(), Vec::new());
    if let (Some(id), true) = (home_plan, plan.plan_settings) {
        for (query, out) in [
            (q!("lanes_of_plan"), &mut lanes),
            (q!("phases_of_plan"), &mut phases),
        ] {
            for row in query.bind(id).fetch_all(&mut *tx).await? {
                out.push(row.try_get(0)?);
            }
        }
    }
    let mut decided = Vec::new();
    let decision_cards = match plan.decisions {
        true => base
            .card
            .iter()
            .map(|c| c.id)
            .chain(cards.iter().map(|c| c.id))
            .collect(),
        false => Vec::new(),
    };
    for id in decision_cards {
        let valid: bool = q!("valid_decision")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?
            .try_get(0)?;
        if valid {
            decided.push(id);
        }
    }
    decided.sort_unstable();
    decided.dedup();
    let mut plan_schemas = Vec::new();
    let mut project_plans = Vec::new();
    if plan.project_plans
        && let Some(project) = project
    {
        for row in q!("plans_of_project")
            .bind(project)
            .fetch_all(&mut *tx)
            .await?
        {
            project_plans.push((row.try_get(0)?, row.try_get(1)?));
        }
        plan_schemas = schema_rows(q!("schemas_of_project").bind(project), tx).await?;
        // These rows already cover every plan the other fields asked for.
        plans.clear();
    }
    if let Some(project) = project {
        for plan_id in &plans {
            let rows = schemas(tx, project, Some(*plan_id)).await?;
            plan_schemas.extend(rows.into_iter().filter(|s| s.plan_id.is_some()));
        }
    }
    let mut plan_history = Vec::new();
    if let (Some(id), true) = (base.plan, plan.plan_history) {
        for row in q!("plan_history").bind(id).fetch_all(&mut *tx).await? {
            plan_history.push(row.try_get(0)?);
        }
    }
    let mut plan_reserved = Vec::new();
    if let (Some(id), true) = (base.plan, plan.plan_reserved) {
        for row in q!("plan_reserved").bind(id).fetch_all(&mut *tx).await? {
            plan_reserved.push((
                row.try_get(0)?,
                row.try_get(1)?,
                row.try_get(2)?,
                row.try_get(3)?,
            ));
        }
    }
    let mut plan_recorded = Vec::new();
    if let (Some(id), true) = (base.plan, plan.plan_recorded) {
        for row in q!("plan_recorded").bind(id).fetch_all(&mut *tx).await? {
            plan_recorded.push(row.try_get(0)?);
        }
    }
    let mut archived_plans = Vec::new();
    if plan.archived_plans
        && let Some(project) = project
    {
        for row in q!("archived_plans_of_project")
            .bind(project)
            .fetch_all(&mut *tx)
            .await?
        {
            archived_plans.push(row.try_get(0)?);
        }
    }
    let mut numbers = Vec::new();
    for number in &plan.numbers {
        if let Some(row) = q!("number_holder")
            .bind(&number.namespace)
            .bind(&number.key)
            .fetch_optional(&mut *tx)
            .await?
        {
            numbers.push((number.clone(), row.try_get(0)?, row.try_get(1)?));
        }
    }
    let decision_history = match (&base.card, plan.decision_history) {
        (Some(card), true) => q!("decision_history")
            .bind(card.id)
            .fetch_one(&mut *tx)
            .await?
            .try_get(0)?,
        _ => false,
    };
    let mut tokens = Vec::with_capacity(plan.tokens.len());
    for id in &plan.tokens {
        tokens.extend(token_rows(tx, Tokens::Id(*id), &base.auth.now).await?);
    }
    let mut targets = Vec::with_capacity(plan.targets.len());
    for target in plan.targets {
        let row = q!("target")
            .bind(&target.project)
            .bind(&target.plan)
            .fetch_optional(&mut *tx)
            .await?;
        let (project_id, plan_id) = match row {
            Some(r) => (Some(r.try_get(0)?), r.try_get(1)?),
            None => (None, None),
        };
        targets.push(Resolved {
            target,
            project_id,
            plan_id,
        });
    }
    let next_token_id = match plan.next_token_id {
        true => Some(q!("next_token_id").fetch_one(&mut *tx).await?.try_get(0)?),
        false => None,
    };
    let next_project_id = match plan.next_project_id {
        true => Some(
            q!("next_project_id")
                .fetch_one(&mut *tx)
                .await?
                .try_get(0)?,
        ),
        false => None,
    };
    let next_plan_id = match plan.next_plan_id {
        true => Some(q!("next_plan_id").fetch_one(&mut *tx).await?.try_get(0)?),
        false => None,
    };
    let next_card_id = match plan.next_card_id {
        true => Some(q!("next_card_id").fetch_one(&mut *tx).await?.try_get(0)?),
        false => None,
    };
    let (mut plan_row, mut plan_use) = (None, PlanUse::default());
    if let (Some(id), true) = (
        base.plan,
        plan.plan_edit || plan.plan_decisions || plan.plan_milestones || plan.plan_findings,
    ) {
        plan_row = plan_detail(tx, id).await?;
    }
    if let (Some(id), true) = (base.plan, plan.plan_edit) {
        for row in q!("plan_use").bind(id).fetch_all(&mut *tx).await? {
            let kind: String = row.try_get(0)?;
            let key: Option<String> = row.try_get(1)?;
            match (kind.as_str(), key) {
                ("state", Some(ty)) => plan_use.states.push((ty, row.try_get(2)?)),
                ("lane", Some(key)) => plan_use.lanes.push(key),
                ("phase", Some(key)) => plan_use.phases.push(key),
                _ => {}
            }
        }
        plan_use.lanes.sort();
        plan_use.lanes.dedup();
        plan_use.phases.sort();
        plan_use.phases.dedup();
    }
    let (plan_decisions, next_decision_id) = match (home_plan, plan.plan_decisions) {
        (Some(id), true) => (
            Some(plan_decisions(tx, id).await.map_err(Failure::Store)?),
            Some(
                q!("next_decision_id")
                    .fetch_one(&mut *tx)
                    .await?
                    .try_get(0)?,
            ),
        ),
        (_, false) if plan.next_decision_id => (
            None,
            Some(
                q!("next_decision_id")
                    .fetch_one(&mut *tx)
                    .await?
                    .try_get(0)?,
            ),
        ),
        _ => (None, None),
    };
    let (plan_milestones, next_milestone_id) = match (base.plan, plan.plan_milestones) {
        (Some(id), true) => (
            plan_milestones(tx, id).await.map_err(Failure::Store)?,
            Some(
                q!("next_milestone_id")
                    .fetch_one(&mut *tx)
                    .await?
                    .try_get(0)?,
            ),
        ),
        _ => (Vec::new(), None),
    };
    let (plan_findings, next_finding_id) = match (base.plan, plan.plan_findings) {
        (Some(id), true) => (
            plan_findings(tx, id).await.map_err(Failure::Store)?,
            Some(
                q!("next_finding_id")
                    .fetch_one(&mut *tx)
                    .await?
                    .try_get(0)?,
            ),
        ),
        _ => (Vec::new(), None),
    };
    let (groups, next_group_id) = match plan.groups {
        true => (
            groups(tx).await.map_err(Failure::Store)?,
            Some(q!("next_group_id").fetch_one(&mut *tx).await?.try_get(0)?),
        ),
        false => (Vec::new(), None),
    };
    let snapshot = Snapshot {
        base,
        cards,
        schemas: plan_schemas,
        edges,
        decision_history,
        plan_history,
        plan_reserved,
        plan_recorded,
        archived_plans,
        numbers,
        merge_chain,
        merge_plan_archived,
        ref_chains,
        referrers,
        incoming,
        workflows,
        project_workflows,
        placed_cards,
        lanes,
        phases,
        decided,
        tokens,
        targets,
        next_token_id,
        next_project_id,
        plans: project_plans,
        next_plan_id,
        next_card_id,
        plan: plan_row,
        plan_use,
        plan_decisions,
        next_decision_id,
        plan_milestones,
        next_milestone_id,
        plan_findings,
        next_finding_id,
        groups,
        next_group_id,
    };
    let decision = match logic.decide(&snapshot, request) {
        Ok(decision) => decision,
        Err(reject) if (400..=499).contains(&reject.status) => {
            return Ok(Outcome::Rejected(Rejection::Logic(reject)));
        }
        Err(reject) => {
            return Err(internal(format!(
                "rejection status {} is not an error: {} {}",
                reject.status, reject.code, reject.detail
            )));
        }
    };
    if !(200..=299).contains(&decision.status) {
        return Err(internal("decision status is not 2xx"));
    }
    let events = write(tx, request, &snapshot.base.auth, &decision, !check).await?;
    Ok(Outcome::Applied {
        status: decision.status,
        response: decision.response,
        claim_hash: decision.claim_hash,
        events,
    })
}

/// The authorization, the route card's id, the route plan's id, the route's inbox item
/// and the route's reserved number.
type Authorized = Result<
    (
        Auth,
        Option<i64>,
        Option<i64>,
        Option<InboxItem>,
        Option<NumberItem>,
    ),
    Rejection,
>;

/// Token validity, project scope, then the card and its plan scope, all inside the lock.
async fn authorize(
    tx: &mut SqliteConnection,
    request: &WriteRequest,
) -> Result<Authorized, Failure> {
    let now: String = q!("now").fetch_one(&mut *tx).await?.try_get(0)?;
    let token = request.identity.token_id;
    let scope = match token {
        None if request.identity.via == "web" => Scope::Web,
        None => return Ok(Err(Rejection::TokenInvalid)),
        Some(id) => {
            let Some(row) = q!("token")
                .bind(id)
                .bind(&now)
                .fetch_optional(&mut *tx)
                .await?
            else {
                return Ok(Err(Rejection::TokenInvalid));
            };
            if !row.try_get::<bool, _>(1)? {
                return Ok(Err(Rejection::TokenInvalid));
            }
            match row.try_get::<String, _>(0)?.as_str() {
                "owner" => Scope::Owner,
                _ => Scope::Session,
            }
        }
    };
    let scope_name = if scope == Scope::Owner {
        "owner"
    } else {
        "session"
    };
    let mut auth = Auth {
        scope,
        project_id: None,
        plans: None,
        now,
    };
    if let Some(id) = request.route.inbox {
        let route = &request.route;
        if route.project.is_some() || route.card.is_some() || route.plan.is_some() {
            return Err(internal("inbox route with a project, card or plan"));
        }
        // Only owners settle items: a session is refused whatever the id, before the item
        // is read, as writes outside a token's scope are.
        if scope == Scope::Session {
            return Ok(Err(Rejection::OutOfScope));
        }
        let Some(row) = q!("inbox_item").bind(id).fetch_optional(&mut *tx).await? else {
            return Ok(Err(Rejection::NotFound));
        };
        auth.project_id = Some(row.try_get(1)?);
        let item = InboxItem {
            id,
            card_id: row.try_get(0)?,
            plan_id: row.try_get(2)?,
            handled_at: row.try_get(3)?,
        };
        return Ok(Ok((auth, None, None, Some(item), None)));
    }
    if let Some(number) = &request.route.reservation {
        let route = &request.route;
        if route.project.is_some() || route.card.is_some() || route.plan.is_some() {
            return Err(internal("reservation route with a project, card or plan"));
        }
        // Only owners release numbers: a session is refused whatever the number, before
        // it is read, as for inbox items.
        if scope == Scope::Session {
            return Ok(Err(Rejection::OutOfScope));
        }
        let Some(row) = q!("reservation_item")
            .bind(&number.namespace)
            .bind(&number.key)
            .fetch_optional(&mut *tx)
            .await?
        else {
            return Ok(Err(Rejection::NotFound));
        };
        auth.project_id = Some(row.try_get(4)?);
        let item = NumberItem {
            namespace: number.namespace.clone(),
            value: row.try_get(0)?,
            key: number.key.clone(),
            card_id: row.try_get(1)?,
            code: row.try_get(2)?,
            plan_id: row.try_get(3)?,
            project: row.try_get(5)?,
            reserved_at: row.try_get(6)?,
            released_at: row.try_get(7)?,
        };
        return Ok(Ok((auth, None, None, None, Some(item))));
    }
    let Some(slug) = &request.route.project else {
        if request.route.card.is_some() || request.route.plan.is_some() {
            return Err(internal("card or plan route without a project"));
        }
        return Ok(Ok((auth, None, None, None, None)));
    };
    let row = q!("project_scope")
        .bind(token)
        .bind(scope_name)
        .bind(slug)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(row) = row else {
        // A session cannot tell a missing project from one out of its scope.
        return Ok(Err(if scope == Scope::Session {
            Rejection::OutOfScope
        } else {
            Rejection::NotFound
        }));
    };
    if !row.try_get::<bool, _>(1)? {
        return Ok(Err(Rejection::OutOfScope));
    }
    let project_id: i64 = row.try_get(0)?;
    auth.project_id = Some(project_id);
    if let (Scope::Session, Some(token)) = (scope, token) {
        let plans: Vec<Option<i64>> = q!("token_plans")
            .bind(token)
            .bind(project_id)
            .fetch_all(&mut *tx)
            .await?
            .iter()
            .map(|r| r.try_get(0))
            .collect::<Result<_, _>>()?;
        if !plans.contains(&None) {
            auth.plans = Some(plans.into_iter().flatten().collect());
        }
    }
    let plan = match &request.route.plan {
        None => None,
        Some(slug) => {
            let found: Option<i64> = q!("plan_by_slug")
                .bind(project_id)
                .bind(slug)
                .fetch_optional(&mut *tx)
                .await?
                .map(|r| r.try_get(0))
                .transpose()?;
            // A session bound to some plans cannot tell a missing plan from one outside
            // them.
            match (found, &auth.plans) {
                (Some(id), Some(plans)) if !plans.contains(&id) => {
                    return Ok(Err(Rejection::OutOfScope));
                }
                (Some(id), _) => Some(id),
                (None, Some(_)) => return Ok(Err(Rejection::OutOfScope)),
                (None, None) => return Ok(Err(Rejection::NotFound)),
            }
        }
    };
    let Some(code) = &request.route.card else {
        return Ok(Ok((auth, None, plan, None, None)));
    };
    let Some(row) = q!("card_scope")
        .bind(token)
        .bind(scope_name)
        .bind(project_id)
        .bind(code)
        .fetch_optional(&mut *tx)
        .await?
    else {
        // A session bound to some plans cannot tell a missing card from one outside them.
        return Ok(Err(if auth.plans.is_some() {
            Rejection::OutOfScope
        } else {
            Rejection::NotFound
        }));
    };
    if !row.try_get::<bool, _>(1)? {
        return Ok(Err(Rejection::OutOfScope));
    }
    Ok(Ok((auth, Some(row.try_get(0)?), plan, None, None)))
}

/// A receipt answers only the same identity and the same request bytes.
fn replay(row: &SqliteRow, request: &WriteRequest) -> Result<Outcome, Failure> {
    let token: Option<i64> = row.try_get(0)?;
    let via: String = row.try_get(1)?;
    let hash: Vec<u8> = row.try_get(2)?;
    let identity = &request.identity;
    let same_identity =
        token == identity.token_id && (token.is_some() || (via == "web" && identity.via == "web"));
    if !same_identity || hash != request.request_hash {
        return Ok(Outcome::Rejected(Rejection::WriteIdReused));
    }
    let status = u16::try_from(row.try_get::<i64, _>(3)?).map_err(|e| internal(e.to_string()))?;
    let response: String = row.try_get(4)?;
    Ok(Outcome::Replayed(Receipt {
        status,
        response: serde_json::from_str(&response).map_err(|e| internal(e.to_string()))?,
        claim_hash: row.try_get(5)?,
    }))
}

/// The workflows of the plan `plan`, for reads.
pub(super) async fn read_workflows(
    conn: &mut SqliteConnection,
    plan: i64,
) -> Result<PlanWorkflowRows, StoreError> {
    workflows(conn, plan).await.map_err(read_failure)
}

/// The workflows the project `project` defines, for reads.
pub(super) async fn read_project_workflows(
    conn: &mut SqliteConnection,
    project: i64,
) -> Result<Vec<WorkflowRows>, StoreError> {
    let read = workflows_of_project(conn, project).await;
    read.map_err(read_failure)
}

fn read_failure(failure: Failure) -> StoreError {
    match failure {
        Failure::Store(e) => e,
        Failure::Conflict(c) => StoreError::Internal(format!("reading a workflow: {c:?}")),
    }
}

async fn workflows_of_project(
    tx: &mut SqliteConnection,
    project: i64,
) -> Result<Vec<WorkflowRows>, Failure> {
    let mut out = Vec::new();
    for row in q!("workflows_of_project")
        .bind(project)
        .fetch_all(&mut *tx)
        .await?
    {
        out.push(workflow(tx, row.try_get(0)?).await?);
    }
    Ok(out)
}

/// The cards of a project, of one plan or following one of its workflows, by id.
async fn placed(
    tx: &mut SqliteConnection,
    project: i64,
    plan: Option<i64>,
    workflow: Option<&str>,
) -> Result<Vec<PlacedCard>, Failure> {
    let query = q!("placed_cards").bind(project).bind(plan).bind(workflow);
    let mut out = Vec::new();
    for row in query.fetch_all(&mut *tx).await? {
        out.push(PlacedCard {
            id: row.try_get(0)?,
            plan_id: row.try_get(1)?,
            type_name: row.try_get(2)?,
            state: row.try_get(3)?,
            version: row.try_get(4)?,
        });
    }
    Ok(out)
}

/// Writes the states and transitions of the workflow `id`, which has none.
async fn put_workflow_rows(
    tx: &mut SqliteConnection,
    id: i64,
    rows: &WorkflowRows,
) -> Result<(), Failure> {
    for (ord, state) in (1_i64..).zip(&rows.states) {
        q!("insert_workflow_state")
            .bind(id)
            .bind(&state.key)
            .bind(&state.label)
            .bind(&state.class)
            .bind(ord)
            .bind(state.initial)
            .bind(&state.rules)
            .execute(&mut *tx)
            .await?;
    }
    for t in &rows.transitions {
        q!("insert_workflow_transition")
            .bind(id)
            .bind(&t.from)
            .bind(&t.to)
            .bind(t.session_ok)
            .bind(t.owner_ok)
            .bind(&t.rules)
            .execute(&mut *tx)
            .await?;
    }
    Ok(())
}

async fn workflows(tx: &mut SqliteConnection, plan: i64) -> Result<PlanWorkflowRows, Failure> {
    let (mut default, mut types) = (None, Vec::new());
    let mut read: BTreeMap<i64, WorkflowRows> = BTreeMap::new();
    for row in q!("plan_workflows").bind(plan).fetch_all(&mut *tx).await? {
        let id = row.try_get(1)?;
        let rows = match read.get(&id) {
            Some(rows) => rows.clone(),
            None => workflow(tx, id).await?,
        };
        read.entry(id).or_insert_with(|| rows.clone());
        match row.try_get::<Option<String>, _>(0)? {
            None => default = Some(rows),
            Some(ty) => types.push((ty, rows)),
        }
    }
    let default = default.ok_or_else(|| internal(format!("no plan {plan}")))?;
    Ok(PlanWorkflowRows { default, types })
}

/// Writes the workflows of the types of plan `id` that name their own.
async fn put_workflows(
    tx: &mut SqliteConnection,
    id: i64,
    names: &WorkflowNames,
) -> Result<(), Failure> {
    for (ty, name) in names.iter().filter(|(ty, _)| *ty != DEFAULT) {
        let done = q!("put_plan_workflow")
            .bind(id)
            .bind(ty)
            .bind(name)
            .execute(&mut *tx)
            .await?;
        if done.rows_affected() != 1 {
            return Err(internal(format!("workflow {name} not found")));
        }
    }
    Ok(())
}

async fn workflow(tx: &mut SqliteConnection, id: i64) -> Result<WorkflowRows, Failure> {
    let states = q!("workflow_states").bind(id).fetch_all(&mut *tx).await?;
    let first = states
        .first()
        .ok_or_else(|| internal(format!("workflow {id} has no states")))?;
    let (name, version) = (first.try_get(0)?, first.try_get(6)?);
    let states = states
        .iter()
        .map(|r| {
            Ok(StateRow {
                key: r.try_get(1)?,
                label: r.try_get(2)?,
                class: r.try_get(3)?,
                initial: r.try_get(4)?,
                rules: r.try_get(5)?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()?;
    let transitions = q!("workflow_transitions")
        .bind(id)
        .fetch_all(&mut *tx)
        .await?
        .iter()
        .map(|r| {
            Ok(TransitionRow {
                from: r.try_get(0)?,
                to: r.try_get(1)?,
                session_ok: r.try_get(2)?,
                owner_ok: r.try_get(3)?,
                rules: r.try_get(4)?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()?;
    Ok(WorkflowRows {
        name,
        version,
        states,
        transitions,
    })
}

async fn edges_into(tx: &mut SqliteConnection, to: i64) -> Result<Vec<Edge>, Failure> {
    q!("incoming")
        .bind(to)
        .fetch_all(&mut *tx)
        .await?
        .iter()
        .map(|r| {
            Ok(Edge {
                from: r.try_get(0)?,
                to: r.try_get(1)?,
                kind: r.try_get(2)?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(Failure::from)
}

async fn card_head(tx: &mut SqliteConnection, id: i64) -> Result<Option<CardHead>, Failure> {
    let row = q!("card_head").bind(id).fetch_optional(&mut *tx).await?;
    Ok(row.as_ref().map(head).transpose()?)
}

async fn schemas(
    tx: &mut SqliteConnection,
    project: i64,
    plan: Option<i64>,
) -> Result<Vec<SchemaRow>, Failure> {
    schema_rows(q!("schemas").bind(project).bind(plan), tx).await
}

async fn schema_rows(
    query: sqlx::query::Query<'_, sqlx::Sqlite, sqlx::sqlite::SqliteArguments>,
    tx: &mut SqliteConnection,
) -> Result<Vec<SchemaRow>, Failure> {
    let rows = query.fetch_all(&mut *tx).await?;
    rows.iter()
        .map(|row| {
            let body: String = row.try_get(2)?;
            Ok(SchemaRow {
                name: row.try_get(0)?,
                plan_id: row.try_get(1)?,
                body: serde_json::from_str(&body).map_err(|e| internal(e.to_string()))?,
                version: row.try_get(3)?,
            })
        })
        .collect()
}

/// Fills the audit group from the server clock and the caller, by pairs (`*_at` with
/// `*_by`). `stored` is the card's current audit on updates: its `created_*` pair is
/// kept. An import keeps a carried pair whose time is text and, for `updated_*`, differs
/// from the stored one.
fn stamp(
    fields: &Value,
    stored: Option<&Value>,
    auth: &Auth,
    identity: &Identity,
) -> Result<Value, Failure> {
    let mut fields = fields.clone();
    let obj = fields
        .as_object_mut()
        .ok_or_else(|| internal("fields is not an object"))?;
    let carried = match obj.remove("audit") {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    };
    let import = identity.via == IMPORT_VIA;
    let server = (
        Value::from(auth.now.as_str()),
        Value::from(identity.actor.as_str()),
    );
    let pair = |from: &Map<String, Value>, at: &str, by: &str| {
        let time = from.get(at).filter(|v| v.is_string())?;
        let author = from.get(by).filter(|v| v.is_string()).cloned();
        Some((time.clone(), author.unwrap_or_else(|| server.1.clone())))
    };
    let stored_map = stored.and_then(Value::as_object);
    // A card without a creation pair was created when last updated.
    let created = match stored_map {
        Some(old) => {
            pair(old, "created_at", "created_by").or_else(|| pair(old, "updated_at", "updated_by"))
        }
        None if import => pair(&carried, "created_at", "created_by")
            .or_else(|| pair(&carried, "updated_at", "updated_by")),
        None => None,
    };
    let old_updated = stored_map.and_then(|old| old.get("updated_at"));
    let updated = pair(&carried, "updated_at", "updated_by")
        .filter(|(at, _)| import && Some(at) != old_updated);
    let mut audit = Map::new();
    for ((at, by), (time, actor)) in [
        (
            ("created_at", "created_by"),
            created.unwrap_or_else(|| server.clone()),
        ),
        (
            ("updated_at", "updated_by"),
            updated.unwrap_or_else(|| server.clone()),
        ),
    ] {
        audit.insert(at.to_owned(), time);
        audit.insert(by.to_owned(), actor);
    }
    obj.insert("audit".to_owned(), Value::Object(audit));
    Ok(fields)
}

async fn card_project(tx: &mut SqliteConnection, id: i64) -> Result<Option<i64>, Failure> {
    let row = q!("card_project").bind(id).fetch_optional(&mut *tx).await?;
    Ok(row.map(|r| r.try_get(0)).transpose()?)
}

async fn plan_project(tx: &mut SqliteConnection, id: i64) -> Result<Option<i64>, Failure> {
    let row = q!("plan_project").bind(id).fetch_optional(&mut *tx).await?;
    Ok(row.map(|r| r.try_get(0)).transpose()?)
}

/// Bumps the version of each plan once.
async fn bump_plans(
    tx: &mut SqliteConnection,
    mut plans: Vec<i64>,
    now: &str,
) -> Result<(), Failure> {
    plans.sort_unstable();
    plans.dedup();
    for plan in plans {
        q!("bump_plan")
            .bind(plan)
            .bind(now)
            .execute(&mut *tx)
            .await?;
    }
    Ok(())
}

/// The `plan_id` column of each row.
fn plan_ids(rows: &[SqliteRow]) -> Result<Vec<i64>, Failure> {
    rows.iter().map(|r| Ok(r.try_get(0)?)).collect()
}

fn json(v: &Option<Value>) -> Option<String> {
    v.as_ref().map(Value::to_string)
}

/// Writes the decided changes and, with `receipt`, the receipt, and returns the ids of
/// the events. A write that changes anything must append at least one event.
async fn write(
    tx: &mut SqliteConnection,
    request: &WriteRequest,
    auth: &Auth,
    decision: &Decision,
    receipt: bool,
) -> Result<Vec<i64>, Failure> {
    if !decision.changes.is_empty()
        && !decision
            .changes
            .iter()
            .any(|c| matches!(c, Change::Event(_)))
    {
        return Err(internal(
            "a write that changes something must append an event",
        ));
    }
    let identity = &request.identity;
    let mut new_cards = Vec::new();
    let mut new_projects = Vec::new();
    let mut events = Vec::new();
    let resolve = |r: CardRef, new_cards: &[i64]| -> Result<i64, Failure> {
        match r {
            CardRef::Id(id) => Ok(id),
            CardRef::New(n) => new_cards
                .get(n)
                .copied()
                .ok_or_else(|| internal(format!("no new card {n}"))),
        }
    };
    let in_project = |project: Option<i64>, what: &str| -> Result<(), Failure> {
        if project.is_some() && project == auth.project_id {
            Ok(())
        } else {
            Err(internal(format!("{what} is outside the project")))
        }
    };
    let new_project = |fields: &Value| fields.pointer("/plan/project_id").and_then(Value::as_i64);
    let admin = |what: &str| -> Result<(), Failure> {
        if auth.scope == Scope::Session {
            Err(internal(format!("a session token cannot {what}")))
        } else {
            Ok(())
        }
    };
    let token_admin = || admin("manage tokens");
    for change in &decision.changes {
        match change {
            Change::InsertCard {
                id,
                title,
                fields,
                indexed,
            } => {
                admin("add cards")?;
                let fields = &stamp(fields, None, auth, identity)?;
                // Checked before the insert too, so another project's keys are never hit.
                in_project(
                    new_project(fields),
                    &format!(
                        "new card {}",
                        fields["code"]["value"].as_str().unwrap_or_default()
                    ),
                )?;
                let row = q!("insert_card")
                    .bind(id)
                    .bind(title)
                    .bind(fields.to_string())
                    .fetch_one(&mut *tx)
                    .await?;
                let id: i64 = row.try_get(0)?;
                in_project(Some(row.try_get(1)?), &format!("card {id}"))?;
                write_index(tx, id, fields, indexed).await?;
                new_cards.push(id);
            }
            Change::UpdateCard {
                id,
                title,
                fields,
                indexed,
            } => {
                let row = q!("card_audit")
                    .bind(id)
                    .fetch_optional(&mut *tx)
                    .await?
                    .ok_or_else(|| internal(format!("card {id} not found")))?;
                in_project(Some(row.try_get(0)?), &format!("card {id}"))?;
                let stored: Option<String> = row.try_get(1)?;
                let stored = stored
                    .map(|s| serde_json::from_str::<Value>(&s))
                    .transpose()
                    .map_err(|e| internal(e.to_string()))?
                    .filter(Value::is_object)
                    .unwrap_or_else(|| Value::Object(Map::new()));
                let fields = &stamp(fields, Some(&stored), auth, identity)?;
                in_project(new_project(fields), &format!("card {id}"))?;
                let row = q!("update_card")
                    .bind(id)
                    .bind(title.as_ref().map(|t| &t.0))
                    .bind(title.as_ref().map(|t| t.1))
                    .bind(fields.to_string())
                    .fetch_optional(&mut *tx)
                    .await?
                    .ok_or_else(|| internal(format!("card {id} not updated")))?;
                in_project(Some(row.try_get(0)?), &format!("card {id}"))?;
                write_index(tx, *id, fields, indexed).await?;
            }
            Change::Event(e) => {
                let card = e.card.map(|r| resolve(r, &new_cards)).transpose()?;
                // A project inserted by this write may be named only after its insert.
                if let Some(project) = e.project_id
                    && Some(project) != auth.project_id
                    && !new_projects.contains(&project)
                {
                    return Err(internal("event outside the project"));
                }
                if let Some(plan) = e.plan_id {
                    let row = q!("plan_project")
                        .bind(plan)
                        .fetch_optional(&mut *tx)
                        .await?;
                    let project = row.map(|r| r.try_get(0)).transpose()?;
                    in_project(project, &format!("plan {plan}"))?;
                }
                if let Some(id) = card {
                    in_project(card_project(tx, id).await?, &format!("card {id}"))?;
                }
                let id: i64 = q!("insert_event")
                    .bind(&request.write_id)
                    .bind(e.seq)
                    .bind(&e.kind)
                    .bind(e.project_id)
                    .bind(e.plan_id)
                    .bind(card)
                    .bind(json(&e.versions))
                    .bind(json(&e.flags))
                    .bind(&e.from_state)
                    .bind(&e.to_state)
                    .bind(&e.note)
                    .bind(e.pr_number)
                    .bind(json(&e.payload))
                    .bind(&identity.actor)
                    .bind(identity.token_id)
                    .bind(&identity.via)
                    .bind(match &e.at {
                        Some(at) if identity.via == IMPORT_VIA => at,
                        _ => &auth.now,
                    })
                    .fetch_one(&mut *tx)
                    .await?
                    .try_get(0)?;
                events.push(id);
            }
            Change::InsertProject {
                id,
                slug,
                name,
                repo,
            } => {
                admin("add projects")?;
                if auth.project_id.is_some() {
                    return Err(internal("a project insert on a project route"));
                }
                q!("insert_project")
                    .bind(id)
                    .bind(slug)
                    .bind(name)
                    .bind(repo)
                    .bind(&auth.now)
                    .execute(&mut *tx)
                    .await?;
                new_projects.push(*id);
            }
            Change::PutSchema {
                plan_id,
                name,
                body,
                version,
            } => {
                admin("write schemas")?;
                let project = auth
                    .project_id
                    .ok_or_else(|| internal("a schema write without a project route"))?;
                if let Some(plan) = plan_id {
                    let row = q!("plan_project")
                        .bind(plan)
                        .fetch_optional(&mut *tx)
                        .await?;
                    let owner = row.map(|r| r.try_get(0)).transpose()?;
                    in_project(owner, &format!("plan {plan}"))?;
                }
                let body = body.to_string();
                let done = if *version == 1 {
                    q!("insert_schema")
                        .bind(project)
                        .bind(plan_id)
                        .bind(name)
                        .bind(&body)
                        .bind(&auth.now)
                        .execute(&mut *tx)
                        .await?
                } else {
                    q!("update_schema")
                        .bind(project)
                        .bind(plan_id)
                        .bind(name)
                        .bind(&body)
                        .bind(version)
                        .bind(&auth.now)
                        .execute(&mut *tx)
                        .await?
                };
                if done.rows_affected() != 1 {
                    return Err(internal(format!(
                        "schema {name} not at version {}",
                        version - 1
                    )));
                }
            }
            Change::Reindex { ids, indexed } => {
                // In batches: a schema write can reindex every card of the project, and
                // one statement per row would take seconds.
                for batch in ids.chunks(REINDEX_BATCH) {
                    let list = serde_json::to_string(batch).map_err(|e| internal(e.to_string()))?;
                    let found = q!("reindex_cards").bind(&list).fetch_all(&mut *tx).await?;
                    let mut rows = Vec::new();
                    let mut seen = HashSet::new();
                    for row in &found {
                        let id: i64 = row.try_get(0)?;
                        seen.insert(id);
                        in_project(Some(row.try_get(1)?), &format!("card {id}"))?;
                        let fields: String = row.try_get(2)?;
                        let fields: Value =
                            serde_json::from_str(&fields).map_err(|e| internal(e.to_string()))?;
                        for r in index_rows(&fields, indexed) {
                            rows.push((id, r.path, r.value));
                        }
                    }
                    if let Some(id) = batch.iter().find(|id| !seen.contains(id)) {
                        return Err(internal(format!("card {id} not found")));
                    }
                    q!("delete_index_of").bind(&list).execute(&mut *tx).await?;
                    let rows_json =
                        serde_json::to_string(&rows).map_err(|e| internal(e.to_string()))?;
                    q!("insert_index_rows")
                        .bind(rows_json)
                        .execute(&mut *tx)
                        .await?;
                }
            }
            Change::InsertPlan {
                id,
                slug,
                title,
                workflows,
            } => {
                admin("add plans")?;
                let project = auth
                    .project_id
                    .ok_or_else(|| internal("a plan insert without a project route"))?;
                let done = q!("insert_plan")
                    .bind(id)
                    .bind(project)
                    .bind(slug)
                    .bind(title)
                    .bind(workflows.get(DEFAULT))
                    .bind(&auth.now)
                    .execute(&mut *tx)
                    .await?;
                if done.rows_affected() != 1 {
                    return Err(internal(format!("no workflow for plan {slug}")));
                }
                put_workflows(tx, *id, workflows).await?;
            }
            Change::InsertWorkflow(rows) => {
                admin("add workflows")?;
                let project = auth
                    .project_id
                    .ok_or_else(|| internal("a workflow insert without a project route"))?;
                // No row when a workflow of no project has the name: plans find both by it.
                let row = q!("insert_workflow")
                    .bind(project)
                    .bind(&rows.name)
                    .fetch_optional(&mut *tx)
                    .await?;
                let row = row.ok_or(Failure::Conflict(Constraint::WorkflowNameTaken))?;
                put_workflow_rows(tx, row.try_get(0)?, rows).await?;
            }
            Change::EditWorkflow(rows) => {
                admin("change workflows")?;
                let row = q!("edit_workflow")
                    .bind(auth.project_id)
                    .bind(&rows.name)
                    .bind(rows.version)
                    .fetch_optional(&mut *tx)
                    .await?;
                let name = &rows.name;
                let row = row.ok_or_else(|| internal(format!("workflow {name} not updated")))?;
                let id: i64 = row.try_get(0)?;
                for drop in [q!("drop_workflow_transitions"), q!("drop_workflow_states")] {
                    drop.bind(id).execute(&mut *tx).await?;
                }
                put_workflow_rows(tx, id, rows).await?;
            }
            Change::MoveCards { ids, state } => {
                admin("move cards to a new state")?;
                let list = serde_json::to_string(ids).map_err(|e| internal(e.to_string()))?;
                let done = q!("move_cards")
                    .bind(list)
                    .bind(auth.project_id)
                    .bind(state)
                    .bind(&auth.now)
                    .bind(&identity.actor)
                    .execute(&mut *tx)
                    .await?;
                if usize::try_from(done.rows_affected()) != Ok(ids.len()) {
                    return Err(internal("cards to move not found in the project"));
                }
            }
            Change::EditPlan { id, settings } => {
                admin("edit plans")?;
                let project = auth
                    .project_id
                    .ok_or_else(|| internal("a plan edit without a project route"))?;
                let done = q!("edit_plan")
                    .bind(id)
                    .bind(project)
                    .bind(&settings.title)
                    .bind(&settings.kicker)
                    .bind(&settings.lede)
                    .bind(&settings.revision)
                    .bind(settings.workflows.get(DEFAULT))
                    .bind(&settings.lane_label)
                    .bind(&settings.preamble)
                    .bind(&settings.op_preamble)
                    .bind(&auth.now)
                    .execute(&mut *tx)
                    .await?;
                if done.rows_affected() != 1 {
                    return Err(internal(format!("plan {id} not found in the project")));
                }
                q!("drop_plan_workflows").bind(id).execute(&mut *tx).await?;
                put_workflows(tx, *id, &settings.workflows).await?;
                for (list, lanes) in [(&settings.lanes, true), (&settings.phases, false)] {
                    let Some(list) = list else { continue };
                    let keys: Vec<&str> = list.iter().map(|s| s.key.as_str()).collect();
                    let keys = serde_json::to_string(&keys)
                        .map_err(|e| internal(format!("section keys: {e}")))?;
                    let drop = if lanes {
                        q!("drop_lanes")
                    } else {
                        q!("drop_phases")
                    };
                    drop.bind(id).bind(keys).execute(&mut *tx).await?;
                    for (ord, section) in (1_i64..).zip(list) {
                        let put = if lanes {
                            q!("put_lane")
                        } else {
                            q!("put_phase")
                        };
                        put.bind(id)
                            .bind(&section.key)
                            .bind(&section.title)
                            .bind(&section.note)
                            .bind(ord)
                            .execute(&mut *tx)
                            .await?;
                    }
                }
                if let Some(links) = &settings.links {
                    q!("clear_plan_links").bind(id).execute(&mut *tx).await?;
                    for (ord, (label, url)) in (1_i64..).zip(links) {
                        q!("insert_plan_link")
                            .bind(id)
                            .bind(ord)
                            .bind(label)
                            .bind(url)
                            .execute(&mut *tx)
                            .await?;
                    }
                }
            }
            Change::InsertToken {
                id,
                actor,
                hash,
                scope,
                expires_at,
            } => {
                token_admin()?;
                q!("issue_token")
                    .bind(id)
                    .bind(actor)
                    .bind(&hash.0)
                    .bind(scope)
                    .bind(expires_at)
                    .bind(&auth.now)
                    .execute(&mut *tx)
                    .await?;
            }
            Change::BindToken {
                token,
                project_id,
                plan_id,
            } => {
                token_admin()?;
                q!("bind_token")
                    .bind(token)
                    .bind(project_id)
                    .bind(plan_id)
                    .execute(&mut *tx)
                    .await?;
            }
            Change::RevokeToken { id } => {
                token_admin()?;
                let done = q!("revoke_token")
                    .bind(id)
                    .bind(&auth.now)
                    .execute(&mut *tx)
                    .await?;
                if done.rows_affected() != 1 {
                    return Err(internal(format!("token {id} not revocable")));
                }
            }
            Change::RecordDecision {
                card,
                title,
                body,
                at,
            } => {
                in_project(card_project(tx, *card).await?, &format!("card {card}"))?;
                let decided_at = match at {
                    Some(at) if identity.via == IMPORT_VIA => at,
                    _ => &auth.now,
                };
                let row = q!("insert_decision")
                    .bind(card)
                    .bind(title)
                    .bind(body)
                    .bind(decided_at)
                    .fetch_one(&mut *tx)
                    .await?;
                let id: i64 = row.try_get(0)?;
                let mut plans = vec![row.try_get(1)?];
                let superseded = q!("supersede_decisions")
                    .bind(card)
                    .bind(id)
                    .fetch_all(&mut *tx)
                    .await?;
                plans.extend(plan_ids(&superseded)?);
                bump_plans(tx, plans, &auth.now).await?;
            }
            Change::AddDecision {
                id,
                plan_id,
                ord,
                title,
                body,
                reference,
                supersedes,
            } => {
                admin("add decisions")?;
                in_project(
                    plan_project(tx, *plan_id).await?,
                    &format!("plan {plan_id}"),
                )?;
                q!("add_decision")
                    .bind(id)
                    .bind(plan_id)
                    .bind(ord)
                    .bind(title)
                    .bind(body)
                    .bind(&auth.now)
                    .bind(reference)
                    .execute(&mut *tx)
                    .await?;
                if let Some(old) = supersedes {
                    let done = q!("supersede_decision")
                        .bind(old)
                        .bind(plan_id)
                        .bind(id)
                        .execute(&mut *tx)
                        .await?;
                    if done.rows_affected() != 1 {
                        return Err(internal(format!("decision {old} not supersedable")));
                    }
                }
                bump_plans(tx, vec![*plan_id], &auth.now).await?;
            }
            Change::LinkDecision { id, plan_id, by } => {
                admin("supersede decisions")?;
                in_project(
                    plan_project(tx, *plan_id).await?,
                    &format!("plan {plan_id}"),
                )?;
                let done = q!("link_decision")
                    .bind(id)
                    .bind(plan_id)
                    .bind(by)
                    .execute(&mut *tx)
                    .await?;
                if done.rows_affected() != 1 {
                    return Err(internal(format!("decision {id} not supersedable by {by}")));
                }
                bump_plans(tx, vec![*plan_id], &auth.now).await?;
            }
            Change::PutMilestone {
                insert,
                id,
                plan_id,
                code,
                title,
                body,
                lane,
                deps,
            } => {
                admin("write milestones")?;
                in_project(
                    plan_project(tx, *plan_id).await?,
                    &format!("plan {plan_id}"),
                )?;
                let query = match insert {
                    true => q!("insert_milestone"),
                    false => q!("update_milestone"),
                };
                let done = query
                    .bind(id)
                    .bind(plan_id)
                    .bind(code)
                    .bind(title)
                    .bind(body)
                    .bind(lane)
                    .execute(&mut *tx)
                    .await?;
                if done.rows_affected() != 1 {
                    return Err(internal(format!("milestone {id} not in plan {plan_id}")));
                }
                if let Some(deps) = deps {
                    q!("clear_milestone_deps")
                        .bind(id)
                        .execute(&mut *tx)
                        .await?;
                    for card in deps {
                        in_project(card_project(tx, *card).await?, &format!("card {card}"))?;
                        q!("insert_milestone_dep")
                            .bind(id)
                            .bind(card)
                            .execute(&mut *tx)
                            .await?;
                    }
                }
                bump_plans(tx, vec![*plan_id], &auth.now).await?;
            }
            Change::PutFinding {
                insert,
                id,
                plan_id,
                ord,
                item,
                result,
                said,
                card,
            } => {
                admin("write findings")?;
                in_project(
                    plan_project(tx, *plan_id).await?,
                    &format!("plan {plan_id}"),
                )?;
                if let Some(Some(card)) = card {
                    in_project(card_project(tx, *card).await?, &format!("card {card}"))?;
                }
                let done = match insert {
                    true => q!("insert_finding")
                        .bind(id)
                        .bind(plan_id)
                        .bind(ord)
                        .bind(item)
                        .bind(result)
                        .bind(said)
                        .bind(card.flatten()),
                    false => q!("update_finding")
                        .bind(id)
                        .bind(plan_id)
                        .bind(item)
                        .bind(result)
                        .bind(said)
                        .bind(card.flatten())
                        .bind(card.is_some()),
                }
                .execute(&mut *tx)
                .await?;
                if done.rows_affected() != 1 {
                    return Err(internal(format!("finding {id} not in plan {plan_id}")));
                }
                bump_plans(tx, vec![*plan_id], &auth.now).await?;
            }
            Change::PutGroup {
                insert,
                projects,
                group,
            } => {
                admin("write groups")?;
                let query = match insert {
                    true => q!("insert_group"),
                    false => q!("update_group"),
                };
                let done = query
                    .bind(group.id)
                    .bind(&group.dimension)
                    .bind(&group.key)
                    .bind(&group.title)
                    .bind(&group.body)
                    .bind(group.ord)
                    .bind(&group.starts_on)
                    .bind(&group.ends_on)
                    .bind(&group.closed_at)
                    .execute(&mut *tx)
                    .await?;
                if done.rows_affected() != 1 {
                    return Err(internal(format!("no group {}", group.id)));
                }
                if *projects {
                    q!("clear_group_projects")
                        .bind(group.id)
                        .execute(&mut *tx)
                        .await?;
                    for (project, _) in &group.projects {
                        q!("insert_group_project")
                            .bind(group.id)
                            .bind(project)
                            .execute(&mut *tx)
                            .await?;
                    }
                }
            }
            Change::ReopenDecisions { card } => {
                in_project(card_project(tx, *card).await?, &format!("card {card}"))?;
                let reopened = q!("reopen_decisions")
                    .bind(card)
                    .bind(&auth.now)
                    .fetch_all(&mut *tx)
                    .await?;
                bump_plans(tx, plan_ids(&reopened)?, &auth.now).await?;
            }
            Change::HandleInbox { id } => {
                admin("settle inbox items")?;
                let Some(row) = q!("inbox_item").bind(id).fetch_optional(&mut *tx).await? else {
                    return Err(internal(format!("no inbox item {id}")));
                };
                in_project(Some(row.try_get(1)?), &format!("inbox item {id}"))?;
                let handled: String = q!("handle_inbox")
                    .bind(id)
                    .bind(&auth.now)
                    .fetch_one(&mut *tx)
                    .await?
                    .try_get(0)?;
                // The logic settles only open items; under the write lock nothing else
                // settles one in between.
                if handled != auth.now {
                    return Err(internal(format!("inbox item {id} was already handled")));
                }
            }
            Change::Reserve {
                card,
                namespace,
                value,
                key,
            } => {
                admin("reserve numbers")?;
                in_project(card_project(tx, *card).await?, &format!("card {card}"))?;
                // A key its namespace holds already, live or released, is the primary key's
                // `reservation_taken` conflict.
                q!("insert_reservation")
                    .bind(namespace)
                    .bind(value)
                    .bind(key)
                    .bind(card)
                    .bind(&auth.now)
                    .execute(&mut *tx)
                    .await?;
            }
            Change::Release { namespace, key } => {
                admin("release numbers")?;
                let Some(row) = q!("reservation_item")
                    .bind(namespace)
                    .bind(key)
                    .fetch_optional(&mut *tx)
                    .await?
                else {
                    return Err(internal(format!("no reserved number {namespace}/{key}")));
                };
                in_project(Some(row.try_get(4)?), &format!("number {namespace}/{key}"))?;
                let released: String = q!("release_reservation")
                    .bind(namespace)
                    .bind(key)
                    .bind(&auth.now)
                    .fetch_one(&mut *tx)
                    .await?
                    .try_get(0)?;
                // The logic releases only live numbers; under the write lock nothing else
                // releases one in between.
                if released != auth.now {
                    return Err(internal(format!(
                        "number {namespace}/{key} was already released"
                    )));
                }
            }
            Change::Inbox {
                event,
                card,
                seq,
                kind,
                text,
            } => {
                let event_id = events
                    .get(*event)
                    .copied()
                    .ok_or_else(|| internal(format!("no event {event}")))?;
                let card = resolve(*card, &new_cards)?;
                in_project(card_project(tx, card).await?, &format!("card {card}"))?;
                q!("insert_inbox")
                    .bind(card)
                    .bind(event_id)
                    .bind(seq)
                    .bind(kind)
                    .bind(text)
                    .bind(&auth.now)
                    .execute(&mut *tx)
                    .await?;
            }
        }
    }
    if !receipt {
        return Ok(events);
    }
    q!("insert_receipt")
        .bind(&request.write_id)
        .bind(auth.project_id)
        .bind(identity.token_id)
        .bind(&identity.via)
        .bind(&request.request_hash)
        .bind(i64::from(decision.status))
        .bind(decision.response.to_string())
        .bind(&decision.claim_hash)
        .bind(&auth.now)
        .execute(&mut *tx)
        .await?;
    Ok(events)
}
