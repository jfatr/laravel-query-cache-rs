//! The process-wide settings: switching the cache off, the default prefix, and key scopes
//! (what multi-tenancy plugs into). One test, because the settings are global to the binary.

mod common;

use std::sync::{Arc, Mutex};

use common::*;
use laravel_query_cache::{CacheQuery, QueryCacheable};

static TENANT: Mutex<Option<String>> = Mutex::new(None);

fn tenant(id: Option<&str>) {
    *TENANT.lock().unwrap() = id.map(str::to_owned);
}

#[laravel::test(app = sqlite)]
async fn global_settings_switch_prefix_and_scope_keys() -> laravel::Result<()> {
    let bob = || User::query().filter(User::id.eq(2)).cache_for(60);

    // Disabled: every query reaches the database.
    laravel_query_cache::update(|config| config.enabled = false);
    assert_eq!(bob().first().await?.unwrap().name, "Bob");
    rename_silently("users", 2, "name", "Rob").await?;
    assert_eq!(bob().first().await?.unwrap().name, "Rob");

    // A global prefix replaces `leqc` where the model and the query set none.
    laravel_query_cache::update(|config| {
        config.enabled = true;
        config.prefix = "app-qc".into();
    });
    assert!(bob().cache_key("first").await?.starts_with("app-qc:"));
    assert!(
        Country::cached()
            .cache_key("get")
            .await?
            .starts_with("{country}:")
    );

    // A scope puts the tenant in front of entry keys and tag keys.
    laravel_query_cache::update(|config| {
        config.scope = Some(Arc::new(|| TENANT.lock().unwrap().clone()));
    });
    tenant(Some("t1"));
    assert!(bob().cache_key("first").await?.starts_with("t1:app-qc:"));
    assert_eq!(bob().first().await?.unwrap().name, "Rob");

    rename_silently("users", 2, "name", "Robert").await?;
    tenant(Some("t2"));
    // Another tenant doesn't see t1's entry...
    assert_eq!(bob().first().await?.unwrap().name, "Robert");
    rename_silently("users", 2, "name", "Bobby").await?;
    // ...and flushing in t2 leaves t1's entries alone.
    User::flush_query_cache().await?;
    assert_eq!(bob().first().await?.unwrap().name, "Bobby");
    tenant(Some("t1"));
    assert_eq!(bob().first().await?.unwrap().name, "Rob");

    // A scope with a `:` is escaped, so its boundary stays clear.
    tenant(Some("eu:west"));
    assert!(
        bob()
            .cache_key("first")
            .await?
            .starts_with("eu%3Awest:app-qc:")
    );

    // `update` may read the settings from its closure.
    laravel_query_cache::update(|config| {
        config.prefix = format!("{}-2", laravel_query_cache::config().prefix)
    });
    assert_eq!(laravel_query_cache::config().prefix, "app-qc-2");

    // No tenant: unscoped keys.
    tenant(None);
    assert!(bob().cache_key("first").await?.starts_with("app-qc-2:"));
    laravel_query_cache::configure(laravel_query_cache::Config::default());
    assert_eq!(laravel_query_cache::config().prefix, "leqc");
    Ok(())
}
