//! Request/response cache for non-streaming, tool-less completions.
//!
//! Caches the assistant's response text (and usage) keyed by a hash of the
//! request payload, so repeated identical requests — such as `/compact` on the
//! same history, `/dream` with unchanged notes, or agent system-prompt
//! generation with the same input — return instantly without hitting the API.
//!
//! ## Scope
//!
//! Only [`complete`] and [`complete_responses`] use the cache. The main turn
//! loop (`run_turn`) is not cached: each tool round changes the history, so
//! exact matches are essentially impossible, and a cached tool-calling response
//! would replay stale tool calls.
//!
//! ## Safety
//!
//! The cache is content-addressed: the key covers the model, messages, tools,
//! and options, so a different request always gets a different key. Entries
//! expire after a configurable TTL (default: disabled). The cache is
//! process-scoped and in-memory; it does not survive restarts.
//!
//! ## Configuration
//!
//! The TTL is set by [`set_ttl`] (called once at startup from the project
//! config or the `HARNESS_CACHE_TTL_SECS` environment variable). A TTL of zero
//! (the default) disables caching entirely — no lookups, no inserts.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use chat_protocol::TokenUsage;

/// Environment variable that sets the cache TTL in seconds.
///
/// `HARNESS_CACHE_TTL_SECS=3600` enables caching with a one-hour TTL.
/// Zero or absent disables caching (the default).
pub const CACHE_TTL_ENV: &str = "HARNESS_CACHE_TTL_SECS";

/// One cached response.
struct CacheEntry {
    response: String,
    usage: Option<TokenUsage>,
    stored_at: Instant,
}

/// The request/response cache.
///
/// A standalone struct so tests can create their own instance instead of
/// fighting over the process-wide singleton. The global cache is one of these.
pub(crate) struct RequestCache {
    entries: Mutex<std::collections::HashMap<String, CacheEntry>>,
    ttl: Mutex<Duration>,
}

impl RequestCache {
    pub(crate) fn new() -> Self {
        Self {
            entries: Mutex::new(std::collections::HashMap::new()),
            ttl: Mutex::new(Duration::ZERO),
        }
    }

    fn current_ttl(&self) -> Option<Duration> {
        let ttl = *self.ttl.lock().unwrap_or_else(|e| e.into_inner());
        if ttl.is_zero() {
            None
        } else {
            Some(ttl)
        }
    }

    fn set_ttl(&self, secs: u64) {
        *self.ttl.lock().unwrap_or_else(|e| e.into_inner()) = Duration::from_secs(secs);
    }

    fn get(&self, key: &str) -> Option<(String, Option<TokenUsage>)> {
        let ttl = self.current_ttl()?;
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = entries.get(key)?;
        if entry.stored_at.elapsed() > ttl {
            return None;
        }
        Some((entry.response.clone(), entry.usage))
    }

    fn insert(&self, key: &str, response: &str, usage: Option<TokenUsage>) {
        let ttl = {
            let guard = self.ttl.lock().unwrap_or_else(|e| e.into_inner());
            *guard
        };
        if ttl.is_zero() {
            return;
        }
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.insert(
            key.to_string(),
            CacheEntry {
                response: response.to_string(),
                usage,
                stored_at: Instant::now(),
            },
        );
    }

    fn evict_expired(&self) {
        let ttl = {
            let guard = self.ttl.lock().unwrap_or_else(|e| e.into_inner());
            *guard
        };
        if ttl.is_zero() {
            return;
        }
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|_, entry| entry.stored_at.elapsed() <= ttl);
    }

    fn len(&self) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    fn clear(&self) {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

fn global_cache() -> &'static RequestCache {
    static CACHE: OnceLock<RequestCache> = OnceLock::new();
    CACHE.get_or_init(RequestCache::new)
}

/// Sets the cache TTL. Called once at startup.
///
/// A TTL of zero disables caching. The env var `HARNESS_CACHE_TTL_SECS`
/// overrides the value if set to a positive number.
pub fn set_ttl(secs: u64) {
    global_cache().set_ttl(secs);
}

/// Reads the TTL from the environment and applies it.
///
/// Called at startup after project config is loaded. The env var wins over
/// the config value, following the same pattern as the retry env vars.
pub fn apply_ttl_from_env(configured_secs: Option<u64>) {
    let secs = if let Some(value) = std::env::var(CACHE_TTL_ENV)
        .ok()
        .as_deref()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&v| v > 0)
    {
        value
    } else {
        configured_secs.unwrap_or(0)
    };
    set_ttl(secs);
}

/// Returns the current TTL, or `None` if caching is disabled.
pub fn ttl() -> Option<Duration> {
    global_cache().current_ttl()
}

