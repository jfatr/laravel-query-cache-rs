//! Query-level result caching for [Laravel for Rust](https://docs.rs/laravel-rust), ported from
//! the PHP package [`rennokki/laravel-eloquent-query-cache`](https://github.com/renoki-co/laravel-eloquent-query-cache).
//!
//! ```ignore
//! use laravel_query_cache::{CacheQuery, QueryCacheable, Ttl};
//!
//! #[model]
//! #[derive(serde::Deserialize)]
//! pub struct Post { pub id: i64, pub title: String }
//!
//! impl QueryCacheable for Post {
//!     fn query_cache_ttl() -> Option<Ttl> { Some(Ttl::seconds(3600)) }
//! }
//!
//! let posts = Post::query().filter(Post::title.like("Rust%")).cached().get().await?;
//! let count = db::table("posts").cache_for(60).count().await?;
//! Post::flush_query_cache().await?;
//! ```
//!
//! See the README for the full mapping from the PHP API.

mod config;
mod model;
mod query;
mod tags;
mod transaction;
mod ttl;

pub use config::{Config, KeyScope, config, configure, update};
pub use model::{QueryCacheable, flush_on_write};
pub use query::{CacheQuery, CachedQuery};
pub use tags::{flush_tags, flush_tags_in};
pub use ttl::Ttl;
