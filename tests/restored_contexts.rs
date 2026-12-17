//! A context captured in a committed transaction on one connection, restored while a transaction
//! on another connection is still open, doesn't cache the open transaction's rows.

mod common;

use common::*;
use laravel::config::database::ConnectionConfig;
use laravel::context::Context;
use laravel::db;
use laravel_query_cache::CacheQuery;
use std::sync::{Mutex, PoisonError};

#[laravel::test(app = app)]
async fn a_committed_transaction_on_another_connection_hides_no_open_one() -> laravel::Result<()> {
    let mut config = ConnectionConfig::new("sqlite::memory:");
    config.max_connections = 1;
    db::manager().add_connection("secondary", config);
    let secondary = db::manager().connection("secondary")?;

    let captured = Mutex::new(None);
    let rolled_back: laravel::Result<()> = db::transaction(async |_tx| {
        db::table("posts")
            .insert(
                db::Values::new()
                    .set("user_id", 1)
                    .set("title", "Uncommitted")
                    .set("views", 0),
            )
            .await?;
        secondary
            .transaction(async |_tx| {
                *captured.lock().unwrap_or_else(PoisonError::into_inner) = Context::current();
                Ok(())
            })
            .await?;
        let context = captured
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .expect("a context");
        let seen = context
            .scope(async { Post::query().cached().count().await })
            .await?;
        assert_eq!(seen, 4, "the query joined the open transaction");
        Err(laravel::Error::msg(ROLL_BACK))
    })
    .await;
    assert_rolled_back(rolled_back);
    assert_eq!(
        Post::query().cached().count().await?,
        3,
        "the rolled-back row wasn't cached"
    );
    Ok(())
}

#[laravel::test(app = app)]
async fn a_committed_transaction_hides_no_open_one_on_another_manager() -> laravel::Result<()> {
    let mut config = ConnectionConfig::new("sqlite::memory:");
    config.max_connections = 1;
    let mut database = laravel::config::database::Database {
        default: "sidecar".to_owned(),
        ..Default::default()
    };
    database.connections.insert("sidecar".to_owned(), config);
    let sidecar =
        db::DatabaseManager::new(&database, env!("CARGO_MANIFEST_DIR")).connection("sidecar")?;
    sidecar
        .query("create table items (id integer primary key)")
        .unprepared()
        .await?;
    for _ in 0..3 {
        sidecar
            .query("insert into items default values")
            .unprepared()
            .await?;
    }
    let application = db::default_connection()?;

    let captured = Mutex::new(None);
    let rolled_back: laravel::Result<()> = sidecar
        .transaction(async |_tx| {
            sidecar
                .query("insert into items default values")
                .unprepared()
                .await?;
            application
                .transaction(async |_tx| {
                    *captured.lock().unwrap_or_else(PoisonError::into_inner) = Context::current();
                    Ok(())
                })
                .await?;
            let context = captured
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .expect("a context");
            let seen = context
                .scope(async { sidecar.table("items").cache_for(60).count().await })
                .await?;
            assert_eq!(seen, 4, "the query joined the open transaction");
            Err(laravel::Error::msg(ROLL_BACK))
        })
        .await;
    assert_rolled_back(rolled_back);
    assert_eq!(sidecar.table("items").count().await?, 3, "rolled back");
    assert_eq!(
        sidecar.table("items").cache_for(60).count().await?,
        3,
        "the rolled-back row wasn't cached"
    );
    Ok(())
}
