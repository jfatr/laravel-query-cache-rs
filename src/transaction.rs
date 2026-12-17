//! Whether the current task runs inside a database transaction.

/// `true` while the current task is inside a database transaction or savepoint on any connection,
/// including one that has already rolled back but whose closure hasn't returned.
///
/// `db::observe_transaction` reads the current transaction frame without registering work, so
/// nothing outlives the check (laravel-rust 0.3 had no such call, and the check held a no-op
/// after-commit callback until the commit). It answers for every connection, as the check always
/// has; `db::in_transaction` would only answer for the default one.
pub(crate) fn in_transaction() -> bool {
    laravel::db::observe_transaction().is_some()
}
