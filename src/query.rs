//! `CachedQuery`: a query builder plus the caching options of PHP's `QueryCacheModule`.

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use laravel::db::{Builder, FromRow, IntoCondition, IntoExpr, Sql};
use laravel::model::{IntoEager, IntoHas, ModelList, Relation};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::{Config, config};
use crate::model::QueryCacheable;
use crate::tags::{Store, repository, versions};
use crate::transaction::in_transaction;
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
    ///
    /// Model writes registered with [`flush_on_write`](crate::flush_on_write) flush only the
    /// model's own store, as in PHP, so entries this query stores in another one must be flushed
    /// with [`flush_tags_in`](crate::flush_tags_in).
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
        self.sorted_tags().into_iter().map(str::to_owned).collect()
    }

    fn sorted_tags(&self) -> Vec<&str> {
        let mut tags: Vec<_> = self
            .tags
            .iter()
            .chain(&self.base_tags)
            .map(String::as_str)
            .collect();
        tags.sort_unstable();
        tags.dedup();
        tags
    }

    /// The unhashed identity of the query for `method`: the connection, the query's model type,
    /// the method, the SQL and its bindings, and the texts a vector search embeds when it runs.
    /// PHP's `generatePlainCacheKey()`.
    ///
    /// This is the key of `get`, `first`, `find`'s filtered query, `count` and `exists` of a
    /// model query. Raw queries also put the row type in the key of `get` and `first` (see
    /// [`CachedQuery::cache_key_for`]) and the column and type in the key of `value` and `pluck`.
    ///
    /// # Errors
    ///
    /// Fails when the query's connection can't be resolved or the query can't compile.
    pub fn plain_cache_key(&self, method: &str) -> laravel::Result<String> {
        self.plain_key_with(method, "", self.connection())
    }

    fn plain_key_with(
        &self,
        method: &str,
        extra: &str,
        connection: Connection,
    ) -> laravel::Result<String> {
        let sql = self.query.to_sql()?;
        let connection = match connection {
            Connection::Named(name) | Connection::Handle(name) => name,
            Connection::OnDemand => "on-demand".to_owned(),
        };
        Ok(format!(
            "{connection}|{}|{method}|{extra}|{}|{:?}{}",
            std::any::type_name::<M>(),
            sql.text(),
            sql.bindings(),
            unembedded_texts(&sql)
        ))
    }

    /// Which connection the query runs on.
    ///
    /// The builder's connection (`Builder::on`) is a public field of an enum laravel-rust doesn't
    /// export, so it's read through its `Debug` form: `Default`, `Named("x")`, or a handle
    /// `Connection(.. { name: "x", .. })`. Every branch yields the name in its `Debug`-escaped
    /// form, which is injective, so two distinct names never share an identity.
    fn connection(&self) -> Connection {
        let on = format!("{:?}", self.query.on);
        if on == "Default" {
            let name = laravel::db::manager().default_connection_name();
            return Connection::Named(debug_literal(&name));
        }
        if let Some(name) = on.strip_prefix("Named(").and_then(quoted) {
            return Connection::Named(name);
        }
        match on
            .find("name: ")
            .and_then(|at| quoted(&on[at + "name: ".len()..]))
        {
            // `DatabaseManager::connect` names every handle `on-demand`: two of them may point
            // at different databases, even with the same URL (`sqlite::memory:`).
            Some(name) if name == "on-demand" => Connection::OnDemand,
            Some(name) => Connection::Handle(name),
            None => Connection::Handle(on),
        }
    }

    /// Whether the query reads from the write connection: it asked for it with
    /// `Builder::use_write_connection` (PHP's `useWritePdo()`, which skips the cache there too), or
    /// it locks the rows it reads (`lock_for_update`, `shared_lock`, ...), which laravel-rust also
    /// sends to the writer.
    ///
    /// laravel-rust keeps both private. Its `Debug` ends with them: the select's last field is
    /// its lock and the builder's last field is the flag, after every clause (whose strings
    /// `Debug` escapes), so the form ends `.., lock: None }, use_write_connection: false }` for a
    /// plain read. Only that tail is kept while formatting. A tail of another shape, from a
    /// framework that changed its `Debug`, counts as a writer read, which skips the cache rather
    /// than caching a read it can't classify.
    fn routes_to_writer(&self) -> bool {
        use std::fmt::Write as _;

        let mut tail = Tail::default();
        if write!(tail, "{:?}", self.query).is_err() {
            return true;
        }
        let Some(select) = tail.0.strip_suffix(", use_write_connection: false }") else {
            return true;
        };
        !select.ends_with(", lock: None }")
    }

    /// The full key the query is stored under for `method` (see
    /// [`plain_cache_key`](Self::plain_cache_key) for which methods), including the current tag
    /// versions and key scope. PHP's `getCacheKey()`.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read or the query can't compile.
    pub async fn cache_key(&self, method: &str) -> laravel::Result<String> {
        self.cache_key_with(method, "").await
    }

    async fn cache_key_with(&self, method: &str, extra: &str) -> laravel::Result<String> {
        let config = config();
        let store = repository(self.store.as_deref(), &config)?;
        self.key_with(&store, &config, method, extra, self.connection())
            .await
    }

    async fn key_with(
        &self,
        store: &Store,
        config: &Config,
        method: &str,
        extra: &str,
        connection: Connection,
    ) -> laravel::Result<String> {
        let plain = self.plain_key_with(method, extra, connection)?;
        let scope = config.scope_segment();
        let prefix = self.prefix.as_deref().unwrap_or(&config.prefix);
        let versions = versions(&store.repository, config, &scope, &self.sorted_tags()).await?;
        // The prefix is hashed too, so a `:` inside it can't make two keys equal.
        let mut digest = Sha256::new();
        digest.update(scope.as_bytes());
        digest.update(b"\n");
        digest.update(prefix.as_bytes());
        digest.update(b"\n");
        for (index, version) in versions.iter().enumerate() {
            if index != 0 {
                digest.update(b"|");
            }
            digest.update(version.as_bytes());
        }
        if self.plain_key {
            let namespace = hex::encode(&digest.finalize()[..8]);
            return Ok(format!("{scope}{prefix}:{namespace}:{plain}"));
        }
        digest.update(b"\n");
        digest.update(plain.as_bytes());
        Ok(format!(
            "{scope}{prefix}:{}",
            hex::encode(digest.finalize())
        ))
    }

    /// Run `run` through the cache under the key of `method` and `extra`, unless the run
    /// bypasses the cache. PHP's `getFromQueryCache()`.
    async fn remember<T, F, Fut>(&self, method: &str, extra: &str, run: F) -> laravel::Result<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Fut,
        Fut: Future<Output = laravel::Result<T>>,
    {
        if self.avoid {
            return run().await;
        }
        let config = config();
        if !config.enabled {
            return run().await;
        }
        // On-demand connections lack a stable identity, a transaction may expose uncommitted
        // rows, and a read from the write connection asks for rows a replica (or the cache) may
        // not have yet. None of these needs the store, so they skip it before it's resolved.
        let connection = self.connection();
        if matches!(connection, Connection::OnDemand)
            || in_transaction(matches!(connection, Connection::Handle(_)))
            || self.routes_to_writer()
        {
            return run().await;
        }
        let store = repository(self.store.as_deref(), &config)?;
        // Failover stores cannot guarantee tag versions.
        if store.failover && (!self.tags.is_empty() || !self.base_tags.is_empty()) {
            return run().await;
        }
        let key = self
            .key_with(&store, &config, method, extra, connection)
            .await?;
        let ttl = self.ttl.unwrap_or(Ttl::Forever).duration(config.forever);
        store.repository.remember(&key, ttl, run).await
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
    /// The key `get::<T>()` or `first::<T>()` (`method`) stores under: a raw query's key also
    /// depends on the row type, so two types never read each other's JSON.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read or the query can't compile.
    pub async fn cache_key_for<T>(&self, method: &str) -> laravel::Result<String> {
        self.cache_key_with(method, std::any::type_name::<T>())
            .await
    }

    /// Every matching row, through the cache. `T` must also serialize, to be stored.
    ///
    /// # Errors
    ///
    /// Fails when the query or the store fails.
    pub async fn get<T>(&self) -> laravel::Result<Vec<T>>
    where
        T: FromRow + Serialize + DeserializeOwned,
    {
        self.remember("get", std::any::type_name::<T>(), || self.query.get::<T>())
            .await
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
        self.remember("first", std::any::type_name::<T>(), || {
            self.query.first::<T>()
        })
        .await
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
        let extra = format!("{column}|{}", std::any::type_name::<T>());
        self.remember("value", &extra, || self.query.value::<T>(column.to_owned()))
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
        let extra = format!("{column}|{}", std::any::type_name::<T>());
        self.remember("pluck", &extra, || self.query.pluck::<T>(column.to_owned()))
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

    /// Load only the related rows that meet `condition`, after the models come out of the cache
    /// (or the database). The cached counterpart of [`Builder::with_where`], whose load a cached
    /// model doesn't keep; parents without a matching row stay.
    ///
    /// # Panics
    ///
    /// Panics when `relation` isn't a relation method that `#[model]` generated.
    #[track_caller]
    pub fn with_where(mut self, relation: impl Relation<M>, condition: impl IntoCondition) -> Self {
        // Build the load once here, so a wrong relation panics at the caller, as the builder's
        // `with_where` does, rather than on the first run.
        let _ = relation.query(|query| query);
        let condition = condition.into_condition();
        self.loads.push(Arc::new(move |models: &mut Vec<M>| {
            let condition = condition.clone();
            Box::pin(async move { models.load_where(relation, condition).await })
        }));
        self
    }

    /// Keep only the models with at least one related row and load the relation, which runs its
    /// own, uncached, query. The cached counterpart of [`Builder::with_required`]: the filter is
    /// part of the cached query (and its key), the load isn't.
    ///
    /// # Panics
    ///
    /// Panics when `relation` isn't a relation method that `#[model]` generated.
    #[track_caller]
    pub fn with_required<R>(self, relation: R) -> Self
    where
        R: IntoHas<M> + IntoEager<M> + Copy + Send + Sync + 'static,
    {
        self.query(|query| query.has(relation)).with(relation)
    }

    /// Keep only the models with at least one related row that meets `condition`, and load only
    /// those rows. The cached counterpart of [`Builder::with_required_where`]: the filter is part
    /// of the cached query (and its key), the load isn't.
    ///
    /// # Panics
    ///
    /// Panics when `relation` isn't a relation method that `#[model]` generated.
    #[track_caller]
    pub fn with_required_where(
        self,
        relation: impl Relation<M>,
        condition: impl IntoCondition,
    ) -> Self {
        let condition = condition.into_condition();
        self.query(|query| query.filter(relation.exists_where(condition.clone())))
            .with_where(relation, condition)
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
        let models = self
            .remember("get", "", || async {
                Ok(Stored::of(self.query.get().await?))
            })
            .await?
            .restored();
        self.loaded(models).await
    }

    /// The first matching model, through the cache.
    ///
    /// # Errors
    ///
    /// Fails when the query or the store fails.
    pub async fn first(&self) -> laravel::Result<Option<M>> {
        let model = self
            .remember("first", "", || async {
                Ok(Stored::of(self.query.first().await?))
            })
            .await?
            .restored();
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
        let model = query
            .remember("find", "", || async {
                Ok(Stored::of(query.query.first().await?))
            })
            .await?
            .restored();
        self.loaded_one(model).await
    }
}

/// What a model query caches: the models and the connection they were read from.
///
/// `#[model]` leaves the connection out of the model's JSON, and a model that doesn't know its
/// connection writes to the default one. So the cache keeps the name the framework gave the
/// models when it read them, and gives it back to each model read from the cache, through the
/// same `FromRow::__read_from` hook the framework's row reader calls.
#[derive(Serialize, Deserialize)]
struct Stored<T> {
    connection: Option<String>,
    value: T,
}

/// The models of a run method's result.
trait Models<M> {
    fn models(&mut self) -> &mut [M];
}

impl<M> Models<M> for Vec<M> {
    fn models(&mut self) -> &mut [M] {
        self
    }
}

impl<M> Models<M> for Option<M> {
    fn models(&mut self) -> &mut [M] {
        self.as_mut_slice()
    }
}

impl<T> Stored<T> {
    fn of<M: QueryCacheable>(mut value: T) -> Self
    where
        T: Models<M>,
    {
        let connection = value
            .models()
            .first()
            .and_then(|model| model.__connection().name().map(str::to_owned));
        Self { connection, value }
    }

    fn restored<M: QueryCacheable>(mut self) -> T
    where
        T: Models<M>,
    {
        if let Some(name) = &self.connection {
            let name: Arc<str> = Arc::from(name.as_str());
            for model in self.value.models() {
                model.__read_from(&name);
            }
        }
        self.value
    }
}

/// The last bytes of what's written to it, so reading the end of a long `Debug` form doesn't keep
/// the whole of it.
#[derive(Default)]
struct Tail(String);

impl Tail {
    /// How much of the end is kept: the builder's lock and writer flag take under 128 bytes.
    const KEEP: usize = 256;
}

impl fmt::Write for Tail {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.0.push_str(text);
        if self.0.len() > 2 * Self::KEEP {
            let mut cut = self.0.len() - Self::KEEP;
            while !self.0.is_char_boundary(cut) {
                cut += 1;
            }
            self.0.drain(..cut);
        }
        Ok(())
    }
}