/// Computes a cache key from the request components.
///
/// The key covers everything that affects the response: model, messages,
/// tools, and options. Two requests with the same key will get the same
/// response from the provider (assuming deterministic generation).
pub fn cache_key(model: &str, messages_json: &str, extra: &str) -> String {
    let mut hasher = DefaultHasher::new();
    model.hash(&mut hasher);
    messages_json.hash(&mut hasher);
    extra.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// Looks up a cached response. Returns `None` on miss, expiry, or disabled cache.
pub fn get(key: &str) -> Option<(String, Option<TokenUsage>)> {
    global_cache().get(key)
}

/// Stores a response in the cache. No-op when caching is disabled.
pub fn insert(key: &str, response: &str, usage: Option<TokenUsage>) {
    global_cache().insert(key, response, usage);
}

/// Removes expired entries. Called opportunistically on insert to prevent
/// unbounded growth.
pub fn evict_expired() {
    global_cache().evict_expired();
}

/// Returns the number of entries currently in the cache (including expired).
/// Useful for diagnostics.
pub fn len() -> usize {
    global_cache().len()
}

/// Clears all cached entries.
pub fn clear() {
    global_cache().clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each test gets its own cache instance, so parallel tests cannot
    /// interfere with each other's TTL or entries.
    fn test_cache() -> RequestCache {
        RequestCache::new()
    }

    #[test]
    fn disabled_cache_returns_none() {
        let c = test_cache();
        // TTL is zero by default (disabled).
        let key = cache_key("model", "messages", "extra");
        c.insert(&key, "response", None);
        assert!(c.get(&key).is_none());
    }

    #[test]
    fn enabled_cache_stores_and_retrieves() {
        let c = test_cache();
        c.set_ttl(3600);
        let key = cache_key("gpt-4", "[{\"role\":\"user\"}]", "tools");
        assert!(c.get(&key).is_none());
        c.insert(&key, "hello world", Some(TokenUsage::new(10, 5)));
        let (response, usage) = c.get(&key).unwrap();
        assert_eq!(response, "hello world");
        assert_eq!(usage, Some(TokenUsage::new(10, 5)));
    }

    #[test]
    fn different_keys_are_different() {
        let c = test_cache();
        c.set_ttl(3600);
        let key1 = cache_key("model-a", "messages", "");
        let key2 = cache_key("model-b", "messages", "");
        let key3 = cache_key("model-a", "other-messages", "");
        c.insert(&key1, "response-1", None);
        c.insert(&key2, "response-2", None);
        c.insert(&key3, "response-3", None);
        assert_eq!(c.get(&key1).unwrap().0, "response-1");
        assert_eq!(c.get(&key2).unwrap().0, "response-2");
        assert_eq!(c.get(&key3).unwrap().0, "response-3");
    }

    #[test]
    fn expired_entries_are_not_returned() {
        let c = test_cache();
        c.set_ttl(1);
        let key = cache_key("model", "messages", "");
        c.insert(&key, "response", None);
        // Should be present immediately.
        assert!(c.get(&key).is_some());
        // Wait for expiry.
        std::thread::sleep(Duration::from_secs(2));
        assert!(c.get(&key).is_none());
    }

    #[test]
    fn evict_expired_removes_old_entries() {
        let c = test_cache();
        c.set_ttl(1);
        let key = cache_key("model", "messages", "");
        c.insert(&key, "response", None);
        assert_eq!(c.len(), 1);
        std::thread::sleep(Duration::from_secs(2));
        c.evict_expired();
        assert_eq!(c.len(), 0);
    }

    #[test]
    fn clear_removes_all_entries() {
        let c = test_cache();
        c.set_ttl(3600);
        c.insert(&cache_key("a", "b", "c"), "r1", None);
        c.insert(&cache_key("d", "e", "f"), "r2", None);
        assert_eq!(c.len(), 2);
        c.clear();
        assert_eq!(c.len(), 0);
    }

    #[test]
    fn cache_key_is_deterministic() {
        let key1 = cache_key("model", "messages", "extra");
        let key2 = cache_key("model", "messages", "extra");
        assert_eq!(key1, key2);
    }

    #[test]
    fn set_ttl_configures_the_cache() {
        let c = test_cache();
        c.set_ttl(600);
        assert_eq!(c.current_ttl(), Some(Duration::from_secs(600)));
        c.set_ttl(3600);
        assert_eq!(c.current_ttl(), Some(Duration::from_secs(3600)));
        c.set_ttl(0);
        assert_eq!(c.current_ttl(), None);
    }

    #[test]
    fn zero_ttl_means_disabled() {
        let c = test_cache();
        // Default TTL is zero.
        assert_eq!(c.current_ttl(), None);
        let key = cache_key("model", "messages", "");
        c.insert(&key, "response", None);
        assert!(c.get(&key).is_none());
    }
}
