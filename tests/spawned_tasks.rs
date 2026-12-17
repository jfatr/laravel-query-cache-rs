//! A task spawned inside a transaction caches again once that transaction has committed.

mod common;

use common::*;
use laravel::db;
use laravel_query_cache::CacheQuery;
use std::sync::{Mutex, PoisonError};
use tokio::sync::oneshot;

/// Count the posts through the cache, delete one behind its back, and count again.
async fn count_around_a_silent_delete(
    committed: oneshot::Receiver<()>,
) -> laravel::Result<(u64, u64)> {
    let _ = committed.await;
    let count = || Post::query().cached();
    let first = count().count().await?;
    db::table("posts")
        .filter(db::col("id").eq(3))
        .delete()
        .await?;
    let second = count().count().await?;
    Ok((first, second))
}

#[laravel::test(app = app)]
async fn a_task_spawned_in_a_committed_transaction_caches() -> laravel::Result<()> {
    let (commit, committed) = oneshot::channel::<()>();
    let committed = Mutex::new(Some(committed));
    let task = db::transaction(async |_tx| {
        let committed = committed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .expect("one attempt");
        Ok(laravel::task::spawn(count_around_a_silent_delete(
            committed,
        )))
    })
    .await?;
    let _ = commit.send(());
    let (first, second) = task.await.expect("the task ran")?;
    assert_eq!(first, 3);
    assert_eq!(second, 3, "served from the cache after the commit");
    Ok(())
}
