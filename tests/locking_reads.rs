//! Locking reads run on the write connection, so they skip the cache like `use_write_connection`.

mod common;

use common::*;
use laravel::db::{self, col};
use laravel_query_cache::CacheQuery;

#[laravel::test(app = app)]
async fn a_locking_read_skips_the_cache() -> laravel::Result<()> {
    let locked = || Post::query().order_by(Post::id).lock_for_update().cached();
    assert_eq!(locked().get().await?.len(), 3);
    db::table("posts").filter(col("id").eq(3)).delete().await?;
    assert_eq!(
        locked().get().await?.len(),
        2,
        "the locking read reaches the database"
    );
    Ok(())
}
