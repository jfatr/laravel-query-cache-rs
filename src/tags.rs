//! Tags on top of a store that has none.
//!
//! laravel-rust's cache has no tagged repositories, so tags work the way Laravel's `TaggedCache`
//! works on stores without native tags: each tag has a version stored under its own key, and the
//! versions of a query's tags are hashed into the query's key. Flushing a tag writes a new
//! version, so every key that included the old one stops matching. The orphaned entries expire
//! with their TTL.

use std::collections::HashSet;

use laravel::cache::Repository;
use laravel::config::cache::StoreConfig;

use crate::config::{Config, config, escape};

/// The store the query cache uses, and whether tag versions can be trusted in it.
pub(crate) struct Store {
    pub(crate) repository: Repository,
    /// A failover store writes to whichever member answers first. A tag version written while
    /// the primary is down reaches only the backup, and the primary's old version selects stale
    /// entries again once it recovers, so tagged entries are never cached in one.
    pub(crate) failover: bool,
}

/// The store that the query cache uses for `store`, or the configured default.
pub(crate) fn repository(store: Option<&str>, config: &Config) -> laravel::Result<Store> {
    let name = match store.or(config.store.as_deref()) {
        Some(name) => name.to_owned(),
        None => laravel::cache::manager().default_store_name().to_owned(),
    };
    let repository = laravel::cache::store(&name)?;
    let failover = match &config.failover_stores {
        Some(stores) => stores.contains(&name),
        None => matches!(
            laravel::config().cache.stores.get(&name),
            Some(StoreConfig::Failover(_))
        ),
    };
    Ok(Store {
        repository,
        failover,
    })
}

/// `{scope}{namespace}:{tag}`, with the tag escaped as the scope is: neither holds a `:`, so
/// the number of `:` tells a scoped key from an unscoped one and the pieces can't shift.
fn tag_key(config: &Config, scope: &str, tag: &str) -> String {
    format!("{scope}{}:{}", config.tag_namespace, escape(tag))
}

fn new_version() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// The current version of each tag, creating the missing ones.
pub(crate) async fn versions(
    store: &Repository,
    config: &Config,
    scope: &str,
    tags: &[&str],
) -> laravel::Result<Vec<String>> {
    if tags.is_empty() {
        return Ok(Vec::new());
    }
    let keys: Vec<String> = tags.iter().map(|tag| tag_key(config, scope, tag)).collect();
    let current: Vec<Option<String>> = store.many(&keys).await?;
    let mut versions = Vec::with_capacity(keys.len());
    for (key, version) in keys.iter().zip(current) {
        let version = match version {
            Some(version) => version,
            None => {
                let candidate = new_version();
                // `add` keeps a version another process wrote first.
                if store.add(key, &candidate, config.forever).await? {
                    candidate
                } else {
                    store.get(key).await?.unwrap_or(candidate)
                }
            }
        };
        versions.push(version);
    }
    Ok(versions)
}

/// Invalidate every cached query that carries any of `tags`, in the configured default store
/// and the current key scope.
///
/// This is PHP's `flushQueryCache($tags)` without a model. Empty `tags` do nothing.
///
/// # Errors
///
/// Fails when the store can't be resolved or written.
pub async fn flush_tags<T: AsRef<str>>(tags: &[T]) -> laravel::Result<()> {
    flush_tags_in(None, tags).await
}

/// [`flush_tags`] on a named store (PHP's `cacheDriver`).
///
/// On a failover store the query cache never caches tagged queries, so the flush is only a
/// best-effort write that never fails: a model's write listeners must not break the write.
///
/// # Errors
///
/// Fails when the store can't be resolved or written.
pub async fn flush_tags_in<T: AsRef<str>>(store: Option<&str>, tags: &[T]) -> laravel::Result<()> {
    if tags.is_empty() {
        return Ok(());
    }
    let config = config();
    let Store {
        repository,
        failover,
    } = repository(store, &config)?;
    let scope = config.scope_segment();
    // Rotate each version once, preserving first occurrence and failure order.
    let mut seen = HashSet::new();
    for tag in tags {
        let tag = tag.as_ref();
        if tags.len() > 1 && !seen.insert(tag) {
            continue;
        }
        let written = repository
            .put(
                &tag_key(&config, &scope, tag),
                new_version(),
                config.forever,
            )
            .await;
        if !failover {
            written?;
        }
    }
    Ok(())
}
