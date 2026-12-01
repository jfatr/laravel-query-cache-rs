//! A store replaced at runtime is judged by the store the manager hands out, not by its config.

mod common;

use common::*;
use laravel::cache::MemoryStore;
use laravel_query_cache::CacheQuery;

#[laravel::test(app = sqlite)]
async fn a_failover_store_replaced_by_a_memory_store_caches_tagged_queries() -> laravel::Result<()>
{
    // The framework's default config defines `failover`; the application swaps in a memory store.
    laravel::cache::manager().add_store("failover", MemoryStore::default());
    // ...and says so, since laravel-rust can't tell what a replaced store is.
    laravel_query_cache::update(|config| config.failover_stores = Some(Vec::new()));
    let query = || {
        Post::query()
            .filter(Post::id.eq(2))
            .cached()
            .cache_store("failover")
            .cache_tags(["posts"])
    };
    assert_eq!(query().first().await?.unwrap().title, "PHP");
    rename_silently("posts", 2, "title", "Hack").await?;
    assert_eq!(query().first().await?.unwrap().title, "PHP");
    Ok(())
}
