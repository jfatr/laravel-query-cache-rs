//! How long a cached result lives.

use std::time::Duration;

/// How long a query's result stays cached (PHP's `cacheFor` argument).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ttl {
    /// Cache for this long.
    For(Duration),
    /// Cache "forever" (PHP's `cacheForever()`), which lasts
    /// [`Config::forever`](crate::Config::forever).
    Forever,
}

impl Ttl {
    /// A TTL of `seconds`. As in PHP, zero means [`Ttl::Forever`].
    #[must_use]
    pub const fn seconds(seconds: u64) -> Self {
        if seconds == 0 {
            Self::Forever
        } else {
            Self::For(Duration::from_secs(seconds))
        }
    }

    pub(crate) fn duration(self, forever: Duration) -> Duration {
        match self {
            Self::For(duration) if !duration.is_zero() => duration,
            _ => forever,
        }
    }
}

/// Seconds, as PHP's `cacheFor(3600)`. Zero means forever.
impl From<u64> for Ttl {
    fn from(seconds: u64) -> Self {
        Self::seconds(seconds)
    }
}

/// A zero duration means forever, as in PHP.
impl From<Duration> for Ttl {
    fn from(duration: Duration) -> Self {
        if duration.is_zero() {
            Self::Forever
        } else {
            Self::For(duration)
        }
    }
}
