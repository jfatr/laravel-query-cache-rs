//! Vector searches. Given a text, the framework embeds it when the query runs, so the key must hold
//! the text itself.
//!
//! The key tests need no server, only a driver that supports vectors. The others search a real
//! PostgreSQL with the pgvector extension, at `POSTGRES_URL`, and say `SKIPPED` without one. Their
//! embeddings come from the framework's fake: no test calls an AI provider.
#![cfg(feature = "database-postgres")]

mod common;

use common::*;
use laravel::Application;
use laravel::ai::{self, EmbeddingsFake};
use laravel::config::database::ConnectionConfig;
use laravel::db::{self, Vector, col, values};
use laravel::model::{create, model, update};
use laravel_query_cache::{CacheQuery, CachedQuery, QueryCacheable, Ttl, flush_tags};
use serde::Deserialize;

/// A search of a table on a PostgreSQL connection that's never opened.
fn search(text: &str) -> laravel::Result<CachedQuery> {
    db::manager().add_connection(
        "vectors",
        ConnectionConfig::new("postgres://nobody@127.0.0.1:1/none"),
    );
    Ok(db::connection("vectors")?
        .table("documents")
        .similar_to("embedding", text, 0.5)
        .cache_for(60))
}

#[laravel::test(app = app)]
async fn searches_for_different_texts_have_different_keys() -> laravel::Result<()> {
    let wine = search("wine")?;
    assert_ne!(
        wine.plain_cache_key("get")?,
        search("beer")?.plain_cache_key("get")?
    );
    assert_ne!(
        wine.cache_key("get").await?,
        search("beer")?.cache_key("get").await?
    );
    // The same text is the same query, and a text can't pass for the end of the list.
    assert_eq!(
        wine.cache_key("get").await?,
        search("wine")?.cache_key("get").await?
    );
    assert_ne!(
        search("], pending_vectors: [] }")?.plain_cache_key("get")?,
        search("")?.plain_cache_key("get")?
    );
    Ok(())
}

#[laravel::test(app = app)]
async fn a_query_without_texts_ends_its_plain_key_with_the_bindings() -> laravel::Result<()> {
    let query = db::table("posts").filter(db::col("id").eq(1));
    let bindings = format!("|{:?}", query.to_sql()?.bindings());
    let key = query.cache_for(60).plain_cache_key("get")?;
    assert!(key.ends_with(&bindings), "{key}");
    Ok(())
}

const WINE: &str = "Napa Valley wineries";
const RUST: &str = "Rust web framework";
const DIMENSIONS: usize = 8;

#[model]
#[derive(Deserialize)]
struct Document {
    id: i64,
    title: String,
    embedding: Vector,
}

impl QueryCacheable for Document {
    fn query_cache_ttl() -> Option<Ttl> {
        Some(Ttl::seconds(3600))
    }
}

fn vector_app() -> Application {
    let (connection, url) = std::env::var("POSTGRES_URL").map_or_else(
        |_| ("sqlite", "sqlite::memory:".to_owned()),
        |url| ("pgsql", url),
    );
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("DB_CONNECTION", connection)
        .with_env("DATABASE_URL", url)
        .with_env("CACHE_STORE", "memory")
        .refresh_database()
        .with_events(|events, _| {
            laravel_query_cache::flush_on_write::<Document>(events);
        })
        .create()
}

/// The embedding of `text`: the same for the same text, and far from that of another one.
fn embed(text: &str) -> Vector {
    Vector::from(ai::fake_embedding_for(text, DIMENSIONS).to_vec())
}

/// A table of two documents, embedded from `WINE` and `RUST`, and the fake that embeds the texts
/// of the searches. `None` without a PostgreSQL server; one without pgvector fails the test.
#[track_caller]
fn documents() -> impl Future<Output = laravel::Result<Option<EmbeddingsFake>>> {
    let server = std::env::var("POSTGRES_URL").is_ok();
    if !server {
        skip("set POSTGRES_URL to a server with pgvector to search vectors");
    }
    async move {
        if !server {
            return Ok(None);
        }
        let connection = db::default_connection()?;
        for sql in [
            "create extension if not exists vector",
            "create table documents \
             (id bigserial primary key, title text not null, embedding vector(8) not null)",
        ] {
            connection.query(sql).unprepared().await?;
        }
        db::table("documents")
            .insert([
                values! { title: "Napa Guide", embedding: db::vector(embed(WINE)) },
                values! { title: "Rust Guide", embedding: db::vector(embed(RUST)) },
            ])
            .await?;
        Ok(Some(ai::fake_embeddings().reply_with(|request| {
            request
                .texts()
                .into_iter()
                .map(|text| ai::fake_embedding_for(text, DIMENSIONS))
                .collect::<Vec<_>>()
        })))
    }
}

