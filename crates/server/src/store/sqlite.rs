//! SQLite store.

use super::{
    AdminStore, CardEvent, CardGroup, CardHead, DecisionRow, Edge, InboxRow, IndexRow,
    MilestoneRow, PlanDecision, PlanDetail, PlanFinding, PlanMilestone, PlanRow, PlanWorkflowRows,
    ProjectRow, ProjectSchemas, ReadStore, Reads, RecentEvent, ReservationRow, SchemaRow, Section,
    StoreError, Target, TokenRow, WorkflowRows, index_rows,
};
use serde_json::Value;
use sqlx::pool::PoolConnection;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteRow,
    SqliteSynchronous,
};
use sqlx::{Connection, Row, Sqlite, SqliteConnection, Transaction};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, MutexGuard};

/// The least time to wait for a pool connection, whether for a free one or for opening a new
/// one. Kept apart from the lock wait, so a short busy timeout does not cut a slow open short.
const MIN_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5);

/// The most pooled connections. A read request holds one connection, with its read
/// transaction (a WAL snapshot), from its token check until its answer is built, and a
/// write takes one for its token check and then one for the write, so this bounds the
/// requests served at once; the rest wait up to the acquire timeout and then answer
/// `busy`. SQLite runs one writer at a time whatever the pool size. A checkpoint can
/// restart the WAL only once no read holds an older snapshot, so a request's read must
/// stay short: a long-running read does not belong in a request.
pub const MAX_CONNECTIONS: u32 = 16;

/// A pooled connection in its store's write turn, from [`SqliteStore::write_slot`].
pub(super) struct WriteSlot<'a> {
    pub(super) conn: PoolConnection<Sqlite>,
    _turn: MutexGuard<'a, ()>,
}

/// A store backed by one SQLite file.
#[derive(Clone, Debug)]
pub struct SqliteStore {
    pub(super) pool: SqlitePool,
    /// Write transactions of this store (and its clones), `execute` and `rebuild_index`,
    /// take this in turn before SQLite's write lock, in the order they asked: SQLite's own
    /// lock wait polls with growing sleeps, so a write that has waited a while can be
    /// overtaken and stall for tens of milliseconds. A new write transaction must take it
    /// too. `migrate` and `bootstrap_token` run from the command line, and writers in other
    /// processes meet only SQLite's lock wait.
    writer: Arc<Mutex<()>>,
    busy_timeout: Duration,
}

impl SqliteStore {
    /// Opens (creating if missing) the database at `path` with WAL, foreign keys and the
    /// given busy timeout on every connection. Waiting for a pool connection (a free one, or
    /// opening a new one) takes the busy timeout too, but never less than five seconds. The
    /// pool holds up to [`MAX_CONNECTIONS`].
    pub async fn open(path: &Path, busy_timeout: Duration) -> Result<Self, StoreError> {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(true)
            .busy_timeout(busy_timeout);
        let pool = SqlitePoolOptions::new()
            .max_connections(MAX_CONNECTIONS)
            .acquire_timeout(busy_timeout.max(MIN_ACQUIRE_TIMEOUT))
            .connect_with(options)
            .await
            .map_err(db)?;
        Ok(Self {
            pool,
            writer: Arc::default(),
            busy_timeout,
        })
    }

    /// Refuses a database that some migration of this version has not run on.
    pub async fn check_migrated(&self) -> Result<(), StoreError> {
        // An empty database has no table of them.
        let unread = |e: sqlx::Error| StoreError::Internal(format!("{e} (has migrate run?)"));
        let applied: Vec<i64> = q!("applied_migrations")
            .fetch_all(&self.pool)
            .await
            .map_err(unread)?
            .iter()
            .map(|row| row.try_get(0).map_err(db))
            .collect::<Result<_, _>>()?;
        match MIGRATIONS.iter().find(|m| !applied.contains(&m.version)) {
            None => Ok(()),
            Some(m) => Err(StoreError::Internal(format!(
                "migration {} ({}) has not run; run migrate first",
                m.version, m.description
            ))),
        }
    }

