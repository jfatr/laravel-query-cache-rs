//! Caching model and raw queries, keys, tags, flushing and invalidation on write.

mod common;

use common::*;
use laravel::db::{self, col};
use laravel::model::{create, update};
use laravel::testing::prelude::*;
use laravel_query_cache::{CacheQuery, QueryCacheable, flush_tags};

fn titles(posts: &[Post]) -> Vec<&str> {
    posts.iter().map(|post| post.title.as_str()).collect()
}

#[laravel::test(app = app)]
async fn model_queries_with_a_default_ttl_are_cached_until_flushed() -> laravel::Result<()> {
    let query = || Post::query().order_by(Post::id).cached();

    assert_eq!(titles(&query().get().await?), ["Rust", "PHP", "Go"]);
    rename_silently("posts", 1, "title", "Rust 2024").await?;

    // Served from the cache: the silent write isn't visible...
    assert_eq!(titles(&query().get().await?), ["Rust", "PHP", "Go"]);
    // ...except to a query that opts out.
    let fresh = query().dont_cache().get().await?;
    assert_eq!(titles(&fresh), ["Rust 2024", "PHP", "Go"]);

    Post::flush_query_cache().await?;
    assert_eq!(titles(&query().get().await?), ["Rust 2024", "PHP", "Go"]);
    Ok(())
}

#[laravel::test(app = app)]
async fn a_model_without_a_ttl_is_cached_only_when_the_query_asks() -> laravel::Result<()> {
    let first = || User::query().order_by(User::id);
    assert!(first().cached().should_avoid_cache());

    assert_eq!(first().cached().first().await?.unwrap().name, "Ann");
    rename_silently("users", 1, "name", "Anne").await?;
    // No TTL: straight to the database.
    assert_eq!(first().cached().first().await?.unwrap().name, "Anne");

    // `User::cacheFor(60)` in PHP.
    let cached = || User::cache_query_for(60).query(|q| q.order_by(User::id));
    assert_eq!(cached().first().await?.unwrap().name, "Anne");
    rename_silently("users", 1, "name", "Annie").await?;
    assert_eq!(cached().first().await?.unwrap().name, "Anne");
    // `dont_cache_if(false)` keeps caching; `true` bypasses it.
    assert_eq!(
        cached().dont_cache_if(false).first().await?.unwrap().name,
        "Anne"
    );
    assert_eq!(
        cached().dont_cache_if(true).first().await?.unwrap().name,
        "Annie"
    );
    Ok(())
}

#[laravel::test(app = app)]
async fn keys_come_from_the_sql_and_its_bindings() -> laravel::Result<()> {
    let views_over = |n: i64| Post::query().filter(Post::views.gt(n)).cached();

    let plain = views_over(15).plain_cache_key("get")?;
    assert!(plain.contains("|get|"), "{plain}");
    assert!(plain.contains("select"), "{plain}");
    assert!(
        plain.contains("Integer(15)") || plain.contains("15"),
        "{plain}"
    );
    assert_ne!(plain, views_over(16).plain_cache_key("get")?);
    assert_ne!(plain, views_over(15).plain_cache_key("count")?);

    // Same SQL and bindings, same key; hashed by default, under the default prefix.
    let key = views_over(15).cache_key("get").await?;
    assert_eq!(key, views_over(15).cache_key("get").await?);
    assert!(key.starts_with("leqc:"), "{key}");
    assert_eq!(key.len(), "leqc:".len() + 64);
    assert_ne!(key, views_over(16).cache_key("get").await?);

    // A plain key keeps the SQL readable; a prefix replaces `leqc`.
    let readable = views_over(15)
        .cache_prefix("posts")
        .with_plain_key()
        .cache_key("get")
        .await?;
    assert!(readable.starts_with("posts:"), "{readable}");
    assert!(readable.ends_with(&plain), "{readable}");

    // Different bindings really are cached apart.
    assert_eq!(views_over(15).count().await?, 2);
    assert_eq!(views_over(25).count().await?, 1);
    Ok(())
}

#[laravel::test(app = app)]
async fn a_model_prefix_and_base_tags_are_used_by_its_queries() -> laravel::Result<()> {
    let codes = || Country::query().order_by(Country::id).cached();
    let key = codes().cache_key("get").await?;
    assert!(key.starts_with("{country}:"), "{key}");
    assert_eq!(codes().all_tags(), ["{country}"]);

    assert_eq!(codes().pluck_codes().await?, ["ES", "FR"]);
    rename_silently("countries", 1, "code", "PT").await?;
    assert_eq!(codes().pluck_codes().await?, ["ES", "FR"]);

    // `Country::flushQueryCache()` flushes the overridden base tag.
    Country::flush_query_cache().await?;
    assert_eq!(codes().pluck_codes().await?, ["PT", "FR"]);
    Ok(())
}

