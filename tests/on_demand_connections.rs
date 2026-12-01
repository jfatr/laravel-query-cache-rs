//! Queries on connections opened with `DatabaseManager::connect` don't share cache entries.

mod common;

use common::*;
use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel_query_cache::CacheQuery;

async fn on_demand(rows: u32) -> laravel::Result<db::AnyConnection> {
    let mut config = ConnectionConfig::new("sqlite::memory:");
    config.max_connections = 1;
    let connection = db::manager().connect(config)?;
    connection
        .query("create table items (id integer primary key)")
        .unprepared()
        .await?;
    for _ in 0..rows {
        connection
            .query("insert into items default values")
            .unprepared()
            .await?;
    }
    Ok(connection)
}

#[laravel::test(app = sqlite)]
async fn two_on_demand_connections_keep_separate_entries() -> laravel::Result<()> {
    let first = on_demand(1).await?;
    let second = on_demand(3).await?;

    assert_eq!(first.table("items").count().await?, 1);
    assert_eq!(second.table("items").count().await?, 3);

    assert_eq!(first.table("items").cache_for(60).count().await?, 1);
    assert_eq!(second.table("items").cache_for(60).count().await?, 3);
    Ok(())
}
