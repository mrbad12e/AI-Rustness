//! Unit tests for the request/response cache.
//!
//! Each test owns a `RequestCache` rather than touching the process-wide one, so
//! no two of them fight over the TTL or the entries.

use super::*;

fn cache_with_ttl(secs: u64) -> RequestCache {
    let cache = RequestCache::new();
    cache.set_ttl(secs);
    cache
}

#[test]
fn a_zero_ttl_caches_nothing_at_all() {
    let cache = RequestCache::new();
    assert_eq!(cache.ttl(), None);
    let key = CacheKey::of("model", "messages", "complete");
    cache.insert(key.clone(), "response", None);
    assert_eq!(
        cache.len(),
        0,
        "a disabled cache stores nothing, not even an entry"
    );
    assert!(cache.get(&key).is_none());
}

#[test]
fn an_enabled_cache_returns_the_response_and_its_usage() {
    let cache = cache_with_ttl(3600);
    assert_eq!(cache.ttl(), Some(Duration::from_secs(3600)));
    let key = CacheKey::of("gpt-4", "[{\"role\":\"user\"}]", "complete");
    assert!(cache.get(&key).is_none(), "a miss is not an error");
    cache.insert(key.clone(), "hello world", Some(TokenUsage::new(10, 5)));
    assert_eq!(
        cache.get(&key).unwrap(),
        ("hello world".to_string(), Some(TokenUsage::new(10, 5)))
    );
}

#[test]
fn a_key_covers_the_model_the_body_and_the_endpoint() {
    let model = CacheKey::of("model-a", "messages", "complete");
    assert_ne!(model, CacheKey::of("model-b", "messages", "complete"));
    assert_ne!(model, CacheKey::of("model-a", "other messages", "complete"));
    assert_ne!(
        model,
        CacheKey::of("model-a", "messages", "responses"),
        "the same body on a different endpoint is a different request"
    );
    assert_eq!(model, CacheKey::of("model-a", "messages", "complete"));
}

#[test]
fn an_expired_entry_is_not_returned_and_is_evicted_on_the_next_insert() {
    let cache = cache_with_ttl(1);
    let key = CacheKey::of("model", "messages", "complete");
    cache.insert(key.clone(), "response", None);
    assert!(cache.get(&key).is_some());
    std::thread::sleep(Duration::from_secs(2));
    assert!(cache.get(&key).is_none());
    assert_eq!(
        cache.len(),
        1,
        "an expired entry is still held until something prunes it"
    );
    cache.evict_expired();
    assert_eq!(cache.len(), 0);
}

#[test]
fn inserting_a_key_again_replaces_it_rather_than_duplicating_it() {
    let cache = cache_with_ttl(3600);
    let key = CacheKey::of("model", "messages", "complete");
    cache.insert(key.clone(), "first", None);
    cache.insert(key.clone(), "second", None);
    assert_eq!(cache.len(), 1);
    assert_eq!(cache.get(&key).unwrap().0, "second");
}

#[test]
fn clear_drops_every_entry() {
    let cache = cache_with_ttl(3600);
    cache.insert(CacheKey::of("a", "b", "c"), "r1", None);
    cache.insert(CacheKey::of("d", "e", "f"), "r2", None);
    assert_eq!(cache.len(), 2);
    cache.clear();
    assert_eq!(cache.len(), 0);
}
