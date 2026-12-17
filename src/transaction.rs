//! Whether the current task runs inside a database transaction.

use laravel::db::{TransactionOutcome, observe_transaction};

/// `true` while the current task's queries may read rows that a transaction hasn't committed, on
/// any connection: inside a transaction or savepoint still open (a released savepoint stays open
/// until the outermost transaction commits), or one that rolled back or ended unknown but whose
/// closure hasn't returned.
///
/// `db::observe_transaction` reads the current transaction frame without registering work, so
/// nothing outlives the check (laravel-rust 0.3 had no such call, and the check held a no-op
/// after-commit callback until the commit). Without a frame no connection can join a transaction,
/// so the common case costs one lookup.
///
/// A task spawned inside a transaction, or a context restored from one, keeps observing that
/// frame after it ends. Once it has committed its rows are everyone's, but the observer answers
/// only for that frame's connection, while a transaction on another connection may still be open
/// in the same task. So a committed frame asks every registered connection, as the framework's
/// own queries do, whether it joins an open transaction here. `db::in_transaction` alone wouldn't
/// do: it only answers for the default connection. A query built on a connection handle
/// (`on_a_handle`) may use one from a `DatabaseManager` the registry doesn't list, and
/// laravel-rust doesn't let the query's handle be asked, so it counts as inside.
pub(crate) fn in_transaction(on_a_handle: bool) -> bool {
    match observe_transaction() {
        None => false,
        Some(observer) if observer.outcome() != Some(TransactionOutcome::Committed) => true,
        Some(_) if on_a_handle => true,
        Some(_) => {
            let manager = laravel::db::manager();
            manager.connection_names().iter().any(|name| {
                manager
                    .connection(name)
                    .is_ok_and(|connection| connection.in_transaction())
            })
        }
    }
}
