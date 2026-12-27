# laravel-query-cache

Query-level result caching for [Laravel for Rust](https://docs.rs/laravel-rust) (`laravel-rust` 0.7),
ported from [`rennokki/laravel-eloquent-query-cache`](https://github.com/renoki-co/laravel-eloquent-query-cache)
3.6.1.

```toml
[dependencies]
laravel = { package = "laravel-rust", version = "0.7" }
laravel-query-cache = { package = "laravel-query-cache-rs", version = "0.6" }
```

For Laravel Rust 0.5 applications, keep `laravel-query-cache-rs` on the 0.5.x series.

Applications still on `laravel-rust` 0.4 use `laravel-query-cache-rs = "0.4"`, and those on 0.3 use
`"0.3"` (0.3.1): each release of this crate requires one minor version of `laravel-rust`, because an application with two
copies of it can't pass one's models and queries to the other.

The crate enables `laravel/database-sqlite` by default, because `laravel-rust` refuses the
`database` feature without a driver. Applications on PostgreSQL or MySQL use
`default-features = false, features = ["database-postgres"]` (or `database-mysql`).

## Usage

```rust
use laravel::model::model;
use laravel_query_cache::{CacheQuery, QueryCacheable, Ttl};

#[model]
#[derive(serde::Deserialize)] // the cache stores models as JSON
pub struct Country {
    pub id: i64,
    pub code: String,
}

// public $cacheFor = 7200; public $cachePrefix = '{country}';
// getCacheBaseTags() { return [$this->cachePrefix]; }
impl QueryCacheable for Country {
    fn query_cache_ttl() -> Option<Ttl> { Some(Ttl::seconds(7200)) }
    fn query_cache_prefix() -> Option<String> { Some("{country}".into()) }
    fn query_cache_base_tags() -> Vec<String> { vec!["{country}".into()] }
}

// protected static $flushCacheOnUpdate = true;
Application::configure().with_events(|events, _| {
    laravel_query_cache::flush_on_write::<Country>(events);
});

// Model queries: the clauses first, then the cache.
let spain = Country::query().filter(Country::code.eq("ES")).cached().first().await?;
let all = Country::cached().get().await?;                    // Country::get() with $cacheFor
let one = Country::cache_query_for(3600).find(1).await?;      // Country::cacheFor(3600)->find(1)
let fresh = Country::cached().dont_cache().get().await?;      // ->dontCache()
let more = Country::cached().query(|q| q.order_by(Country::code)).get().await?;

// Raw queries (db::table) are cached only when they ask.
let n = db::table("countries").cache_for(60).cache_tags(["report"]).count().await?;
let codes: Vec<String> = db::table("countries").cache_forever().pluck("code").await?;

// Flushing.
Country::flush_query_cache().await?;                         // Country::flushQueryCache()
Country::flush_query_cache_tags(&["{product_catalog}"]).await?; // ::flushQueryCache([TAG])
laravel_query_cache::flush_tags(&["report"]).await?;
```

### PHP → Rust

| PHP (`QueryCacheable`, `QueryCacheModule`) | Rust |
| --- | --- |
| `public $cacheFor = 3600;` / `null` | `fn query_cache_ttl() -> Option<Ttl>` (default `None`) |
| `public $cacheTags = [...]` | `fn query_cache_tags()` |
| `public $cachePrefix = '...'` | `fn query_cache_prefix()` (default: `Config::prefix`, `leqc`) |
| `protected $cacheDriver` | `fn query_cache_store()` |
| `protected $cacheUsePlainKey` | `fn query_cache_plain_key()` |
| `getCacheBaseTags()` | `fn query_cache_base_tags()` (default: the type name, as PHP uses `static::class`) |
| `getCacheTagsToInvalidateOnUpdate()` | `fn query_cache_tags_to_invalidate(&self)` |
| `static $flushCacheOnUpdate = true` | `flush_on_write::<M>(events)` at boot |
| `getFlushQueryCacheObserver()` / custom observer | override `fn invalidate_query_cache(&self)` |
| `Model::cacheFor($t)` | `M::cache_query_for(t)` |
| `->cacheFor($t)` / `->cacheForever()` | `.cache_for(t)` / `.cache_forever()` on `Builder` or `CachedQuery` |
| `->dontCache()` / `->doNotCache()` / `->dontCache(false)` | `.dont_cache()` / `.do_not_cache()` / `.dont_cache_if(false)` |
| `->cachePrefix()` / `->cacheTags()` / `->appendCacheTags()` / `->cacheBaseTags()` | same names in snake_case |
| `->cacheDriver('redis')` | `.cache_store("redis")` |
| `->withPlainKey()` | `.with_plain_key()` |
| `->getCacheKey()` / `generatePlainCacheKey()` | `.cache_key(method).await` / `.plain_cache_key(method)` |
| `Model::flushQueryCache()` / `([tags])` | `M::flush_query_cache()` / `M::flush_query_cache_tags(&tags)` |
| `flushQueryCacheWithTag($tag)` | `flush_tags(&[tag])` |

`Ttl::seconds(0)` and `cache_for(0)` mean forever, as in PHP.

### How it works

- **Keys.** The plain key is `connection|query type|method|extra|SQL|bindings`
  (`Builder::to_sql()`), plus the texts of a vector search by text (`similar_to(column, "wine", ..)`),
  which `laravel-rust` embeds only when the query runs. The connection is its registered name (the
  default one included), the query type is the model (`()` for raw queries), and `extra` holds the
  row type of raw `get`/`first` and the column and type of `value`/`pluck`, so two Rust types never
  read each other's JSON (`cache_key_for::<T>(method)` prints the key of a raw `get`/`first`). It's hashed
  with SHA-256, together with the prefix and the tag versions, and stored as
  `{scope}{prefix}:{hash}` (plain keys: `{scope}{prefix}:{short hash}:{plain key}`) in a
  `laravel::cache` store: the application's default store unless `Config::store`, the model or
  the query names one. The store adds its own `cache.prefix`.
- **Models keep their connection.** `#[model]` leaves the connection out of the JSON, so the
  cache stores the connection name next to the models and gives it back to each model it
  returns, as the framework's row reader does.
- **When the cache is skipped.** Besides `dont_cache()` and `Config::enabled = false`, a run
  goes straight to the database when the task is inside a database transaction on any connection
  (its reads may hold rows a rollback undoes; PHP caches them anyway), when the query reads from
  the write connection (`Builder::use_write_connection()` before `.cached()`, PHP's
  `useWritePdo()`, or a locking read such as `lock_for_update()`, which laravel-rust also sends
  to the writer), when the query runs on a handle from `DatabaseManager::connect` (every such
  handle is named `on-demand`, so there's no stable identity to key on), and when a tagged query
  would be stored in a failover store. The transaction check is `db::observe_transaction`, which
  registers nothing. A task spawned inside a transaction (or a context restored from one) caches
  again once that transaction commits, unless another transaction is still open on one of the
  application's connections, or the query runs on a connection handle (`connection.table(..)`),
  which the crate can't ask. A model's own `fresh` and `refresh` never go through the cache.
- **Tags.** `laravel-rust` has no tagged cache, so tags are versioned the way Laravel's
  `TaggedCache` works on stores without native tags (and the way `spatie-laravel-responsecache`
  does it on this framework): each tag has a version under `{scope}leqc-tags:{tag}`, the versions
  of a query's tags go into its key, and flushing a tag writes a new version. Old entries are
  never read again and expire with their TTL. This works on memory, database and Redis stores.
  A failover store isn't reliable for versions (a flush during an outage of the primary reaches
  only the backup, and the primary's old version comes back when it recovers), so tagged
  queries aren't cached in one, and flushing one is a best-effort write that never fails.
  Failover stores are found in the cache configuration; an application that replaces stores
  with `CacheManager::add_store` lists its failover stores in `Config::failover_stores`.
- **Flush on write.** `flush_on_write::<M>` registers listeners for `Created<M>`, `Updated<M>` and
  `Deleted<M>`. Inside a transaction the framework holds them until the outermost commit and drops
  them on a rollback (PHP apps usually do this by hand with `DB::afterCommit`), so a rolled-back
  write flushes nothing. As in PHP, they flush only the model's own store
  (`query_cache_store()`, or the default one).
- **Lost connections.** `laravel-rust` runs a query once more when its connection drops. A repeated
  read is cached once, with what its second run read, and a flush in between still invalidates it. A
  repeated create, update or delete of a model flushes as usual, even when the second run changes no
  row. One case flushes nothing: a create whose first run was committed and whose second run hits a
  unique key. `create!` then fails with a unique violation, and `first_or_create` and
  `update_or_create` find the row that their own first run inserted, so the framework dispatches no
  `Created`. The row stays out of cached results until their TTL or the next flush. Call
  `flush_query_cache` where that matters, such as after a unique violation.
  A second case is possible in theory, only when the entries are in the `database` cache store: a
  flush whose own write is repeated can overwrite the tag version that another flush wrote between the
  two runs. Results cached between both flushes would then be read again until their TTL or the next
  flush. The `memory` and `redis` stores don't write through the database, so it doesn't apply there.
- **Prefix and tenancy.** `Config::scope` is a hook that returns a segment for the current context
  (a tenant id, say). It goes in front of entry keys **and** tag keys, with `%` and `:` escaped
  (in tags too) so its boundary stays unambiguous, so tenants neither read each other's results nor flush each
  other's tags. The tenancy crate can plug in here:

  ```rust
  laravel_query_cache::update(|config| {
      config.scope = Some(std::sync::Arc::new(|| {
          laravel_tenancy::tenant_id().map(|id| format!("tenant{id}"))
      }));
  });
  ```

### Settings

`laravel_query_cache::configure(Config { .. })` / `update(|c| ..)` set process-wide defaults:
`enabled` (switches the cache off; flushing still works), `store`, `prefix` (`leqc`),
`tag_namespace` (`leqc-tags`), `forever` (5 years, because stores need a finite TTL), `scope` and
`failover_stores`.

## Differences from the PHP package

What's covered: TTL/forever/dont-cache per model and per query; keys built from the SQL and its
bindings, hashed or plain; prefix per config, model and query; tags, base tags, appended tags;
flushing by model, by tag and per store; automatic flushing on create/update/delete; a custom
invalidation hook; raw `db::table` queries; the Laravel 13 `whenBooted` patch, which
doesn't apply because listeners are registered explicitly at boot.

Gaps, mostly because `laravel-rust` has no hook to swap the query builder:

- **Opt-in at the call site.** PHP swaps the model's base builder, so with `$cacheFor` *every*
  query is cached, relations included. Here only queries that go through `.cached()`,
  `.cache_for()`, `M::cached()` or `M::cache_query_for()` are cached. `Post::query().get()`
  still reaches the database.
- **Relations aren't cached.** Eager loads (`->with(['x' => fn ($q) => $q->cacheFor(..)])`) and
  relation queries run uncached. `CachedQuery::with(rel)` loads relations *after* the cached
  query instead of storing them, and so do `CachedQuery::with_where`, `with_required` and
  `with_required_where`, whose filters on the parents are part of the cached query and its key. A
  cached model doesn't keep relations that `Builder::with` (or `with_where`, `with_required`)
  loaded before `.cached()`, so use the `CachedQuery` methods.
- **Run methods.** Models: `get`, `first`, `find`, `count`, `exists`. Raw queries: `get`, `first`,
  `value`, `pluck`, `count`, `exists`. No `paginate`, `chunk`, `cursor`, `sum`/`min`/`max`/`avg`
  through the cache yet.
- **Not ported:** `selectSub()` adding the subquery's tags, the `belongsToMany`/`morphToMany` pivot events (the
  framework doesn't dispatch them), `cacheForValue()`-style
  callbacks that receive the builder (static methods cover the common uses), and `DateTime` TTLs
  (pass seconds instead).
- **No events on query writes.** `Post::query().filter(..).delete()`, `insert`, `upsert` and
  `db::table(..).update(..)` dispatch no model events (same as Eloquent mass updates), so flush
  after them yourself.
- **Other stores aren't flushed by writes.** As in PHP, a query that picks another store with
  `.cache_store("redis")` isn't flushed when the model is written: call
  `flush_tags_in(Some("redis"), &tags)`, or override `invalidate_query_cache` to flush every
  store the model's queries use.
- **Flushing doesn't delete entries.** It rotates tag versions; stale entries stay until their TTL.
  Size `forever` and Redis `maxmemory-policy` accordingly.
- **Global settings.** `Config` is process-wide, not per `Application`. `update` is meant for
  boot time: two concurrent calls may overwrite each other.
- **Models must derive `Deserialize`**, and fields skipped when serializing don't come
  back from the cache.

## Upgrading from 0.4

Version 0.5 requires `laravel-rust` 0.5. No code of this crate's API changes, and no flush is needed:
keys and the stored JSON keep their shape. If you cache vector searches by text, which are new in
`laravel-rust` 0.5, the key holds the text, not the embedding: after changing the embedding model,
flush the tags those queries carry.

`laravel-rust` now repeats a write when its connection drops; "Lost connections" above says what that
means for flushing.

## Upgrading from 0.3

Version 0.4 requires `laravel-rust` 0.4. The upgrade itself needs no flush: the stored JSON
keeps its shape, and `laravel::str::Ulid` reads either case. A `Ulid` binding is now lowercase, so a
query that binds one has a new key, and entries that 0.3 cached under the uppercase spelling are
simply never read again until they expire.

Rows that 0.3 stored with uppercase ULIDs stop matching lowercase bindings on PostgreSQL and
SQLite. Once you lowercase them, as laravel-rust's upgrade guide says, drop the cached results that
still hold the uppercase values. A model's tags reach only the queries that carry them, in the
model's store: a raw `db::table(..)` query, a query without tags or a query in another store keeps
its entries until they expire. Flush the tags such queries carry with `flush_tags_in`, or change
their key prefix (`Config::prefix`, or the `query_cache_prefix` or `cache_prefix` that replaces it)
to start their cache over.

## Development

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Tests use `#[laravel::test(app = app)]` with an in-memory SQLite database and the framework's
`memory` cache store (`tests/common/mod.rs`). The same tests run on PostgreSQL or MySQL when a
server URL is set, with the driver's feature and one thread (every test refreshes the one server
database). PostgreSQL needs the pgvector extension, for the searches in `tests/vector_searches.rs`;
their embeddings are the framework's fakes, so no AI provider is called. Those tests and
`tests/lost_connections.rs` check nothing without their server, and print a `SKIPPED` line:

```sh
POSTGRES_URL=postgres://postgres:postgres@localhost/query_cache \
    cargo test --features database-postgres -- --test-threads=1
MYSQL_URL=mysql://root:root@localhost/query_cache \
    cargo test --features database-mysql -- --test-threads=1
```

## License

Apache-2.0, as the original package.