trait PluckCodes {
    async fn pluck_codes(&self) -> laravel::Result<Vec<String>>;
}

impl PluckCodes for laravel_query_cache::CachedQuery<Country> {
    async fn pluck_codes(&self) -> laravel::Result<Vec<String>> {
        Ok(self.get().await?.into_iter().map(|c| c.code).collect())
    }
}

#[laravel::test(app = app)]
async fn tags_flush_only_the_queries_that_carry_them() -> laravel::Result<()> {
    let tagged = |tag: &str| {
        User::query()
            .filter(User::id.eq(1))
            .cache_for(600)
            .cache_tags([tag])
    };
    let a = || tagged("a");
    let b = || tagged("b").append_cache_tags(["c", "b"]);
    assert_eq!(b().all_tags(), ["b", "c", std::any::type_name::<User>()]);

    assert_eq!(a().first().await?.unwrap().name, "Ann");
    assert_eq!(b().first().await?.unwrap().name, "Ann");
    rename_silently("users", 1, "name", "Anne").await?;

    flush_tags(&["a"]).await?;
    assert_eq!(a().first().await?.unwrap().name, "Anne");
    assert_eq!(b().first().await?.unwrap().name, "Ann");

    // `Post::flushQueryCache(['c'])`: explicit tags through a model.
    Post::flush_query_cache_tags(&["c"]).await?;
    assert_eq!(b().first().await?.unwrap().name, "Anne");

    // Clearing the base tags leaves a query that only its own tags flush.
    let unbased = || tagged("a").cache_base_tags(Vec::<String>::new());
    assert_eq!(unbased().all_tags(), ["a"]);
    Ok(())
}

#[laravel::test(app = app)]
async fn creating_updating_and_deleting_a_model_flushes_its_queries(
    app: Application,
) -> laravel::Result<()> {
    let count = || Post::query().cached();
    assert_eq!(count().count().await?, 3);

    let mut post = create!(Post {
        user_id: 2,
        title: "Zig",
        views: 1
    })
    .await?;
    assert_eq!(count().count().await?, 4, "created flushes");

    let by_title = || Post::query().filter(Post::title.eq("Zig")).cached();
    assert!(by_title().exists().await?);
    update!(post { title: "Odin" }).await?;
    assert!(!by_title().exists().await?, "updated flushes");

    let total = count().count().await?;
    post.delete().await?;
    assert_eq!(count().count().await?, total - 1, "deleted flushes");

    // Writes through a query fire no model events, so the cache stays as it was.
    assert_eq!(count().count().await?, 3);
    Post::query().filter(Post::id.eq(1)).delete().await?;
    app.assert_database_count("posts", 2).await;
    assert_eq!(count().count().await?, 3);
    Ok(())
}

#[laravel::test(app = app)]
async fn a_custom_invalidation_flushes_its_own_tags() -> laravel::Result<()> {
    let spain = || {
        Country::query()
            .filter(Country::code.eq("ES"))
            .cached()
            .cache_base_tags(Vec::<String>::new())
            .cache_tags(["country:1"])
    };
    assert!(spain().exists().await?);
    rename_silently("countries", 1, "code", "XX").await?;
    assert!(spain().exists().await?);

    // Updating France invalidates `{country}` and `country:2`, not `country:1`.
    let mut france = Country::cached().find(2).await?.unwrap();
    update!(france { code: "FR2" }).await?;
    assert!(spain().exists().await?);

    let mut spain_model = Country::query()
        .filter(Country::id.eq(1))
        .first()
        .await?
        .unwrap();
    update!(spain_model { code: "ES3" }).await?;
    assert!(!spain().exists().await?);
    Ok(())
}

#[laravel::test(app = app)]
async fn find_and_relations_load_around_the_cache() -> laravel::Result<()> {
    let ann = || User::cache_query_for(60).with(User::posts);

    let user = ann().find(1).await?.unwrap();
    assert_eq!(user.name, "Ann");
    assert_eq!(user.posts.len(), 2);

    // The user comes from the cache, the relation is loaded fresh.
    rename_silently("users", 1, "name", "Anne").await?;
    create!(Post {
        user_id: 1,
        title: "Elixir",
        views: 5
    })
    .await?;
    let user = ann().find(1).await?.unwrap();
    assert_eq!(user.name, "Ann");
    assert_eq!(user.posts.len(), 3);

    let everyone = ann().query(|q| q.order_by(User::id)).get().await?;
    assert_eq!(
        everyone.iter().map(|u| u.posts.len()).collect::<Vec<_>>(),
        [3, 1]
    );
    assert!(ann().find(99).await?.is_none());
    Ok(())
}

