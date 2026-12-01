//! Registered connections whose names differ only by an escaped character keep separate entries.

mod common;

use common::*;
use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel_query_cache::CacheQuery;

async fn registered(name: &str, rows: u32) -> laravel::Result<db::AnyConnection> {
    let mut config = ConnectionConfig::new("sqlite::memory:");
    config.max_connections = 1;
    db::manager().add_connection(name, config);
    let connection = db::manager().connection(name)?;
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
async fn connection_names_that_differ_by_an_escaped_character_keep_separate_entries()
-> laravel::Result<()> {
    let first = registered("report\nwest", 1).await?;
    let second = registered("reportnwest", 3).await?;

    assert_eq!(first.table("items").count().await?, 1);
    assert_eq!(second.table("items").count().await?, 3);

    assert_eq!(first.table("items").cache_for(60).count().await?, 1);
    assert_eq!(second.table("items").cache_for(60).count().await?, 3);
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn the_default_connection_by_name_and_by_default_shares_a_key() -> laravel::Result<()> {
    let name = laravel::db::manager().default_connection_name();
    let by_default = laravel::db::table("posts")
        .cache_for(60)
        .plain_cache_key("count")?;
    let by_name = laravel::db::connection(&name)?
        .table("posts")
        .cache_for(60)
        .plain_cache_key("count")?;
    assert_eq!(by_default, by_name);
    Ok(())
}
