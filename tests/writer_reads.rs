//! A read from the write connection skips the cache before resolving its store.

mod common;

use common::*;
use laravel_query_cache::CacheQuery;

#[laravel::test(app = app)]
async fn a_writer_read_does_not_need_its_cache_store() -> laravel::Result<()> {
    let count = Post::query()
        .use_write_connection()
        .cached()
        .cache_store("not-configured")
        .count()
        .await?;
    assert_eq!(count, 3);
    Ok(())
}
