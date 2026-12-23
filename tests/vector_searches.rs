//! Vector searches by text: the framework embeds the text when the query runs, so the key must hold
//! the text itself. Compiling the key needs no server, only a driver that supports vectors.
#![cfg(feature = "database-postgres")]

mod common;

use common::*;
use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel_query_cache::{CacheQuery, CachedQuery};

/// A search of a table on a PostgreSQL connection that's never opened.
fn search(text: &str) -> laravel::Result<CachedQuery> {
    db::manager().add_connection(
        "vectors",
        ConnectionConfig::new("postgres://nobody@127.0.0.1:1/none"),
    );
    Ok(db::connection("vectors")?
        .table("documents")
        .similar_to("embedding", text, 0.5)
        .cache_for(60))
}

#[laravel::test(app = app)]
async fn searches_for_different_texts_have_different_keys() -> laravel::Result<()> {
    let wine = search("wine")?;
    assert_ne!(
        wine.plain_cache_key("get")?,
        search("beer")?.plain_cache_key("get")?
    );
    assert_ne!(
        wine.cache_key("get").await?,
        search("beer")?.cache_key("get").await?
    );
    // The same text is the same query, and a text can't pass for the end of the list.
    assert_eq!(
        wine.cache_key("get").await?,
        search("wine")?.cache_key("get").await?
    );
    assert_ne!(
        search("], pending_vectors: [] }")?.plain_cache_key("get")?,
        search("")?.plain_cache_key("get")?
    );
    Ok(())
}

#[laravel::test(app = app)]
async fn a_query_without_texts_ends_its_plain_key_with_the_bindings() -> laravel::Result<()> {
    let query = db::table("posts").filter(db::col("id").eq(1));
    let bindings = format!("|{:?}", query.to_sql()?.bindings());
    let key = query.cache_for(60).plain_cache_key("get")?;
    assert!(key.ends_with(&bindings), "{key}");
    Ok(())
}
