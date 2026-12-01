//! The key scope keeps its boundary in tag keys, including against queries without a scope.

mod common;

use common::*;
use laravel::db;
use laravel_query_cache::CacheQuery;
use std::sync::Arc;

fn scoped(segment: Option<&'static str>) {
    laravel_query_cache::update(|config| {
        config.scope = segment.map(|segment| Arc::new(move || Some(segment.to_owned())) as _);
    });
}

#[laravel::test(app = sqlite)]
async fn flushing_an_unscoped_tag_leaves_a_scoped_tag_alone() -> laravel::Result<()> {
    let query = || db::table("posts").cache_for(60).cache_tags(["report"]);

    scoped(Some("leqc-tags"));
    let before = query().cache_key("count").await?;

    scoped(None);
    laravel_query_cache::flush_tags(&["leqc-tags:report"]).await?;

    scoped(Some("leqc-tags"));
    let after = query().cache_key("count").await?;
    scoped(None);

    assert_eq!(before, after);
    Ok(())
}
