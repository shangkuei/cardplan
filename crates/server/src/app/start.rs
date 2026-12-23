//! Opening the database and building the app, as `cardplan-server serve` starts.

use super::plugins;
use super::secret::Secret;
use super::write::App;
use crate::store::{Reads, SqliteStore, StoreError};
use cardplan_core::module::CardModule;
use std::path::Path;
use std::time::Duration;

/// Refuses a database path with no file, so a mistyped path is not created empty.
pub fn existing(db: &Path) -> Result<(), StoreError> {
    if db.is_file() {
        Ok(())
    } else {
        Err(StoreError::Internal(format!(
            "{} does not exist; run migrate first",
            db.display()
        )))
    }
}

/// The app over the existing SQLite database at `db`: opened with WAL, foreign keys and
/// `busy_timeout` (see [`SqliteStore::open`]), with `plugins` registered against the data
/// schemas it stores (see [`plugins::registry`]). A database behind this version's
/// migrations is refused: its cards would not read. The error is the store's or the
/// registry's own.
pub async fn sqlite(
    db: &Path,
    busy_timeout: Duration,
    secret: Secret,
    plugins: Vec<Box<dyn CardModule>>,
) -> Result<App<SqliteStore>, Box<dyn std::error::Error + Send + Sync>> {
    existing(db)?;
    let store = SqliteStore::open(db, busy_timeout).await?;
    store.check_migrated().await?;
    // Plugins named like a stored data schema or field stop the start.
    let registry = plugins::registry(&store.read().await?, plugins).await?;
    Ok(App::with_registry(store, secret, registry))
}