/// What `sql` holds besides its text and bindings, for the key: nothing for most queries.
///
/// A text given to a vector search (`similar_to(column, "some text", ..)`) is embedded when the
/// query runs. Until then its binding is an empty string, so two searches for different texts have
/// the same SQL and the same bindings. laravel-rust keeps the texts in a private field that only
/// `Sql`'s `Debug` form shows, as its last one: `.., pending_vectors: [] }` when there are none. A
/// form of another shape, from a framework that changed it, goes into the key whole: a longer key
/// is safe, and one that leaves something out isn't.
fn unembedded_texts(sql: &Sql) -> String {
    use std::fmt::Write as _;

    let mut tail = Tail::default();
    if write!(tail, "{sql:?}").is_ok() && tail.0.ends_with("], pending_vectors: [] }") {
        return String::new();
    }
    let form = format!("{sql:?}");
    let known = format!(
        "Sql {{ text: {:?}, bindings: {:?}, ",
        sql.text(),
        sql.bindings()
    );
    format!("|{}", form.strip_prefix(&known).unwrap_or(&form))
}

/// Where a query runs, as far as the cache can tell.
enum Connection {
    /// A connection the query names (or the default one): one the application registered.
    Named(String),
    /// A connection handle the query was built on (`Connection::table`), by its name. It may come
    /// from a `DatabaseManager` the application's registry doesn't list, so the transaction check
    /// can't ask it (see [`in_transaction`]).
    Handle(String),
    /// A handle from `DatabaseManager::connect`, which has no stable identity.
    OnDemand,
}

/// The contents of the string literal at the start of `text`, as `Debug` printed it: escapes are
/// kept as they are, so the result is the [`debug_literal`] of the original string.
fn quoted(text: &str) -> Option<String> {
    let mut chars = text.strip_prefix('"')?.chars();
    let mut value = String::new();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(value),
            '\\' => {
                value.push(c);
                value.push(chars.next()?);
            }
            c => value.push(c),
        }
    }
    None
}

/// `name` escaped as `Debug` escapes a string, without the surrounding quotes.
fn debug_literal(name: &str) -> String {
    let literal = format!("{name:?}");
    literal[1..literal.len() - 1].to_owned()
}
