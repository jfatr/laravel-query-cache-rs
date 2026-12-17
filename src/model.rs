//! `QueryCacheable`: per-model defaults, flushing, and automatic invalidation on writes.

use std::future::Future;

use laravel::event::{Dispatcher, Event};
use laravel::model::{Created, Deleted, Model, Updated};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::query::{CacheQuery, CachedQuery};
use crate::tags::flush_tags_in;
use crate::ttl::Ttl;

/// A model whose queries can be cached. The PHP trait `QueryCacheable`.
///
/// Every method has a default, so `impl QueryCacheable for Post {}` is enough. Override the
/// ones that PHP models set as properties:
///
/// | PHP | Rust |
/// | --- | --- |
/// | `public $cacheFor = 3600;` | [`query_cache_ttl`](Self::query_cache_ttl) |
/// | `public $cacheTags = ['x'];` | [`query_cache_tags`](Self::query_cache_tags) |
/// | `public $cachePrefix = '{x}';` | [`query_cache_prefix`](Self::query_cache_prefix) |
/// | `protected $cacheDriver = 'redis';` | [`query_cache_store`](Self::query_cache_store) |
/// | `protected $cacheUsePlainKey = true;` | [`query_cache_plain_key`](Self::query_cache_plain_key) |
/// | `getCacheBaseTags()` | [`query_cache_base_tags`](Self::query_cache_base_tags) |
/// | `getCacheTagsToInvalidateOnUpdate()` | [`query_cache_tags_to_invalidate`](Self::query_cache_tags_to_invalidate) |
/// | custom `FlushQueryCacheObserver` | [`invalidate_query_cache`](Self::invalidate_query_cache) |
/// | `static $flushCacheOnUpdate = true;` | [`flush_on_write::<M>`](crate::flush_on_write) |
///
/// The model must derive `Deserialize` (`#[model]` already derives `Serialize`), because the
/// cache stores the models as JSON.
pub trait QueryCacheable: Model + Serialize + DeserializeOwned + Send + Sync + 'static {
    /// How long the model's queries are cached by default. `None`, the default, caches nothing
    /// until a query calls `cache_for`.
    fn query_cache_ttl() -> Option<Ttl> {
        None
    }

    /// The key prefix of the model's queries. `None` uses [`Config::prefix`](crate::Config).
    fn query_cache_prefix() -> Option<String> {
        None
    }

    /// Extra tags of the model's queries.
    fn query_cache_tags() -> Vec<String> {
        Vec::new()
    }

    /// The tags on every query of the model, which [`flush_query_cache`](Self::flush_query_cache)
    /// flushes. Defaults to the model's type name, as PHP uses the class name.
    fn query_cache_base_tags() -> Vec<String> {
        vec![std::any::type_name::<Self>().to_owned()]
    }

    /// The cache store of the model's queries. `None` uses [`Config::store`](crate::Config).
    fn query_cache_store() -> Option<String> {
        None
    }

    /// Whether the model's keys keep the SQL readable instead of hashing it.
    fn query_cache_plain_key() -> bool {
        false
    }

    /// The tags a write of this model flushes. Defaults to the base tags.
    fn query_cache_tags_to_invalidate(&self) -> Vec<String> {
        Self::query_cache_base_tags()
    }

    /// What a create, update or delete of this model does to the cache, once registered with
    /// [`flush_on_write`](crate::flush_on_write). Defaults to flushing
    /// [`query_cache_tags_to_invalidate`](Self::query_cache_tags_to_invalidate); override it to
    /// do what a custom PHP observer did.
    ///
    /// The flush rotates the tags only in [`query_cache_store`](Self::query_cache_store) (or the
    /// default store), as PHP's observer only flushes the model's `$cacheDriver`: a query that
    /// picks another store with `cache_store(..)` isn't flushed by model writes. Flush that store
    /// with [`flush_tags_in`](crate::flush_tags_in), or override this method to flush every store
    /// the model's queries use.
    ///
    /// # Errors
    ///
    /// Fails, as PHP does, when there are no tags to invalidate, or when the store fails.
    fn invalidate_query_cache(&self) -> impl Future<Output = laravel::Result<()>> + Send {
        let tags = self.query_cache_tags_to_invalidate();
        async move {
            if tags.is_empty() {
                return Err(laravel::Error::msg(format!(
                    "automatic invalidation for {} works only if at least one tag to be invalidated is specified",
                    std::any::type_name::<Self>()
                )));
            }
            flush_tags_in(Self::query_cache_store().as_deref(), &tags).await
        }
    }

    /// A cached query of the model with its defaults. `Post::cached()` is
    /// `Post::query().cached()`.
    fn cached() -> CachedQuery<Self> {
        laravel::model::__query::<Self>().cached()
    }

    /// A query of the model cached for `ttl`. PHP's static `Post::cacheFor(3600)`.
    fn cache_query_for(ttl: impl Into<Ttl>) -> CachedQuery<Self> {
        Self::cached().cache_for(ttl)
    }

    /// Invalidate the model's base tags. PHP's `Post::flushQueryCache()`.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be resolved or written.
    fn flush_query_cache() -> impl Future<Output = laravel::Result<()>> + Send {
        let tags = Self::query_cache_base_tags();
        async move { flush_tags_in(Self::query_cache_store().as_deref(), &tags).await }
    }

    /// Invalidate `tags` in the model's store. PHP's `Post::flushQueryCache(['tag'])`.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be resolved or written.
    fn flush_query_cache_tags<T: AsRef<str> + Sync>(
        tags: &[T],
    ) -> impl Future<Output = laravel::Result<()>> + Send {
        async move { flush_tags_in(Self::query_cache_store().as_deref(), tags).await }
    }
}

/// Flush `M`'s query cache after each create, update and delete of an `M`. PHP's
/// `protected static $flushCacheOnUpdate = true;`.
///
/// Register it while the application boots:
///
/// ```ignore
/// Application::configure().with_events(|events, _| {
///     laravel_query_cache::flush_on_write::<Post>(events);
/// });
/// ```
///
/// The listeners call [`QueryCacheable::invalidate_query_cache`]. Inside a transaction the
/// framework holds them until the outermost commit, like Laravel's `DB::afterCommit`, and drops
/// them on a rollback. Writes through a query
/// (`Post::query().filter(..).delete()`, `insert`, `upsert`) dispatch no model events, so flush
/// those yourself. As in PHP, only the model's own store is flushed: queries that pick another
/// store with `cache_store(..)` need [`flush_tags_in`](crate::flush_tags_in).
pub fn flush_on_write<M: QueryCacheable>(events: &mut Dispatcher) {
    events
        .listen(on_created::<M>)
        .listen(on_updated::<M>)
        .listen(on_deleted::<M>);
}

async fn on_created<M: QueryCacheable>(event: Event<Created<M>>) -> laravel::Result<()> {
    event.model.invalidate_query_cache().await
}

async fn on_updated<M: QueryCacheable>(event: Event<Updated<M>>) -> laravel::Result<()> {
    event.model.invalidate_query_cache().await
}

async fn on_deleted<M: QueryCacheable>(event: Event<Deleted<M>>) -> laravel::Result<()> {
    event.model.invalidate_query_cache().await
}
