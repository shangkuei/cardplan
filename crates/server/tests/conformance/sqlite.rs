//! The SQLite store: a database file on disk, migrated like `cardplan-server migrate` and
//! opened through the server's start path (WAL, foreign keys, busy timeout).

use super::backend::{Backend, Table};
use cardplan_server::app::plugins;
use cardplan_server::app::secret::Secret;
use cardplan_server::app::start;
use cardplan_server::app::write::App;
use cardplan_server::store::{AdminStore, SqliteStore};
use std::any::Any;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// How long the setup connection waits for the lock.
const SETUP_BUSY: Duration = Duration::from_secs(5);

pub struct SqliteFile {
    path: PathBuf,
    /// A connection of its own, for setup and the suite's checks.
    store: SqliteStore,
    /// Declared last: removes the database's folder once the pool above is dropped.
    _dir: Dir,
}

/// A folder removed on drop.
struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn new_path() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "cardplan-conformance-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("db.sqlite")
}

fn table(table: Table) -> &'static str {
    match table {
        Table::Card => "card",
        Table::Event => "event",
        Table::Inbox => "inbox_item",
        Table::Receipt => "write_receipt",
        Table::Index => "card_index",
    }
}

impl Backend for SqliteFile {
    type Store = SqliteStore;

    async fn create() -> Self {
        let path = new_path();
        // As `cardplan-server migrate` does.
        let store = SqliteStore::open(&path, SETUP_BUSY).await.unwrap();
        store.migrate().await.unwrap();
        let dir = Dir(path.parent().unwrap().to_owned());
        Self {
            path,
            store,
            _dir: dir,
        }
    }

    async fn start(&self, secret: Secret, busy: Duration) -> App<SqliteStore> {
        let app = start::sqlite(&self.path, busy, secret, plugins::enabled())
            .await
            .unwrap();
        // The database is in WAL mode (kept in the file, so set by whichever open came
        // first), and the start path's connections have foreign keys on.
        let mut conn = app.store().pool().acquire().await.unwrap();
        let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        let keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        assert_eq!((mode.as_str(), keys), ("wal", 1));
        drop(conn);
        app
    }

    fn store(&self) -> SqliteStore {
        self.store.clone()
    }

    async fn hold_write_lock(&self) -> Box<dyn Any + Send> {
        let mut held = self
            .store
            .pool()
            .begin_with("BEGIN IMMEDIATE")
            .await
            .unwrap();
        // A write, so the lock is surely taken.
        sqlx::query("INSERT INTO app_meta VALUES ('conformance', 'lock')")
            .execute(&mut *held)
            .await
            .unwrap();
        Box::new(held)
    }

    async fn fail_inserts(&self, which: Table) {
        let sql = format!(
            "CREATE TRIGGER fail_{name} BEFORE INSERT ON {name} BEGIN SELECT RAISE(ABORT, 'no'); END",
            name = table(which)
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(self.store.pool())
            .await
            .unwrap();
    }

    async fn count(&self, which: Table) -> i64 {
        let sql = format!("SELECT count(*) FROM {}", table(which));
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_one(self.store.pool())
            .await
            .unwrap()
    }
}