#[derive(db::FromRow, serde::Serialize, serde::Deserialize, Debug, PartialEq)]
struct Row {
    id: i64,
    title: String,
}

#[laravel::test(app = app)]
async fn raw_query_builder_queries_are_cached_too() -> laravel::Result<()> {
    let posts = || {
        db::table("posts")
            .filter(col("views").gt(15))
            .order_by("id")
            .cache_for(60)
            .cache_tags(["posts-report"])
    };
    // A raw query has no defaults: not cached until it asks.
    assert!(db::table("posts").cached().should_avoid_cache());
    assert!(db::table("posts").cached().all_tags().is_empty());

    let rows: Vec<Row> = posts().get().await?;
    assert_eq!(rows.len(), 2);
    let first: Option<Row> = posts().first().await?;
    let titles: Vec<String> = posts().pluck("title").await?;
    let top: Option<i64> = posts().value("views").await?;
    let count = posts().count().await?;
    assert_eq!(
        (titles.clone(), top, count),
        (vec!["PHP".into(), "Go".into()], Some(30), 2)
    );

    rename_silently("posts", 2, "title", "Hack").await?;
    assert_eq!(posts().first::<Row>().await?, first);
    assert_eq!(posts().pluck::<String>("title").await?, titles);

    flush_tags(&["posts-report"]).await?;
    assert_eq!(posts().pluck::<String>("title").await?, ["Hack", "Go"]);
    // Forever is cached as well.
    let forever = || db::table("users").cache_forever();
    assert_eq!(forever().count().await?, 2);
    db::table("users")
        .insert(db::Values::new().set("name", "Cy"))
        .await?;
    assert_eq!(forever().count().await?, 2);
    Ok(())
}

#[laravel::test(app = app)]
async fn a_named_store_is_used_and_flushed_on_its_own() -> laravel::Result<()> {
    let query = || {
        User::query()
            .filter(User::id.eq(2))
            .cache_for(60)
            .cache_store("memory")
    };
    assert_eq!(query().first().await?.unwrap().name, "Bob");
    rename_silently("users", 2, "name", "Rob").await?;
    assert_eq!(query().first().await?.unwrap().name, "Bob");
    laravel_query_cache::flush_tags_in(Some("memory"), &[std::any::type_name::<User>()]).await?;
    assert_eq!(query().first().await?.unwrap().name, "Rob");
    Ok(())
}

#[laravel::test(app = app)]
async fn inside_a_transaction_the_cache_is_bypassed() -> laravel::Result<()> {
    let count = || Post::query().cached();
    assert_eq!(count().count().await?, 3);

    db::transaction(async |_tx| {
        create!(Post {
            user_id: 1,
            title: "Kotlin",
            views: 3
        })
        .await?;
        // Inside the transaction the query reads the database, not the cache...
        assert_eq!(count().count().await?, 4);
        Ok(())
    })
    .await?;
    // ...and the flush listener ran after the commit.
    assert_eq!(count().count().await?, 4);
    Ok(())
}

#[laravel::test(app = app)]
async fn a_rolled_back_read_never_reaches_the_cache() -> laravel::Result<()> {
    let titled = || {
        db::table("posts")
            .filter(col("title").eq("Ghost"))
            .cache_for(60)
    };
    let rolled_back: laravel::Result<()> = db::transaction(async |_tx| {
        db::table("posts")
            .insert(
                db::Values::new()
                    .set("user_id", 1)
                    .set("title", "Ghost")
                    .set("views", 0),
            )
            .await?;
        assert_eq!(titled().count().await?, 1);
        Err(laravel::Error::msg(ROLL_BACK))
    })
    .await;
    assert_rolled_back(rolled_back);
    assert_eq!(titled().count().await?, 0);
    Ok(())
}

#[laravel::test(app = app)]
async fn models_from_the_cache_keep_their_connection() -> laravel::Result<()> {
    use laravel::model::Model;

    let fresh = Post::query().filter(Post::id.eq(1)).first().await?.unwrap();
    let query = || Post::query().filter(Post::id.eq(1)).cached();
    let missed = query().first().await?.unwrap();
    let hit = query().first().await?.unwrap();
    let found = Post::cached().find(1).await?.unwrap();
    let listed = Post::cached().get().await?;

    let name = fresh.__connection().name();
    assert!(name.is_some());
    assert_eq!(missed.__connection().name(), name);
    assert_eq!(hit.__connection().name(), name);
    assert_eq!(found.__connection().name(), name);
    assert!(listed.iter().all(|post| post.__connection().name() == name));
    Ok(())
}

