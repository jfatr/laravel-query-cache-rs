#![allow(dead_code)]

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use laravel::Application;
use laravel::cache::{MemoryStore, Store};
use laravel::db;
use laravel::model::{HasMany, create, model};
use laravel_query_cache::{QueryCacheable, Ttl};
use serde::Deserialize;

/// No defaults: cached only when a query asks, as a PHP model with `$cacheFor = null`.
#[model]
#[derive(Deserialize)]
pub struct User {
    pub id: i64,
    pub name: String,
    #[has_many]
    pub posts: HasMany<Post>,
}

impl QueryCacheable for User {}

/// `public $cacheFor = 3600; protected static $flushCacheOnUpdate = true;`
#[model]
#[derive(Deserialize)]
pub struct Post {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub views: i64,
}

impl QueryCacheable for Post {
    fn query_cache_ttl() -> Option<Ttl> {
        Some(Ttl::seconds(3600))
    }
}

/// A common shape: a Redis hash-tag prefix that doubles as the base tag.
#[model]
#[derive(Deserialize)]
pub struct Country {
    pub id: i64,
    pub code: String,
}

impl QueryCacheable for Country {
    fn query_cache_ttl() -> Option<Ttl> {
        Some(Ttl::seconds(7200))
    }

    fn query_cache_prefix() -> Option<String> {
        Some("{country}".to_owned())
    }

    fn query_cache_base_tags() -> Vec<String> {
        vec!["{country}".to_owned()]
    }

    fn query_cache_tags_to_invalidate(&self) -> Vec<String> {
        vec!["{country}".to_owned(), format!("country:{}", self.id)]
    }
}

db::migrations!(pub fn migrations = "tests/migrations");

/// The application the tests run on, with the framework's `memory` cache store and `Post` and
/// `Country` flushed on write: PostgreSQL when `POSTGRES_URL` is set, else MySQL when `MYSQL_URL`
/// is set, else in-memory SQLite. A server run needs the driver's feature and `--test-threads=1`,
/// because every test refreshes the one server database.
pub fn app() -> Application {
    if let Ok(url) = std::env::var("POSTGRES_URL") {
        on("pgsql", &url)
    } else if let Ok(url) = std::env::var("MYSQL_URL") {
        on("mysql", &url)
    } else {
        on("sqlite", "sqlite::memory:")
    }
}

/// The application on the database at `url`.
pub fn on(connection: &str, url: &str) -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("DB_CONNECTION", connection)
        .with_env("DATABASE_URL", url)
        .with_env("CACHE_STORE", "memory")
        .with_migrations(migrations())
        .refresh_database()
        .seed(seed)
        .with_events(|events, _| {
            laravel_query_cache::flush_on_write::<Post>(events);
            laravel_query_cache::flush_on_write::<Country>(events);
        })
        .create()
}

async fn seed() -> laravel::Result<()> {
    // Explicit ids: on PostgreSQL and MySQL the database outlives each test, and its
    // auto-increment keeps counting, so generated ids would drift from the ids the tests name.
    laravel::model::without_events(async {
        create!(User { id: 1, name: "Ann" }).await?;
        create!(User { id: 2, name: "Bob" }).await?;
        for (id, user_id, title, views) in [(1, 1, "Rust", 10), (2, 1, "PHP", 30), (3, 2, "Go", 20)]
        {
            create!(Post {
                id,
                user_id,
                title,
                views
            })
            .await?;
        }
        for (id, code) in [(1, "ES"), (2, "FR")] {
            create!(Country { id, code }).await?;
        }
        Ok::<_, laravel::Error>(())
    })
    .await?;
    // MySQL moves its auto-increment past an explicit id; PostgreSQL's sequences need a nudge so
    // the rows a test creates don't reuse the seeded ids.
    let connection = db::default_connection()?;
    if connection.driver() == db::Driver::Postgres {
        connection
            .query(
                "select setval(pg_get_serial_sequence('users', 'id'), 2), \
                 setval(pg_get_serial_sequence('posts', 'id'), 3), \
                 setval(pg_get_serial_sequence('countries', 'id'), 2)",
            )
            .select()
            .await?;
    }
    Ok(())
}

/// Say that the calling test checked nothing, and `why`. It writes past the test harness, which
/// hides what a passing test prints.
#[track_caller]
pub fn skip(why: &str) {
    use std::io::Write as _;

    let test = std::panic::Location::caller();
    let _ = writeln!(
        std::io::stderr(),
        "SKIPPED {}:{}: {why}",
        test.file(),
        test.line()
    );
}

/// The error a test's transaction closure returns to roll back.
pub const ROLL_BACK: &str = "roll back";

/// Check that a transaction rolled back because its closure returned [`ROLL_BACK`], and not
/// because something it ran failed first.
#[track_caller]
pub fn assert_rolled_back(result: laravel::Result<()>) {
    match result {
        Err(error) if error.to_string() == ROLL_BACK => {}
        Err(error) => panic!("the transaction failed before rolling back: {error}"),
        Ok(()) => panic!("the transaction committed"),
    }
}

/// Change a row behind the cache's back: a query write dispatches no model events.
pub async fn rename_silently(
    table: &str,
    id: i64,
    column: &str,
    value: &str,
) -> laravel::Result<()> {
    db::table(table.to_owned())
        .filter(db::col("id").eq(id))
        .update(db::Values::new().set(column, value.to_owned()))
        .await?;
    Ok(())
}

/// A memory store that records the key of every `put`, to observe what the cache writes.
pub struct RecordingStore {
    inner: MemoryStore,
    puts: Arc<Mutex<Vec<String>>>,
}

impl RecordingStore {
    pub fn new(puts: Arc<Mutex<Vec<String>>>) -> Self {
        Self {
            inner: MemoryStore::default(),
            puts,
        }
    }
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
