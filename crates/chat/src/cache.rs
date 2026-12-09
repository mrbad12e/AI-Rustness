//! Request/response cache for non-streaming, tool-less completions.
//!
//! Only [`crate::complete`] and [`crate::complete_responses`] use it. `run_turn`
//! deliberately does not: every tool round changes the history, so an exact match
//! is essentially impossible and a cached tool-calling response would replay stale
//! calls.
//!
//! The cache is content-addressed — the key covers the model, the messages and
//! the endpoint kind — so a different request always gets a different key. It is
//! process-scoped and in-memory, and it is **off** until a TTL is set.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use chat_protocol::TokenUsage;

/// `HARNESS_CACHE_TTL_SECS=3600` enables caching with a one-hour TTL; zero or
/// absent leaves it off, which is the default.
pub const CACHE_TTL_ENV: &str = "HARNESS_CACHE_TTL_SECS";

/// The content-addressed key for one request.
///
/// It covers everything that affects the reply, so two requests that agree on
/// all of it agree on the answer (assuming deterministic generation).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheKey(String);

impl CacheKey {
    /// The key for `model`'s answer to `body` on the `kind` endpoint.
    pub fn of(model: &str, body: &str, kind: &str) -> Self {
        let mut hasher = DefaultHasher::new();
        model.hash(&mut hasher);
        body.hash(&mut hasher);
        kind.hash(&mut hasher);
        Self(format!("{:016x}", hasher.finish()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One cached response, and the usage that was recorded for it.
struct CacheEntry {
    key: CacheKey,
    response: String,
    usage: Option<TokenUsage>,
    stored_at: Instant,
}

impl CacheEntry {
    /// Whether the entry is still inside the TTL.
    fn fresh(&self, ttl: Duration) -> bool {
        self.stored_at.elapsed() <= ttl
    }
}

/// The request/response cache: entries plus the TTL that governs them.
///
/// A standalone struct so tests can own an instance instead of fighting over the
/// process-wide singleton; the global cache is one of these.
#[derive(Default)]
pub(crate) struct RequestCache {
    entries: Mutex<Vec<CacheEntry>>,
    ttl: Mutex<Duration>,
}

impl RequestCache {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// The TTL in force, or `None` when caching is off.
    fn ttl(&self) -> Option<Duration> {
        let ttl = *self.ttl_guard();
        (!ttl.is_zero()).then_some(ttl)
    }

    pub(crate) fn set_ttl(&self, secs: u64) {
        *self.ttl_guard() = Duration::from_secs(secs);
    }

    /// A hit, or `None` on a miss, an expiry, or caching being off.
    pub(crate) fn get(&self, key: &CacheKey) -> Option<(String, Option<TokenUsage>)> {
        let ttl = self.ttl()?;
        let entries = self.entries_guard();
        let entry = entries.iter().find(|entry| entry.key == *key)?;
        entry
            .fresh(ttl)
            .then(|| (entry.response.clone(), entry.usage))
    }

    /// Records a response. A no-op when caching is off.
    pub(crate) fn insert(&self, key: CacheKey, response: &str, usage: Option<TokenUsage>) {
        let ttl = self.ttl_guard();
        if ttl.is_zero() {
            return;
        }
        let mut entries = self.entries_guard();
        entries.retain(|entry| entry.key != key && entry.fresh(*ttl));
        entries.push(CacheEntry {
            key,
            response: response.to_string(),
            usage,
            stored_at: Instant::now(),
        });
    }

    /// Entries still inside the TTL, expired ones dropped. Called on every insert
    /// so a long session cannot grow the cache without bound.
    pub(crate) fn evict_expired(&self) {
        let ttl = self.ttl_guard();
        if ttl.is_zero() {
            return;
        }
        self.entries_guard().retain(|entry| entry.fresh(*ttl));
    }

    pub(crate) fn len(&self) -> usize {
        self.entries_guard().len()
    }

    pub(crate) fn clear(&self) {
        self.entries_guard().clear();
    }

    fn entries_guard(&self) -> std::sync::MutexGuard<'_, Vec<CacheEntry>> {
        self.entries
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn ttl_guard(&self) -> std::sync::MutexGuard<'_, Duration> {
        self.ttl.lock().unwrap_or_else(|error| error.into_inner())
    }
}

fn global_cache() -> &'static RequestCache {
    static CACHE: OnceLock<RequestCache> = OnceLock::new();
    CACHE.get_or_init(RequestCache::new)
}

/// Sets the cache TTL. Called once at startup; zero disables caching.
pub fn set_ttl(secs: u64) {
    global_cache().set_ttl(secs);
}

/// Reads the TTL from the environment and applies it.
///
/// Called at startup after project config is loaded. The env var wins over the
/// configured value, the same way the retry env vars do.
pub fn apply_ttl_from_env(configured_secs: Option<u64>) {
    let from_env = std::env::var(CACHE_TTL_ENV)
        .ok()
        .as_deref()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|secs| *secs > 0);
    set_ttl(from_env.unwrap_or_else(|| configured_secs.unwrap_or(0)));
}

/// The TTL in force, or `None` if caching is disabled.
pub fn ttl() -> Option<Duration> {
    global_cache().ttl()
}

/// Looks up a cached response. `None` on a miss, an expiry, or a disabled cache.
pub fn get(key: &CacheKey) -> Option<(String, Option<TokenUsage>)> {
    global_cache().get(key)
}

/// Stores a response. A no-op when caching is disabled.
pub fn insert(key: CacheKey, response: &str, usage: Option<TokenUsage>) {
    global_cache().insert(key, response, usage);
}

/// Drops expired entries. Called opportunistically on insert.
pub fn evict_expired() {
    global_cache().evict_expired();
}

/// Entries currently held, expired ones included.
pub fn len() -> usize {
    global_cache().len()
}

/// Drops every entry.
pub fn clear() {
    global_cache().clear();
}

#[cfg(test)]
#[path = "../test/cache.rs"]
mod tests;