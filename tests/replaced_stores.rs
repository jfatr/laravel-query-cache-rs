//! Stores replaced at runtime: judged by the store the manager hands out, not by its config,
//! and written to once per distinct tag by a flush.

mod common;

use common::*;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use laravel::cache::{MemoryStore, Store};
use laravel_query_cache::CacheQuery;

#[laravel::test(app = app)]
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

/// A memory store that records the key of every `put`, to observe the writes of a flush.
struct RecordingStore {
    inner: MemoryStore,
    puts: Arc<Mutex<Vec<String>>>,
}

impl Store for RecordingStore {
    async fn get(&self, key: &str) -> laravel::Result<Option<String>> {
        self.inner.get(key).await
    }

    async fn put(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<()> {
        self.puts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(key.to_owned());
        self.inner.put(key, value, ttl).await
    }

    async fn add(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<bool> {
        self.inner.add(key, value, ttl).await
    }

    async fn increment(&self, key: &str, by: i64) -> laravel::Result<Option<i64>> {
        self.inner.increment(key, by).await
    }

    async fn forget(&self, key: &str) -> laravel::Result<bool> {
        self.inner.forget(key).await
    }

    async fn flush(&self) -> laravel::Result<()> {
        self.inner.flush().await
    }
}

#[laravel::test(app = app)]
async fn a_flush_rotates_each_repeated_tag_once() -> laravel::Result<()> {
    let puts = Arc::new(Mutex::new(Vec::new()));
    laravel::cache::manager().add_store(
        "recording",
        RecordingStore {
            inner: MemoryStore::default(),
            puts: Arc::clone(&puts),
        },
    );
    // The tag each write rotated: the last segment of its key.
    let written = || -> Vec<String> {
        let puts = puts.lock().unwrap_or_else(PoisonError::into_inner);
        puts.iter()
            .map(|key| key.rsplit(':').next().unwrap_or_default().to_owned())
            .collect()
    };

    laravel_query_cache::flush_tags_in(Some("recording"), &["a", "b", "a"]).await?;
    // One write per tag, in the order each tag first appears.
    assert_eq!(written(), ["a", "b"]);

    laravel_query_cache::flush_tags_in(Some("recording"), &["a"]).await?;
    assert_eq!(written(), ["a", "b", "a"]);
    Ok(())
}