#[derive(db::FromRow, serde::Serialize, serde::Deserialize, Debug, PartialEq)]
struct Views {
    id: i64,
    views: i64,
}

#[laravel::test(app = app)]
async fn raw_queries_cache_each_row_type_apart() -> laravel::Result<()> {
    let posts = || db::table("posts").order_by("id").cache_for(60);
    assert_ne!(
        posts().cache_key_for::<Row>("get").await?,
        posts().cache_key_for::<Views>("get").await?
    );
    let rows: Vec<Row> = posts().get().await?;
    let views: Vec<Views> = posts().get().await?;
    assert_eq!(rows[0].title, "Rust");
    assert_eq!(views[0].views, 10);
    let titles: Vec<String> = posts().pluck("title").await?;
    let counts: Vec<i64> = posts().pluck("views").await?;
    assert_eq!((titles[0].as_str(), counts[0]), ("Rust", 10));
    Ok(())
}

#[laravel::test(app = app)]
async fn a_failover_store_never_caches_tagged_queries() -> laravel::Result<()> {
    // The framework's default config has a `failover` store (database, then memory).
    let query = || {
        Post::query()
            .filter(Post::id.eq(2))
            .cached()
            .cache_store("failover")
    };
    assert_eq!(query().first().await?.unwrap().title, "PHP");
    rename_silently("posts", 2, "title", "Hack").await?;
    assert_eq!(query().first().await?.unwrap().title, "Hack");
    // Flushing it never fails.
    laravel_query_cache::flush_tags_in(Some("failover"), &["anything"]).await?;
    Ok(())
}

#[laravel::test(app = app)]
async fn duplicate_tags_and_base_tags_share_a_cache_key() -> laravel::Result<()> {
    let query = || db::table("posts").cached();
    let repeated = query()
        .cache_tags(["z", "a", "z"])
        .cache_base_tags(["a", "b"]);
    let unique = query().cache_tags(["b", "z", "a"]);
    assert_eq!(repeated.all_tags(), ["a", "b", "z"]);
    assert_eq!(
        repeated.cache_key("count").await?,
        unique.cache_key("count").await?
    );
    Ok(())
}

#[laravel::test(app = app)]
async fn empty_flush_does_not_resolve_an_unused_store() -> laravel::Result<()> {
    laravel_query_cache::flush_tags_in::<&str>(Some("not-configured"), &[]).await
}

#[laravel::test(app = app)]
async fn streaming_keys_match_the_existing_tagged_key_format() -> laravel::Result<()> {
    use sha2::{Digest, Sha256};
    use std::time::Duration;
    for (tag, version) in [("alpha", "v1"), ("beta", "v2")] {
        laravel::cache::put(
            &format!("leqc-tags:{tag}"),
            version,
            Duration::from_secs(60),
        )
        .await?;
    }
    let query = db::table("posts")
        .cache_for(60)
        .cache_tags(["beta", "alpha", "beta"]);
    let plain = query.plain_cache_key("count")?;
    let namespace = "\nleqc\nv1|v2";
    let digest = hex::encode(Sha256::digest(format!("{namespace}\n{plain}")));
    assert_eq!(query.cache_key("count").await?, format!("leqc:{digest}"));
    let short = hex::encode(Sha256::digest(namespace));
    assert_eq!(
        query.with_plain_key().cache_key("count").await?,
        format!("leqc:{}:{plain}", &short[..16])
    );
    Ok(())
}

#[laravel::test(app = app)]
async fn a_rolled_back_model_write_flushes_nothing() -> laravel::Result<()> {
    let count = || Post::query().cached();
    assert_eq!(count().count().await?, 3);
    // A row behind the cache's back shows only once something flushes the posts.
    db::table("posts")
        .insert(
            db::Values::new()
                .set("user_id", 2)
                .set("title", "Silent")
                .set("views", 0),
        )
        .await?;
    assert_eq!(count().count().await?, 3);

    let rolled_back: laravel::Result<()> = db::transaction(async |_tx| {
        create!(Post {
            user_id: 1,
            title: "Ghost",
            views: 0
        })
        .await?;
        Err(laravel::Error::msg(ROLL_BACK))
    })
    .await;
    assert_rolled_back(rolled_back);
    assert_eq!(
        count().count().await?,
        3,
        "the rollback discarded the flush"
    );

    db::transaction(async |_tx| {
        create!(Post {
            user_id: 1,
            title: "Kept",
            views: 0
        })
        .await?;
        Ok(())
    })
    .await?;
    assert_eq!(count().count().await?, 5, "the commit flushed");
    Ok(())
}

