//! Tags on top of a store that has none.
//!
//! laravel-rust's cache has no tagged repositories, so tags work the way Laravel's `TaggedCache`
//! works on stores without native tags: each tag has a version stored under its own key, and the
//! versions of a query's tags are hashed into the query's key. Flushing a tag writes a new
//! version, so every key that included the old one stops matching. The orphaned entries expire
//! with their TTL.

use laravel::cache::Repository;

use crate::config::{Config, config};

/// The repository that the query cache uses for `store`, or the configured default.
pub(crate) fn repository(store: Option<&str>, config: &Config) -> laravel::Result<Repository> {
    match store.or(config.store.as_deref()) {
        Some(name) => laravel::cache::store(name),
        None => laravel::cache::manager().default_store(),
    }
}

fn tag_key(config: &Config, scope: &str, tag: &str) -> String {
    format!("{scope}{}:{tag}", config.tag_namespace)
}

fn new_version() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// The current version of each tag, creating the missing ones.
pub(crate) async fn versions(
    store: &Repository,
    config: &Config,
    scope: &str,
    tags: &[String],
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
/// # Errors
///
/// Fails when the store can't be resolved or written.
pub async fn flush_tags_in<T: AsRef<str>>(store: Option<&str>, tags: &[T]) -> laravel::Result<()> {
    let config = config();
    let repository = repository(store, &config)?;
    let scope = config.scope_segment();
    for tag in tags {
        repository
            .put(
                &tag_key(&config, &scope, tag.as_ref()),
                new_version(),
                config.forever,
            )
            .await?;
    }
    Ok(())
}
