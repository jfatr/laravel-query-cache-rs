//! `CachedQuery`: a query builder plus the caching options of PHP's `QueryCacheModule`.

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use laravel::cache::Repository;
use laravel::db::{Builder, FromRow, IntoExpr};
use laravel::model::{IntoEager, ModelList};
use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

use crate::config::{Config, config};
use crate::model::QueryCacheable;
use crate::tags::{repository, versions};
use crate::ttl::Ttl;

type Load<M> =
    Arc<dyn for<'a> Fn(&'a mut Vec<M>) -> BoxFuture<'a, laravel::Result<()>> + Send + Sync>;

/// A query whose results go through the cache.
///
/// Build the query with the usual [`Builder`] clauses first, then turn it into a `CachedQuery`
/// with [`CacheQuery::cache_for`] (or a model's [`QueryCacheable::cached`]). The options mirror
/// the PHP package's builder methods: [`cache_for`](Self::cache_for),
/// [`cache_forever`](Self::cache_forever), [`dont_cache`](Self::dont_cache),
/// [`cache_prefix`](Self::cache_prefix), [`cache_tags`](Self::cache_tags),
/// [`append_cache_tags`](Self::append_cache_tags), [`cache_base_tags`](Self::cache_base_tags),
/// [`cache_store`](Self::cache_store) (`cacheDriver`) and [`with_plain_key`](Self::with_plain_key).
/// Add more clauses afterwards with [`query`](Self::query).
#[must_use = "a query does nothing until it runs"]
pub struct CachedQuery<M = ()> {
    query: Builder<M>,
    ttl: Option<Ttl>,
    avoid: bool,
    tags: Vec<String>,
    base_tags: Vec<String>,
    prefix: Option<String>,
    store: Option<String>,
    plain_key: bool,
    loads: Vec<Load<M>>,
}

impl<M> Clone for CachedQuery<M> {
    fn clone(&self) -> Self {
        Self {
            query: self.query.clone(),
            ttl: self.ttl,
            avoid: self.avoid,
            tags: self.tags.clone(),
            base_tags: self.base_tags.clone(),
            prefix: self.prefix.clone(),
            store: self.store.clone(),
            plain_key: self.plain_key,
            loads: self.loads.clone(),
        }
    }
}

impl<M> fmt::Debug for CachedQuery<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CachedQuery")
            .field("query", &self.query)
            .field("ttl", &self.ttl)
            .field("avoid", &self.avoid)
            .field("tags", &self.tags)
            .field("base_tags", &self.base_tags)
            .field("prefix", &self.prefix)
            .field("store", &self.store)
            .field("plain_key", &self.plain_key)
            .field("loads", &self.loads.len())
            .finish()
    }
}

/// Turns a query builder into a [`CachedQuery`].
///
/// Implemented for raw queries (`db::table(..)`, `Builder<()>`) and for queries of models that
/// implement [`QueryCacheable`]. A model query starts from the model's defaults (TTL, prefix,
/// tags, base tags, store), exactly as PHP's `newBaseQueryBuilder()` does.
pub trait CacheQuery<M>: Sized {
    /// The query with its defaults: a raw query isn't cached until you set a TTL, a model query
    /// is cached when the model sets [`QueryCacheable::query_cache_ttl`].
    fn cached(self) -> CachedQuery<M>;

    /// Cache the results for `ttl` (seconds or a `Duration`; zero is forever). PHP's
    /// `cacheFor($time)`.
    fn cache_for(self, ttl: impl Into<Ttl>) -> CachedQuery<M> {
        self.cached().cache_for(ttl)
    }

    /// Cache the results "forever". PHP's `cacheForever()`.
    fn cache_forever(self) -> CachedQuery<M> {
        self.cached().cache_forever()
    }
}

impl CacheQuery<()> for Builder {
    fn cached(self) -> CachedQuery<()> {
        CachedQuery::new(self)
    }
}

impl<M: QueryCacheable> CacheQuery<M> for Builder<M> {
    fn cached(self) -> CachedQuery<M> {
        let mut cached = CachedQuery::new(self);
        if let Some(ttl) = M::query_cache_ttl() {
            cached = cached.cache_for(ttl);
        }
        cached.tags = M::query_cache_tags();
        cached.prefix = M::query_cache_prefix();
        cached.store = M::query_cache_store();
        cached.plain_key = M::query_cache_plain_key();
        cached.base_tags = M::query_cache_base_tags();
        cached
    }
}

impl<M> CachedQuery<M> {
    /// Wrap `query` without caching it yet, as PHP's builder starts with `avoidCache = true`.
    pub fn new(query: Builder<M>) -> Self {
        Self {
            query,
            ttl: None,
            avoid: true,
            tags: Vec::new(),
            base_tags: Vec::new(),
            prefix: None,
            store: None,
            plain_key: false,
            loads: Vec::new(),
        }
    }

    /// Add clauses to the wrapped query.
    pub fn query(mut self, clauses: impl FnOnce(Builder<M>) -> Builder<M>) -> Self {
        self.query = clauses(self.query);
        self
    }

