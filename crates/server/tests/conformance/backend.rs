//! What a store must provide to run the suite. Each store implements [`Backend`] once;
//! the cases never name a store.

use cardplan_server::api::Store;
use cardplan_server::app::secret::Secret;
use cardplan_server::app::write::App;
use cardplan_server::store::AdminStore;
use std::any::Any;
use std::future::Future;
use std::time::Duration;

/// Tables the suite counts or breaks on purpose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Table {
    Card,
    Event,
    Inbox,
    Receipt,
    Index,
}

/// A store under test.
pub trait Backend: Sized + Send + Sync + 'static {
    /// The store the app runs on.
    type Store: Store + AdminStore + Clone + std::fmt::Debug;

    /// A new, empty store, set up the way the operator sets one up before the first start
    /// (for SQLite: `cardplan-server migrate` on a new file).
    fn create() -> impl Future<Output = Self> + Send;

    /// The app as the server starts it on this store, with `secret` and `busy` as the
    /// longest wait for the write lock. Called again for a restart.
    fn start(
        &self,
        secret: Secret,
        busy: Duration,
    ) -> impl Future<Output = App<Self::Store>> + Send;

    /// The store, for maintenance (bootstrap tokens, index rebuilds).
    fn store(&self) -> Self::Store;

    /// Takes the store's write lock and holds it until the returned guard is dropped.
    fn hold_write_lock(&self) -> impl Future<Output = Box<dyn Any + Send>> + Send;

    /// Makes every later insert into `table` fail inside the write's transaction.
    fn fail_inserts(&self, table: Table) -> impl Future<Output = ()> + Send;

    /// The number of rows in `table`.
    fn count(&self, table: Table) -> impl Future<Output = i64> + Send;
}