    /// Takes a pooled connection, then this store's turn to write, waiting up to the busy
    /// timeout for the turn. SQLite's own lock wait (for writers of other processes) then
    /// still uses the full busy timeout. End the write transaction on the slot's
    /// connection, then pass the slot to [`Self::end_write`]. The connection comes first so
    /// that a write waiting for one does not hold up the writes behind it; writes take the
    /// turn in the order they got their connection.
    pub(super) async fn write_slot(&self) -> Result<WriteSlot<'_>, StoreError> {
        let conn = self.pool.acquire().await.map_err(db)?;
        let turn = tokio::time::timeout(self.busy_timeout, self.writer.lock())
            .await
            .map_err(|_| StoreError::Busy)?;
        Ok(WriteSlot { conn, _turn: turn })
    }

    /// Ends a write slot: `clean` says its transaction ended (a failed commit or rollback
    /// leaves it unknown). An unclean connection is closed, before the turn passes on,
    /// instead of going back to the pool. A write cancelled mid-transaction (a client that
    /// went away) passes the turn on at once while its rollback is still queued; the next
    /// write then meets SQLite's own lock wait for that moment.
    pub(super) async fn end_write(&self, slot: WriteSlot<'_>, clean: bool) {
        let WriteSlot { conn, _turn } = slot;
        if !clean {
            // A failed close leaves nothing more to do: the connection is gone either way.
            let _ = conn.close().await;
        }
    }

    /// The connection pool. A write transaction through it skips the store's write turn.
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }
}

/// One read transaction on one pooled connection: every query it runs sees the same
/// state of the store. Dropping it ends the transaction and returns the connection.
#[derive(Debug)]
pub struct SqliteRead {
    // Not re-entrant: a method holding the guard must not call another method of `self`.
    tx: Mutex<Transaction<'static, Sqlite>>,
}

impl Reads for SqliteStore {
    type Read = SqliteRead;

    async fn read(&self) -> Result<SqliteRead, StoreError> {
        let tx = self.pool.begin().await.map_err(db)?;
        Ok(SqliteRead { tx: Mutex::new(tx) })
    }
}

/// Maps a driver error: lock waits and pool connection waits that ran out are busy, the rest
/// internal.
pub(super) fn db(e: sqlx::Error) -> StoreError {
    if matches!(e, sqlx::Error::PoolTimedOut) {
        return StoreError::Busy;
    }
    if let sqlx::Error::Database(d) = &e {
        let code = d.code().and_then(|c| c.parse::<i32>().ok()).unwrap_or(0);
        // SQLITE_BUSY with its extended codes.
        if code & 0xff == 5 {
            return StoreError::Busy;
        }
    }
    StoreError::Internal(e.to_string())
}

fn internal(e: impl std::fmt::Display) -> StoreError {
    StoreError::Internal(e.to_string())
}

pub(super) fn head(row: &SqliteRow) -> Result<CardHead, StoreError> {
    let fields: String = row.try_get(4).map_err(db)?;
    Ok(CardHead {
        id: row.try_get(0).map_err(db)?,
        code: row.try_get(1).map_err(db)?,
        title: row.try_get(2).map_err(db)?,
        title_v: row.try_get(3).map_err(db)?,
        fields: serde_json::from_str(&fields).map_err(internal)?,
        project_id: row.try_get(5).map_err(db)?,
        plan_id: row.try_get(6).map_err(db)?,
        type_name: row.try_get(7).map_err(db)?,
        state: row.try_get(8).map_err(db)?,
        class: row.try_get(9).map_err(db)?,
        archived: row.try_get(10).map_err(db)?,
        decides: row.try_get(11).map_err(db)?,
    })
}

/// Replaces a card's rows in the derived index with those computed from its fields.
pub(super) async fn write_index(
    conn: &mut SqliteConnection,
    card_id: i64,
    fields: &Value,
    indexed: &[String],
) -> Result<(), StoreError> {
    q!("delete_index")
        .bind(card_id)
        .execute(&mut *conn)
        .await
        .map_err(db)?;
    for row in index_rows(fields, indexed) {
        q!("insert_index")
            .bind(card_id)
            .bind(&row.path)
            .bind(&row.value)
            .execute(&mut *conn)
            .await
            .map_err(db)?;
    }
    Ok(())
}

