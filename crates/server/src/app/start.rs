//! Opening the database and building the app, as `cardplan-server serve` starts.

use super::plugins::{self, PluginError};
use super::secret::Secret;
use super::write::App;
use crate::store::{Reads, SqliteStore, StoreError};
use cardplan_core::module::CardModule;
use std::fmt;
use std::path::Path;
use std::time::Duration;

/// Why the app did not start.
#[derive(Debug)]
pub enum StartError {
    /// The database is missing or could not be opened or read.
    Store(StoreError),
    /// The plugins could not be registered.
    Plugins(PluginError),
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(e) => e.fmt(f),
            Self::Plugins(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for StartError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Store(e) => Some(e),
            Self::Plugins(e) => Some(e),
        }
    }
}

impl From<StoreError> for StartError {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}

impl From<PluginError> for StartError {
    fn from(e: PluginError) -> Self {
        Self::Plugins(e)
    }
}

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
/// schemas it stores (see [`plugins::registry`]).
pub async fn sqlite(
    db: &Path,
    busy_timeout: Duration,
    secret: Secret,
    plugins: Vec<Box<dyn CardModule>>,
) -> Result<App<SqliteStore>, StartError> {
    existing(db)?;
    let store = SqliteStore::open(db, busy_timeout).await?;
    // Plugins named like a stored data schema or field stop the start.
    let registry = plugins::registry(&store.read().await?, plugins).await?;
    Ok(App::with_registry(store, secret, registry))
}