    /// The wrapped query.
    pub fn into_inner(self) -> Builder<M> {
        self.query
    }

    /// Cache the results for `ttl`. Zero means forever, as in PHP.
    pub fn cache_for(mut self, ttl: impl Into<Ttl>) -> Self {
        self.ttl = Some(ttl.into());
        self.avoid = false;
        self
    }

    /// Cache the results "forever" ([`Config::forever`](crate::Config::forever)).
    pub fn cache_forever(self) -> Self {
        self.cache_for(Ttl::Forever)
    }

    /// Run this query against the database, bypassing the cache. PHP's `dontCache()`.
    pub fn dont_cache(self) -> Self {
        self.dont_cache_if(true)
    }

    /// Alias of [`dont_cache`](Self::dont_cache), as PHP's `doNotCache()`.
    pub fn do_not_cache(self) -> Self {
        self.dont_cache()
    }

    /// PHP's `dontCache(bool $avoidCache)`: `false` turns caching back on, with the TTL set
    /// before, or forever when none was set.
    pub fn dont_cache_if(mut self, avoid: bool) -> Self {
        self.avoid = avoid;
        self
    }

    /// Replace the key prefix. PHP's `cachePrefix()`.
    pub fn cache_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.prefix = Some(prefix.into());
        self
    }

    /// Replace the query's tags. PHP's `cacheTags()`.
    pub fn cache_tags<T: Into<String>>(mut self, tags: impl IntoIterator<Item = T>) -> Self {
        self.tags = tags.into_iter().map(Into::into).collect();
        self
    }

    /// Add tags to the query's tags. PHP's `appendCacheTags()`.
    pub fn append_cache_tags<T: Into<String>>(mut self, tags: impl IntoIterator<Item = T>) -> Self {
        for tag in tags {
            let tag = tag.into();
            if !self.tags.contains(&tag) {
                self.tags.push(tag);
            }
        }
        self
    }

    /// Replace the base tags, which a model sets to its own tags. PHP's `cacheBaseTags()`.
    pub fn cache_base_tags<T: Into<String>>(mut self, tags: impl IntoIterator<Item = T>) -> Self {
        self.base_tags = tags.into_iter().map(Into::into).collect();
        self
    }

    /// Use a named cache store. PHP's `cacheDriver()`.
    pub fn cache_store(mut self, store: impl Into<String>) -> Self {
        self.store = Some(store.into());
        self
    }

    /// Keep the SQL readable in the key instead of hashing it. PHP's `withPlainKey()`.
    pub fn with_plain_key(mut self) -> Self {
        self.plain_key = true;
        self
    }

    /// Whether running the query skips the cache. PHP's `shouldAvoidCache()`.
    #[must_use]
    pub fn should_avoid_cache(&self) -> bool {
        self.avoid
    }

    /// The query's tags and base tags, deduplicated and sorted.
    #[must_use]
    pub fn all_tags(&self) -> Vec<String> {
        let mut tags: Vec<String> = self.tags.iter().chain(&self.base_tags).cloned().collect();
        tags.sort();
        tags.dedup();
        tags
    }

    /// The unhashed identity of the query for `method`: the connection, the method, the SQL and
    /// its bindings. PHP's `generatePlainCacheKey()`.
    ///
    /// # Errors
    ///
    /// Fails when the query's connection can't be resolved or the query can't compile.
    pub fn plain_cache_key(&self, method: &str) -> laravel::Result<String> {
        self.plain_key_with(method, "")
    }

    fn plain_key_with(&self, method: &str, extra: &str) -> laravel::Result<String> {
        let sql = self.query.to_sql()?;
        let connection = match format!("{:?}", self.query.on) {
            on if on == "Default" => laravel::db::manager().default_connection_name(),
            on => on,
        };
        Ok(format!(
            "{connection}|{method}|{extra}|{}|{:?}",
            sql.text(),
            sql.bindings()
        ))
    }

    /// The full key the query is stored under for `method`, including the current tag
    /// versions and key scope. PHP's `getCacheKey()`.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read or the query can't compile.
    pub async fn cache_key(&self, method: &str) -> laravel::Result<String> {
        let config = config();
        let store = repository(self.store.as_deref(), &config)?;
        self.key_with(&store, &config, method, "").await
    }

    async fn key_with(
        &self,
        store: &Repository,
        config: &Config,
        method: &str,
        extra: &str,
    ) -> laravel::Result<String> {
        let plain = self.plain_key_with(method, extra)?;
        let scope = config.scope_segment();
        let prefix = self.prefix.as_deref().unwrap_or(&config.prefix);
        let versions = versions(store, config, &scope, &self.all_tags()).await?;
        let namespace = versions.join("|");
        if self.plain_key {
            let namespace = if namespace.is_empty() {
                String::new()
            } else {
                format!("{}:", &digest(&namespace)[..16])
            };
            return Ok(format!("{scope}{prefix}:{namespace}{plain}"));
        }
        Ok(format!(
            "{scope}{prefix}:{}",
            digest(&format!("{namespace}\n{plain}"))
        ))
    }

    /// Run `run` through the cache under the key of `method` and `extra`, unless the query
    /// avoids the cache. PHP's `getFromQueryCache()`.
    async fn remember<T, F, Fut>(&self, method: &str, extra: &str, run: F) -> laravel::Result<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Fut,
        Fut: Future<Output = laravel::Result<T>>,
    {
        let config = config();
        if self.avoid || !config.enabled {
            return run().await;
        }
        let store = repository(self.store.as_deref(), &config)?;
        let key = self.key_with(&store, &config, method, extra).await?;
        let ttl = self.ttl.unwrap_or(Ttl::Forever).duration(config.forever);
        store.remember(&key, ttl, run).await
    }

    /// Count the matching rows, through the cache.
    ///
    /// # Errors
    ///
    /// Fails when the query or the store fails.
    pub async fn count(&self) -> laravel::Result<u64> {
        self.remember("count", "", || self.query.count()).await
    }

    /// Whether any row matches, through the cache.
    ///
    /// # Errors
    ///
    /// Fails when the query or the store fails.
    pub async fn exists(&self) -> laravel::Result<bool> {
        self.remember("exists", "", || self.query.exists()).await
    }
}