/// Link edges reachable from `from` through the derived index, within its project.
pub(super) async fn reachable(
    conn: &mut SqliteConnection,
    from: i64,
) -> Result<Vec<Edge>, StoreError> {
    let rows = q!("reachable")
        .bind(from)
        .fetch_all(&mut *conn)
        .await
        .map_err(db)?;
    rows.iter()
        .map(|row| {
            Ok(Edge {
                from: row.try_get(0).map_err(db)?,
                to: row.try_get(1).map_err(db)?,
                kind: row.try_get(2).map_err(db)?,
            })
        })
        .collect()
}

/// Which tokens to read.
pub(super) enum Tokens<'a> {
    All,
    Id(i64),
    Hash(&'a [u8]),
}

/// Tokens with their bindings, valid and expired as of `now` (a stored time, or `now`
/// for the database clock).
pub(super) async fn token_rows(
    conn: &mut SqliteConnection,
    which: Tokens<'_>,
    now: &str,
) -> Result<Vec<TokenRow>, StoreError> {
    let query = match which {
        Tokens::All => q!("tokens_all").bind(now),
        Tokens::Id(id) => q!("tokens_id").bind(now).bind(id),
        Tokens::Hash(hash) => q!("tokens_hash").bind(now).bind(hash),
    };
    let rows = query.fetch_all(&mut *conn).await.map_err(db)?;
    let mut tokens = Vec::with_capacity(rows.len());
    for row in &rows {
        let id: i64 = row.try_get(0).map_err(db)?;
        let targets = q!("token_targets")
            .bind(id)
            .fetch_all(&mut *conn)
            .await
            .map_err(db)?
            .iter()
            .map(|r| {
                Ok(Target {
                    project: r.try_get(0)?,
                    plan: r.try_get(1)?,
                })
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(db)?;
        tokens.push(TokenRow {
            id,
            actor: row.try_get(1).map_err(db)?,
            scope: row.try_get(2).map_err(db)?,
            expires_at: row.try_get(3).map_err(db)?,
            revoked_at: row.try_get(4).map_err(db)?,
            created_at: row.try_get(5).map_err(db)?,
            targets,
            valid: row.try_get(6).map_err(db)?,
            expired: row.try_get(7).map_err(db)?,
        });
    }
    Ok(tokens)
}

/// The rows of `query` as pairs of text columns.
async fn pairs(
    query: sqlx::query::Query<'_, sqlx::Sqlite, sqlx::sqlite::SqliteArguments>,
    conn: &mut sqlx::SqliteConnection,
) -> Result<Vec<(String, String)>, StoreError> {
    query
        .fetch_all(conn)
        .await
        .map_err(db)?
        .iter()
        .map(|r| Ok((r.try_get(0)?, r.try_get(1)?)))
        .collect::<Result<_, sqlx::Error>>()
        .map_err(db)
}

/// A plan from the first nine columns of `plans_all` or `plan_full`.
fn plan_row(row: &SqliteRow) -> Result<PlanRow, sqlx::Error> {
    Ok(PlanRow {
        id: row.try_get(0)?,
        project: row.try_get(1)?,
        slug: row.try_get(2)?,
        title: row.try_get(3)?,
        workflows: serde_json::from_str(row.try_get(4)?)
            .map_err(|e| sqlx::Error::Decode(Box::new(e)))?,
        status: row.try_get(5)?,
        version: row.try_get(6)?,
        created_at: row.try_get(7)?,
        updated_at: row.try_get(8)?,
    })
}

/// The card at columns `id`, `id + 1` (code) and `id + 2` (plan) of `r`.
fn card_row(r: &SqliteRow, id: usize) -> Result<Option<super::CardRow>, sqlx::Error> {
    let Some(card) = r.try_get::<Option<i64>, _>(id)? else {
        return Ok(None);
    };
    let head = match r.try_get::<Option<String>, _>(id + 1)? {
        Some(code) => Some((code, r.try_get(id + 2)?)),
        None => None,
    };
    Ok(Some((card, head)))
}

/// Every milestone of the plan `plan`, in the order they were added, read on `conn`.
pub(super) async fn plan_milestones(
    conn: &mut SqliteConnection,
    plan: i64,
) -> Result<Vec<PlanMilestone>, StoreError> {
    let mut list = q!("plan_milestones")
        .bind(plan)
        .fetch_all(&mut *conn)
        .await
        .map_err(db)?
        .iter()
        .map(|r| {
            Ok(PlanMilestone {
                id: r.try_get(0)?,
                code: r.try_get(1)?,
                title: r.try_get(2)?,
                body: r.try_get(3)?,
                lane: r.try_get(4)?,
                deps: Vec::new(),
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(db)?;
    for r in q!("plan_milestone_deps")
        .bind(plan)
        .fetch_all(&mut *conn)
        .await
        .map_err(db)?
    {
        let milestone: i64 = r.try_get(0).map_err(db)?;
        let dep = card_row(&r, 1)
            .map_err(db)?
            .ok_or_else(|| StoreError::Internal("a milestone dep without a card".into()))?;
        if let Some(m) = list.iter_mut().find(|m| m.id == milestone) {
            m.deps.push(dep);
        }
    }
    Ok(list)
}

/// Every finding of the plan `plan`, by number, read on `conn`.
pub(super) async fn plan_findings(
    conn: &mut SqliteConnection,
    plan: i64,
) -> Result<Vec<PlanFinding>, StoreError> {
    q!("plan_findings")
        .bind(plan)
        .fetch_all(&mut *conn)
        .await
        .map_err(db)?
        .iter()
        .map(|r| {
            Ok(PlanFinding {
                id: r.try_get(0)?,
                ord: r.try_get(1)?,
                item: r.try_get(2)?,
                result: r.try_get(3)?,
                said: r.try_get(4)?,
                card: card_row(r, 5)?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(db)
}

/// Every group with its projects, by dimension, order and id, read on `conn`.
pub(super) async fn groups(conn: &mut SqliteConnection) -> Result<Vec<CardGroup>, StoreError> {
    let mut list = q!("groups_all")
        .fetch_all(&mut *conn)
        .await
        .map_err(db)?
        .iter()
        .map(|r| {
            Ok(CardGroup {
                id: r.try_get(0)?,
                dimension: r.try_get(1)?,
                key: r.try_get(2)?,
                title: r.try_get(3)?,
                body: r.try_get(4)?,
                ord: r.try_get(5)?,
                starts_on: r.try_get(6)?,
                ends_on: r.try_get(7)?,
                closed_at: r.try_get(8)?,
                version: r.try_get(9)?,
                projects: Vec::new(),
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(db)?;
    let mut projects: HashMap<i64, Vec<(i64, String)>> = HashMap::new();
    for r in q!("group_projects_all")
        .fetch_all(&mut *conn)
        .await
        .map_err(db)?
    {
        projects
            .entry(r.try_get(0).map_err(db)?)
            .or_default()
            .push((r.try_get(1).map_err(db)?, r.try_get(2).map_err(db)?));
    }
    for g in &mut list {
        g.projects = projects.remove(&g.id).unwrap_or_default();
    }
    Ok(list)
}

/// Every decision of the plan `plan`, by number, read on `conn`.
pub(super) async fn plan_decisions(
    conn: &mut SqliteConnection,
    plan: i64,
) -> Result<Vec<PlanDecision>, StoreError> {
    q!("plan_decisions")
        .bind(plan)
        .fetch_all(&mut *conn)
        .await
        .map_err(db)?
        .iter()
        .map(|r| {
            Ok(PlanDecision {
                id: r.try_get(0)?,
                ord: r.try_get(1)?,
                title: r.try_get(2)?,
                body: r.try_get(3)?,
                decided_at: r.try_get(4)?,
                reference: r.try_get(5)?,
                card: r.try_get(6)?,
                reopened: r.try_get(7)?,
                superseded_by: r.try_get(8)?,
                card_head: match r.try_get::<Option<String>, _>(9)? {
                    Some(code) => Some((code, r.try_get(10)?)),
                    None => None,
                },
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(db)
}

/// The plan `plan` with its lanes, phases, links, milestones and decisions, read on `conn`.
pub(super) async fn plan_detail(
    conn: &mut SqliteConnection,
    plan: i64,
) -> Result<Option<PlanDetail>, StoreError> {
    let Some(row) = q!("plan_full")
        .bind(plan)
        .fetch_optional(&mut *conn)
        .await
        .map_err(db)?
    else {
        return Ok(None);
    };
    let sections = |rows: Vec<SqliteRow>| {
        rows.iter()
            .map(|r| {
                Ok(Section {
                    key: r.try_get(0)?,
                    title: r.try_get(1)?,
                    note: r.try_get(2)?,
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()
            .map_err(db)
    };
    let lanes = sections(
        q!("lanes_full")
            .bind(plan)
            .fetch_all(&mut *conn)
            .await
            .map_err(db)?,
    )?;
    let phases = sections(
        q!("phases_full")
            .bind(plan)
            .fetch_all(&mut *conn)
            .await
            .map_err(db)?,
    )?;
    let links = pairs(q!("plan_links").bind(plan), &mut *conn).await?;
    let milestones = q!("milestones_of_plan")
        .bind(plan)
        .fetch_all(&mut *conn)
        .await
        .map_err(db)?
        .iter()
        .map(|r| {
            let deps: String = r.try_get(4).map_err(db)?;
            let mut deps: Vec<i64> = serde_json::from_str(&deps)
                .map_err(|e| internal(format!("milestone deps: {e}")))?;
            // An aggregate need not keep a subquery's order.
            deps.sort_unstable();
            Ok(MilestoneRow {
                code: r.try_get(0).map_err(db)?,
                title: r.try_get(1).map_err(db)?,
                body: r.try_get(2).map_err(db)?,
                lane: r.try_get(3).map_err(db)?,
                deps,
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;
    let decisions = q!("decisions_full")
        .bind(plan)
        .fetch_all(&mut *conn)
        .await
        .map_err(db)?
        .iter()
        .map(|r| {
            Ok(DecisionRow {
                title: r.try_get(0)?,
                body: r.try_get(1)?,
                decided_at: r.try_get(2)?,
                reference: r.try_get(3)?,
                card: r.try_get(4)?,
                reopened: r.try_get(5)?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(db)?;
    let detail = (|| {
        Ok::<_, sqlx::Error>(PlanDetail {
            row: plan_row(&row)?,
            kicker: row.try_get(9)?,
            lede: row.try_get(10)?,
            revision: row.try_get(11)?,
            lane_label: row.try_get(12)?,
            preamble: row.try_get(13)?,
            op_preamble: row.try_get(14)?,
            project_id: row.try_get(15)?,
            lanes,
            phases,
            links,
            milestones,
            decisions,
        })
    })()
    .map_err(db)?;
    Ok(Some(detail))
}

impl ReadStore for SqliteRead {
    async fn projects(&self) -> Result<Vec<ProjectRow>, StoreError> {
        let rows = q!("projects_all")
            .fetch_all(&mut **self.tx.lock().await)
            .await
            .map_err(db)?;
        rows.iter()
            .map(|row| {
                Ok(ProjectRow {
                    id: row.try_get(0)?,
                    slug: row.try_get(1)?,
                    name: row.try_get(2)?,
                    repo: row.try_get(3)?,
                    created_at: row.try_get(4)?,
                })
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(db)
    }

    async fn schemas(&self, project: &str) -> Result<Option<ProjectSchemas>, StoreError> {
        let mut guard = self.tx.lock().await;
        let tx: &mut SqliteConnection = &mut guard;
        let Some(row) = q!("project_by_slug")
            .bind(project)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db)?
        else {
            return Ok(None);
        };
        let id: i64 = row.try_get(0).map_err(db)?;
        let plans = q!("plans_of_project")
            .bind(id)
            .fetch_all(&mut *tx)
            .await
            .map_err(db)?
            .iter()
            .map(|r| Ok((r.try_get(0)?, r.try_get(1)?)))
            .collect::<Result<_, sqlx::Error>>()
            .map_err(db)?;
        let rows = q!("schemas_of_project")
            .bind(id)
            .fetch_all(&mut *tx)
            .await
            .map_err(db)?
            .iter()
            .map(|r| {
                let body: String = r.try_get(2).map_err(db)?;
                Ok(SchemaRow {
                    name: r.try_get(0).map_err(db)?,
                    plan_id: r.try_get(1).map_err(db)?,
                    body: serde_json::from_str(&body).map_err(internal)?,
                    version: r.try_get(3).map_err(db)?,
                })
            })
            .collect::<Result<_, StoreError>>()?;
        Ok(Some(ProjectSchemas { plans, rows }))
    }

    async fn plans(&self, project: Option<&str>) -> Result<Vec<PlanRow>, StoreError> {
        let rows = q!("plans_all")
            .bind(project)
            .fetch_all(&mut **self.tx.lock().await)
            .await
            .map_err(db)?;
        rows.iter()
            .map(plan_row)
            .collect::<Result<_, sqlx::Error>>()
            .map_err(db)
    }

    async fn tokens(&self) -> Result<Vec<TokenRow>, StoreError> {
        token_rows(&mut **self.tx.lock().await, Tokens::All, "now").await
    }

    async fn token_by_hash(&self, hash: &[u8]) -> Result<Option<TokenRow>, StoreError> {
        Ok(
            token_rows(&mut **self.tx.lock().await, Tokens::Hash(hash), "now")
                .await?
                .pop(),
        )
    }

    async fn card(&self, project: &str, code: &str) -> Result<Option<CardHead>, StoreError> {
        let row = q!("card_by_code")
            .bind(project)
            .bind(code)
            .fetch_optional(&mut **self.tx.lock().await)
            .await
            .map_err(db)?;
        row.as_ref().map(head).transpose()
    }

    async fn plan_cards(
        &self,
        plan: i64,
        state: Option<&str>,
        type_name: Option<&str>,
        index: &[(String, String)],
    ) -> Result<Vec<CardHead>, StoreError> {
        let index = serde_json::to_string(index).map_err(internal)?;
        let rows = q!("cards_of_plan")
            .bind(plan)
            .bind(state)
            .bind(type_name)
            .bind(index)
            .fetch_all(&mut **self.tx.lock().await)
            .await
            .map_err(db)?;
        rows.iter().map(head).collect()
    }

    async fn cards_by_ids(&self, project: i64, ids: &[i64]) -> Result<Vec<CardHead>, StoreError> {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let ids = serde_json::to_string(ids).map_err(internal)?;
        let rows = q!("cards_by_ids")
            .bind(ids)
            .bind(project)
            .fetch_all(&mut **self.tx.lock().await)
            .await
            .map_err(db)?;
        rows.iter().map(head).collect()
    }

    async fn valid_decision(&self, card: i64) -> Result<bool, StoreError> {
        q!("valid_decision")
            .bind(card)
            .fetch_one(&mut **self.tx.lock().await)
            .await
            .map_err(db)?
            .try_get(0)
            .map_err(db)
    }

    async fn incoming(&self, to: i64) -> Result<Vec<Edge>, StoreError> {
        let rows = q!("incoming")
            .bind(to)
            .fetch_all(&mut **self.tx.lock().await)
            .await
            .map_err(db)?;
        rows.iter()
            .map(|row| {
                Ok(Edge {
                    from: row.try_get(0).map_err(db)?,
                    to: row.try_get(1).map_err(db)?,
                    kind: row.try_get(2).map_err(db)?,
                })
            })
            .collect()
    }

    async fn reachable(&self, from: i64) -> Result<Vec<Edge>, StoreError> {
        reachable(&mut **self.tx.lock().await, from).await
    }

    async fn workflows(&self, plan: i64) -> Result<PlanWorkflowRows, StoreError> {
        super::sqlite_write::read_workflows(&mut **self.tx.lock().await, plan).await
    }

    async fn project_workflows(&self, project: i64) -> Result<Vec<WorkflowRows>, StoreError> {
        super::sqlite_write::read_project_workflows(&mut **self.tx.lock().await, project).await
    }

    async fn preambles(&self, plan: i64) -> Result<(Option<String>, Option<String>), StoreError> {
        let row = q!("plan_preambles")
            .bind(plan)
            .fetch_optional(&mut **self.tx.lock().await)
            .await
            .map_err(db)?
            .ok_or_else(|| internal(format!("no plan {plan}")))?;
        Ok((row.try_get(0).map_err(db)?, row.try_get(1).map_err(db)?))
    }

    async fn decisions(&self, plan: i64) -> Result<Vec<(String, String)>, StoreError> {
        pairs(
            q!("decisions_of_plan").bind(plan),
            &mut **self.tx.lock().await,
        )
        .await
    }

    async fn plan_detail(&self, plan: i64) -> Result<Option<PlanDetail>, StoreError> {
        plan_detail(&mut **self.tx.lock().await, plan).await
    }

    async fn plan_decisions(&self, plan: i64) -> Result<Vec<PlanDecision>, StoreError> {
        plan_decisions(&mut **self.tx.lock().await, plan).await
    }

    async fn plan_milestones(&self, plan: i64) -> Result<Vec<PlanMilestone>, StoreError> {
        plan_milestones(&mut **self.tx.lock().await, plan).await
    }

    async fn groups(&self) -> Result<Vec<CardGroup>, StoreError> {
        groups(&mut **self.tx.lock().await).await
    }

    async fn plan_findings(&self, plan: i64) -> Result<Vec<PlanFinding>, StoreError> {
        plan_findings(&mut **self.tx.lock().await, plan).await
    }

    async fn lanes(&self, plan: i64) -> Result<Vec<String>, StoreError> {
        q!("lanes_of_plan")
            .bind(plan)
            .fetch_all(&mut **self.tx.lock().await)
            .await
            .map_err(db)?
            .iter()
            .map(|r| r.try_get(0))
            .collect::<Result<_, sqlx::Error>>()
            .map_err(db)
    }

    async fn inbox(&self) -> Result<Vec<InboxRow>, StoreError> {
        q!("inbox_open")
            .fetch_all(&mut **self.tx.lock().await)
            .await
            .map_err(db)?
            .iter()
            .map(|r| {
                Ok(InboxRow {
                    id: r.try_get(0)?,
                    kind: r.try_get(1)?,
                    text: r.try_get(2)?,
                    created_at: r.try_get(3)?,
                    code: r.try_get(4)?,
                    title: r.try_get(5)?,
                    project: r.try_get(6)?,
                    plan: r.try_get(7)?,
                    pr: r.try_get(8)?,
                    note: r.try_get(9)?,
                })
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(db)
    }

    async fn recent_events(&self, limit: i64) -> Result<Vec<RecentEvent>, StoreError> {
        q!("recent_events")
            .bind(limit)
            .fetch_all(&mut **self.tx.lock().await)
            .await
            .map_err(db)?
            .iter()
            .map(|r| {
                Ok(RecentEvent {
                    id: r.try_get(0)?,
                    kind: r.try_get(1)?,
                    created_at: r.try_get(2)?,
                    actor: r.try_get(3)?,
                    via: r.try_get(4)?,
                    project: r.try_get(5)?,
                    plan: r.try_get(6)?,
                    code: r.try_get(7)?,
                    title: r.try_get(8)?,
                    from_state: r.try_get(9)?,
                    to_state: r.try_get(10)?,
                    note: r.try_get(11)?,
                })
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(db)
    }

    async fn card_events(&self, card: i64, limit: i64) -> Result<Vec<CardEvent>, StoreError> {
        q!("card_events")
            .bind(card)
            .bind(limit)
            .fetch_all(&mut **self.tx.lock().await)
            .await
            .map_err(db)?
            .iter()
            .map(|r| {
                Ok(CardEvent {
                    id: r.try_get(0)?,
                    kind: r.try_get(1)?,
                    created_at: r.try_get(2)?,
                    actor: r.try_get(3)?,
                    via: r.try_get(4)?,
                    from_state: r.try_get(5)?,
                    to_state: r.try_get(6)?,
                    note: r.try_get(7)?,
                    pr: r.try_get(8)?,
                    op: r.try_get(9)?,
                })
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(db)
    }

    async fn reserved(&self, card: i64) -> Result<Vec<(String, String)>, StoreError> {
        pairs(
            q!("reserved_of_card").bind(card),
            &mut **self.tx.lock().await,
        )
        .await
    }

    async fn reservations(
        &self,
        namespace: Option<&str>,
        card: Option<(&str, &str)>,
    ) -> Result<Vec<ReservationRow>, StoreError> {
        q!("reservations_all")
            .bind(namespace)
            .bind(card.map(|(project, _)| project))
            .bind(card.map(|(_, code)| code))
            .fetch_all(&mut **self.tx.lock().await)
            .await
            .map_err(db)?
            .iter()
            .map(|r| {
                Ok(ReservationRow {
                    namespace: r.try_get(0)?,
                    value: r.try_get(1)?,
                    project: r.try_get(2)?,
                    plan: r.try_get(3)?,
                    code: r.try_get(4)?,
                    reserved_at: r.try_get(5)?,
                    released_at: r.try_get(6)?,
                })
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(db)
    }

    async fn index_of(&self, card_id: i64) -> Result<Vec<IndexRow>, StoreError> {
        let rows = q!("index_of")
            .bind(card_id)
            .fetch_all(&mut **self.tx.lock().await)
            .await
            .map_err(db)?;
        rows.iter()
            .map(|row| {
                Ok(IndexRow {
                    path: row.try_get(0).map_err(db)?,
                    value: row.try_get(1).map_err(db)?,
                })
            })
            .collect()
    }
}

static MIGRATIONS: sqlx::migrate::Migrator = sqlx::migrate!("../../migrations/sqlite");

impl AdminStore for SqliteStore {
    async fn migrate(&self) -> Result<bool, StoreError> {
        MIGRATIONS.run(&self.pool).await.map_err(|e| match e {
            sqlx::migrate::MigrateError::Execute(e)
            | sqlx::migrate::MigrateError::ExecuteMigration(e, _) => db(e),
            e => internal(e),
        })?;
        let row = q!("rebuild_pending")
            .fetch_one(&self.pool)
            .await
            .map_err(db)?;
        row.try_get(0).map_err(db)
    }

    async fn bootstrap_token(&self, actor: &str, hash: &[u8]) -> Result<i64, StoreError> {
        let row = q!("insert_token")
            .bind(actor)
            .bind(hash)
            .fetch_one(&self.pool)
            .await
            .map_err(db)?;
        row.try_get(0).map_err(db)
    }

    async fn rebuild_index(
        &self,
        indexed: &(dyn Fn(&CardHead) -> Vec<String> + Sync),
    ) -> Result<(), StoreError> {
        let mut slot = self.write_slot().await?;
        let (rebuilt, clean) = rebuild(&mut slot.conn, indexed).await;
        self.end_write(slot, clean).await;
        rebuilt
    }
}

/// Rewrites every card's index rows in one transaction, rolled back (and waited for) on
/// failure; also says whether the transaction ended cleanly.
async fn rebuild(
    conn: &mut SqliteConnection,
    indexed: &(dyn Fn(&CardHead) -> Vec<String> + Sync),
) -> (Result<(), StoreError>, bool) {
    let mut tx = match conn.begin_with("BEGIN IMMEDIATE").await {
        Ok(tx) => tx,
        // No transaction opened, so the connection is clean.
        Err(e) => return (Err(db(e)), true),
    };
    let rewrite = async |tx: &mut SqliteConnection| {
        let cards = q!("cards_all")
            .fetch_all(&mut *tx)
            .await
            .map_err(db)?
            .iter()
            .map(head)
            .collect::<Result<Vec<_>, _>>()?;
        q!("index_clear").execute(&mut *tx).await.map_err(db)?;
        for card in &cards {
            write_index(tx, card.id, &card.fields, &indexed(card)).await?;
        }
        q!("rebuild_clear").execute(&mut *tx).await.map_err(db)
    };
    match rewrite(&mut tx).await {
        Ok(_) => match tx.commit().await {
            Ok(()) => (Ok(()), true),
            Err(e) => (Err(db(e)), false),
        },
        Err(e) => {
            let clean = tx.rollback().await.is_ok();
            (Err(e), clean)
        }
    }
}
