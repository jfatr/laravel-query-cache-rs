//! Process-wide defaults, and the hook that scopes keys (for example per tenant).

use std::fmt;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

/// Resolves an extra key segment for the current context, such as the current tenant's id.
///
/// The segment goes in front of every entry key and every tag key, so two scopes never read
/// each other's entries and flushing a tag in one scope leaves the other scopes alone.
pub type KeyScope = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// Process-wide settings of the query cache.
///
/// The PHP package has no config file: each model or query sets its own TTL, prefix, tags and
/// driver. These settings are the defaults those per-model and per-query values override, plus
/// the [`scope`](Self::scope) hook that multi-tenancy needs.
#[derive(Clone)]
pub struct Config {
    /// When `false`, every query runs against the database and nothing is written to the cache.
    /// Flushing still works. Defaults to `true`.
    pub enabled: bool,
    /// The cache store queries use when neither the model nor the query names one (PHP's
    /// `$cacheDriver`). `None` is the application's default store.
    pub store: Option<String>,
    /// The key prefix when neither the model nor the query sets one. PHP's default is `leqc`.
    pub prefix: String,
    /// The namespace of the keys that hold each tag's current version.
    pub tag_namespace: String,
    /// The lifetime of "forever" entries and of tag versions. Stores need a finite TTL (Redis
    /// rejects `PX` values that overflow), so forever means this long. Defaults to 5 years.
    pub forever: Duration,
    /// Optional hook that adds a segment in front of every key; see [`KeyScope`].
    pub scope: Option<KeyScope>,
    /// The cache stores to treat as failover stores, in which tagged queries aren't cached.
    /// `None`, the default, reads it from the cache configuration (`cache.stores`). laravel-rust
    /// can't tell what a store replaced with `CacheManager::add_store` is, so an application that
    /// replaces stores at boot lists its failover stores here (`Some(vec![])` for none).
    pub failover_stores: Option<Vec<String>>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            store: None,
            prefix: "leqc".to_owned(),
            tag_namespace: "leqc-tags".to_owned(),
            forever: Duration::from_secs(5 * 365 * 24 * 60 * 60),
            scope: None,
            failover_stores: None,
        }
    }
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("enabled", &self.enabled)
            .field("store", &self.store)
            .field("prefix", &self.prefix)
            .field("tag_namespace", &self.tag_namespace)
            .field("forever", &self.forever)
            .field("scope", &self.scope.as_ref().map(|_| "Fn"))
            .field("failover_stores", &self.failover_stores)
            .finish()
    }
}

impl Config {
    /// The current key scope segment, including its trailing `:`, or an empty string.
    ///
    /// `%` and `:` in the segment are escaped, so the first `:` of a key always ends the scope:
    /// the scope `eu` with the prefix `west:report` and the scope `eu:west` with the prefix
    /// `report` can't produce the same key.
    pub(crate) fn scope_segment(&self) -> String {
        self.scope
            .as_ref()
            .and_then(|scope| scope())
            .map(|segment| format!("{}:", escape(&segment)))
            .unwrap_or_default()
    }
}

/// `value` with `%` and `:` escaped, so it never holds the `:` that separates key segments.
pub(crate) fn escape(value: &str) -> String {
    value.replace('%', "%25").replace(':', "%3A")
}

static CONFIG: RwLock<Option<Arc<Config>>> = RwLock::new(None);

/// Replace the process-wide settings. Call it once while the application boots.
pub fn configure(config: Config) {
    *CONFIG.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(config));
}

/// Change the process-wide settings.
///
/// The closure runs on a copy, without holding any lock, so it may call [`config`]. Meant for
/// boot time: two `update`s running at once may overwrite each other (the last one wins).
pub fn update(change: impl FnOnce(&mut Config)) {
    let mut config = Config::clone(&config());
    change(&mut config);
    *CONFIG.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(config));
}

/// The current process-wide settings.
#[must_use]
pub fn config() -> Arc<Config> {
    CONFIG
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
        .unwrap_or_default()
}
