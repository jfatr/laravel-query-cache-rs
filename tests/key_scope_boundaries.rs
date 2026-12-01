//! The key scope and the key prefix keep their boundaries in the entry key.

mod common;

use common::*;
use laravel::db;
use laravel_query_cache::CacheQuery;
use std::sync::Arc;

fn scoped(segment: &'static str) {
    laravel_query_cache::update(|config| {
        config.scope = Some(Arc::new(move || Some(segment.to_owned())));
    });
}

#[laravel::test(app = sqlite)]
async fn a_scope_and_a_prefix_with_colons_dont_share_a_key() -> laravel::Result<()> {
    let query = |prefix: &str| db::table("posts").cache_for(60).cache_prefix(prefix);

    scoped("eu");
    let eu = query("west:report").cache_key("count").await?;
    scoped("eu:west");
    let eu_west = query("report").cache_key("count").await?;
    laravel_query_cache::update(|config| config.scope = None);

    assert_ne!(eu, eu_west);
    Ok(())
}