#[laravel::test(app = app)]
async fn constrained_loads_run_around_the_cache() -> laravel::Result<()> {
    let popular = || {
        User::cache_query_for(60)
            .with_where(User::posts, Post::views.gt(25))
            .query(|q| q.order_by(User::id))
    };
    let users = popular().get().await?;
    assert_eq!(titles(&users[0].posts), ["PHP"]);
    assert!(users[1].posts.is_empty(), "parents without a match stay");

    // The users come from the cache, the constrained relation is loaded fresh.
    rename_silently("users", 1, "name", "Anne").await?;
    create!(Post {
        user_id: 2,
        title: "Elixir",
        views: 50
    })
    .await?;
    let users = popular().get().await?;
    assert_eq!(users[0].name, "Ann");
    assert_eq!(titles(&users[1].posts), ["Elixir"]);
    let ann = popular().find(1).await?.unwrap();
    assert_eq!(titles(&ann.posts), ["PHP"]);
    Ok(())
}

#[laravel::test(app = app)]
async fn required_relations_filter_the_cached_query_and_load_around_it() -> laravel::Result<()> {
    create!(User { id: 3, name: "Cy" }).await?;

    let authors = || {
        User::cache_query_for(60)
            .with_required(User::posts)
            .query(|q| q.order_by(User::id))
    };
    let users = authors().get().await?;
    assert_eq!(users.iter().map(|u| u.id).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(titles(&users[1].posts), ["Go"]);

    let popular = || {
        User::cache_query_for(60)
            .with_required_where(User::posts, Post::views.gt(25))
            .query(|q| q.order_by(User::id))
    };
    let users = popular().get().await?;
    assert_eq!(users.iter().map(|u| u.id).collect::<Vec<_>>(), [1]);
    assert_eq!(titles(&users[0].posts), ["PHP"]);

    // The filter is cached with the query; the load is not.
    create!(Post {
        user_id: 3,
        title: "Zig",
        views: 40
    })
    .await?;
    create!(Post {
        user_id: 1,
        title: "Odin",
        views: 60
    })
    .await?;
    let users = popular().get().await?;
    assert_eq!(users.iter().map(|u| u.id).collect::<Vec<_>>(), [1]);
    assert_eq!(titles(&users[0].posts), ["PHP", "Odin"]);
    assert_eq!(
        authors()
            .get()
            .await?
            .iter()
            .map(|u| u.id)
            .collect::<Vec<_>>(),
        [1, 2]
    );
    Ok(())
}

#[laravel::test(app = app)]
async fn a_read_from_the_write_connection_skips_the_cache() -> laravel::Result<()> {
    let from_writer = || Post::query().use_write_connection().cached();
    assert_eq!(from_writer().count().await?, 3);
    assert_eq!(Post::query().cached().count().await?, 3);
    rename_silently("posts", 1, "title", "use_write_connection: true }").await?;
    db::table("posts").filter(col("id").eq(3)).delete().await?;
    assert_eq!(
        from_writer().count().await?,
        2,
        "the writer read reaches the database"
    );
    assert_eq!(
        Post::query().cached().count().await?,
        3,
        "other reads stay cached"
    );
    // A binding that spells the flag doesn't turn it on.
    let spelled = || {
        Post::query()
            .filter(Post::title.eq(", use_write_connection: true }"))
            .cached()
    };
    assert!(!spelled().exists().await?);
    rename_silently("posts", 2, "title", ", use_write_connection: true }").await?;
    assert!(!spelled().exists().await?, "still cached");
    // Nor does a binding that spells a lock.
    let locked_title = ", lock: Some(Lock { strength: Update, wait: Wait }) }";
    let spelled_lock = || Post::query().filter(Post::title.eq(locked_title)).cached();
    assert!(!spelled_lock().exists().await?);
    rename_silently("posts", 2, "title", locked_title).await?;
    assert!(!spelled_lock().exists().await?, "still cached");
    // A locking read skips the cache before resolving its store.
    let locked = Post::query()
        .lock_for_update()
        .cached()
        .cache_store("not-configured")
        .count()
        .await?;
    assert_eq!(locked, 2);
    Ok(())
}