/// Raw queries (`db::table(..)`), whose rows you map into your own types.
impl CachedQuery<()> {
    /// Every matching row, through the cache. `T` must also serialize, to be stored.
    ///
    /// # Errors
    ///
    /// Fails when the query or the store fails.
    pub async fn get<T>(&self) -> laravel::Result<Vec<T>>
    where
        T: FromRow + Serialize + DeserializeOwned,
    {
        self.remember("get", "", || self.query.get::<T>()).await
    }

    /// The first matching row, through the cache.
    ///
    /// # Errors
    ///
    /// Fails when the query or the store fails.
    pub async fn first<T>(&self) -> laravel::Result<Option<T>>
    where
        T: FromRow + Serialize + DeserializeOwned,
    {
        self.remember("first", "", || self.query.first::<T>()).await
    }

    /// One column of the first matching row, through the cache.
    ///
    /// # Errors
    ///
    /// Fails when the query or the store fails.
    pub async fn value<T>(&self, column: &str) -> laravel::Result<Option<T>>
    where
        T: laravel::db::Decode + Serialize + DeserializeOwned + Send + 'static,
    {
        self.remember("value", column, || self.query.value::<T>(column.to_owned()))
            .await
    }

    /// One column of every matching row, through the cache.
    ///
    /// # Errors
    ///
    /// Fails when the query or the store fails.
    pub async fn pluck<T>(&self, column: &str) -> laravel::Result<Vec<T>>
    where
        T: laravel::db::Decode + Serialize + DeserializeOwned + Send + 'static,
    {
        self.remember("pluck", column, || self.query.pluck::<T>(column.to_owned()))
            .await
    }
}

/// Model queries.
impl<M: QueryCacheable> CachedQuery<M> {
    /// Load `relations` into the models after they come out of the cache (or the database).
    ///
    /// Relations aren't part of the cached value: a cached model doesn't keep the relations it
    /// was loaded with, so load them here rather than with [`Builder::with`]. They run their
    /// own, uncached, queries.
    pub fn with<R>(mut self, relations: R) -> Self
    where
        R: IntoEager<M> + Clone + Send + Sync + 'static,
    {
        self.loads.push(Arc::new(move |models: &mut Vec<M>| {
            let relations = relations.clone();
            Box::pin(async move { models.load(relations).await })
        }));
        self
    }

    async fn loaded(&self, mut models: Vec<M>) -> laravel::Result<Vec<M>> {
        if !models.is_empty() {
            for load in &self.loads {
                load(&mut models).await?;
            }
        }
        Ok(models)
    }

    async fn loaded_one(&self, model: Option<M>) -> laravel::Result<Option<M>> {
        match model {
            Some(model) if !self.loads.is_empty() => {
                Ok(self.loaded(vec![model]).await?.into_iter().next())
            }
            model => Ok(model),
        }
    }

    /// Every matching model, through the cache. PHP's `get()`.
    ///
    /// # Errors
    ///
    /// Fails when the query or the store fails.
    pub async fn get(&self) -> laravel::Result<Vec<M>> {
        let models = self.remember("get", "", || self.query.get()).await?;
        self.loaded(models).await
    }

    /// The first matching model, through the cache.
    ///
    /// # Errors
    ///
    /// Fails when the query or the store fails.
    pub async fn first(&self) -> laravel::Result<Option<M>> {
        let model = self.remember("first", "", || self.query.first()).await?;
        self.loaded_one(model).await
    }

    /// The model with `key`, through the cache.
    ///
    /// # Errors
    ///
    /// Fails when the query or the store fails.
    pub async fn find(&self, key: impl IntoExpr) -> laravel::Result<Option<M>> {
        let query = self
            .clone()
            .query(|query| query.filter(M::META.key.expr().eq(key)));
        let model = query.remember("find", "", || query.query.first()).await?;
        self.loaded_one(model).await
    }
}

fn digest(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}
