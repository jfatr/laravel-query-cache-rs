#![allow(dead_code)]

use laravel::Application;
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

/// a typical app's usual shape: a Redis hash-tag prefix that doubles as the base tag.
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

pub fn migrations() -> db::Migrations {
    db::migrations!("tests/migrations")
}

/// An application on an in-memory SQLite database and the framework's `memory` cache store,
/// with `Post` and `Country` flushed on write.
pub fn sqlite() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("DB_CONNECTION", "sqlite")
        .with_env("DATABASE_URL", "sqlite::memory:")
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
    laravel::model::without_events(async {
        create!(User { name: "Ann" }).await?;
        create!(User { name: "Bob" }).await?;
        for (user_id, title, views) in [(1, "Rust", 10), (1, "PHP", 30), (2, "Go", 20)] {
            create!(Post {
                user_id,
                title,
                views
            })
            .await?;
        }
        for code in ["ES", "FR"] {
            create!(Country { code }).await?;
        }
        Ok::<_, laravel::Error>(())
    })
    .await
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
