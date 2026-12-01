//! Whether the current task runs inside a database transaction.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// `true` while the current task is inside a database transaction.
///
/// laravel-rust exports no "transaction level" query, so this asks the public
/// `db::after_commit`: outside a transaction it runs the callback right away, inside one it holds
/// the callback until the commit. A callback that hasn't run, or a registration that fails
/// because the transaction already rolled back, means a transaction is open.
///
/// The cost: laravel-rust 0.1.1 exports no way to ask without registering work, so inside a
/// transaction every cached run holds one no-op callback (and its context) in memory until the
/// commit. Bulk reads inside long transactions should use `dont_cache()`, which skips the check.
pub(crate) async fn in_transaction() -> bool {
    let ran = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&ran);
    let registered = laravel::db::after_commit(move || async move {
        flag.store(true, Ordering::SeqCst);
        Ok(())
    })
    .await;
    registered.is_err() || !ran.load(Ordering::SeqCst)
}