fn titles(documents: Vec<Document>) -> Vec<String> {
    documents
        .into_iter()
        .map(|document| document.title)
        .collect()
}

#[laravel::test(app = vector_app)]
async fn model_searches_by_text_are_cached_apart_until_a_write() -> laravel::Result<()> {
    let Some(fake) = documents().await? else {
        return Ok(());
    };
    let search = |text: &str| {
        Document::query()
            .similar_to(Document::embedding, text, 0.9)
            .cached()
    };

    // Each search finds its own document.
    assert_eq!(titles(search(WINE).get().await?), ["Napa Guide"]);
    assert_eq!(titles(search(RUST).get().await?), ["Rust Guide"]);
    fake.assert_generated_times(2);

    // Repeated, both come from the cache: a silent write isn't visible.
    rename_silently("documents", 1, "title", "Sonoma Guide").await?;
    assert_eq!(titles(search(WINE).get().await?), ["Napa Guide"]);
    assert_eq!(titles(search(RUST).get().await?), ["Rust Guide"]);
    assert_eq!(
        titles(search(WINE).dont_cache().get().await?),
        ["Sonoma Guide"]
    );

    // A model write flushes them, and the searches run again.
    let mut rust = search(RUST).first().await?.expect("a document");
    update!(rust {
        title: "Laravel Guide"
    })
    .await?;
    assert_eq!(titles(search(WINE).get().await?), ["Sonoma Guide"]);
    assert_eq!(titles(search(RUST).get().await?), ["Laravel Guide"]);
    create!(Document {
        title: "Cellar Guide",
        embedding: embed(WINE)
    })
    .await?;
    assert_eq!(search(WINE).count().await?, 2);
    assert_eq!(search(RUST).count().await?, 1);
    Ok(())
}

#[laravel::test(app = vector_app)]
async fn model_searches_by_vector_are_cached_apart_until_a_write() -> laravel::Result<()> {
    let Some(fake) = documents().await? else {
        return Ok(());
    };
    let search = |text: &str| {
        Document::query()
            .similar_to(Document::embedding, embed(text), 0.9)
            .cached()
    };

    assert_eq!(titles(search(WINE).get().await?), ["Napa Guide"]);
    assert_eq!(titles(search(RUST).get().await?), ["Rust Guide"]);
    rename_silently("documents", 1, "title", "Sonoma Guide").await?;
    let cached = search(WINE).get().await?;
    assert_eq!(cached[0].title, "Napa Guide");
    // The embedding survives the cache's JSON.
    assert_eq!(cached[0].embedding, embed(WINE));

    search(RUST)
        .first()
        .await?
        .expect("a document")
        .delete()
        .await?;
    assert_eq!(titles(search(WINE).get().await?), ["Sonoma Guide"]);
    assert!(search(RUST).get().await?.is_empty());
    fake.assert_nothing_generated();
    Ok(())
}

#[laravel::test(app = vector_app)]
async fn raw_searches_by_text_are_cached_apart_until_flushed() -> laravel::Result<()> {
    let Some(_fake) = documents().await? else {
        return Ok(());
    };
    let search = |text: &str| {
        db::table("documents")
            .similar_to("embedding", text, 0.9)
            .cache_for(60)
            .cache_tags(["documents"])
    };
    // Ordered by distance instead of filtered: the text is only in the `order by`.
    let nearest = |text: &str| {
        db::table("documents")
            .order_by(col("embedding").cosine_distance(text))
            .cache_for(60)
            .cache_tags(["documents"])
    };

    assert_eq!(search(WINE).pluck::<String>("title").await?, ["Napa Guide"]);
    assert_eq!(search(RUST).pluck::<String>("title").await?, ["Rust Guide"]);
    let first = nearest(WINE).value::<String>("title").await?;
    assert_eq!(first.as_deref(), Some("Napa Guide"));
    let first = nearest(RUST).value::<String>("title").await?;
    assert_eq!(first.as_deref(), Some("Rust Guide"));

    rename_silently("documents", 1, "title", "Sonoma Guide").await?;
    assert_eq!(search(WINE).pluck::<String>("title").await?, ["Napa Guide"]);
    flush_tags(&["documents"]).await?;
    assert_eq!(
        search(WINE).pluck::<String>("title").await?,
        ["Sonoma Guide"]
    );
    Ok(())
}
