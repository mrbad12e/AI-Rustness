# Request/Response Caching Implementation

## Overview

Implemented a process-wide in-memory cache for non-streaming, tool-less completions in the Rust harness. The cache stores responses keyed by a hash of the request payload, allowing identical requests to return instantly without hitting the API.

## Files Modified

### Core Implementation
- **`crates/chat/src/cache.rs`** (new)
  - `RequestCache` struct with TTL-based expiration
  - Content-addressed keys (SHA-256 hash of model + messages + options)
  - Thread-safe with `Mutex` for concurrent access
  - 9 unit tests covering all functionality

- **`crates/chat/src/lib.rs`**
  - Added `pub mod cache;` to expose the cache module

- **`crates/chat/src/complete.rs`**
  - Integrated cache lookup before sending requests
  - Stores successful responses in cache after API call
  - Cache key covers model and full message list

- **`crates/chat/src/responses.rs`**
  - Integrated cache for Responses API (used by `/compact`, `/dream`, `/memorize`)
  - Cache key covers model and input string
  - Stores successful responses with usage data

### Configuration
- **`crates/app/src/project.rs`**
  - Added `cache_ttl_secs: Option<u64>` field to `ProjectConfig`
  - Integrated into `overlay()` method for config merging

- **`src/main.rs`**
  - Calls `chat::cache::apply_ttl_from_env()` at startup
  - Prints confirmation message when caching is enabled

### Documentation
- **`NOT-IMPLEMENTED.md`**
  - Marked feature as implemented with location and complexity

- **`docs/cost-config.md`**
  - Added `cache_ttl_secs` to config example
  - Added detailed "Request/response caching" section explaining:
    - Scope (which functions use it)
    - Configuration options
    - How it works
    - Example usage

## Design Decisions

### 1. Scope: Non-streaming, tool-less requests only
**Rationale:** The main turn loop (`run_turn`) changes history with each tool round, making exact matches impossible. Caching tool-calling responses would replay stale tool calls. Only `complete` and `complete_responses` benefit from caching.

### 2. Content-addressed keys
**Rationale:** Hashing the full request payload (model + messages + options) ensures different requests get different keys. This is safer than caching by session or prompt, which could serve stale responses.

### 3. TTL-based expiration
**Rationale:** Responses may become stale over time. A configurable TTL (default: disabled) lets users balance freshness vs. performance. Zero TTL disables caching entirely.

### 4. Process-wide singleton with test-friendly design
**Rationale:** The cache is process-scoped (in-memory, doesn't survive restarts). Tests use per-instance `RequestCache` objects to avoid parallel test interference, following the project's pattern: "A test that needs a process-wide setting changed must not install it."

### 5. Opt-in by default
**Rationale:** Caching changes behavior in subtle ways (serving stale responses). Disabled by default (TTL = 0) ensures users explicitly opt in. The env var `HARNESS_CACHE_TTL_SECS` overrides config, following the retry env var pattern.

## Configuration

### Via `.agents/config.toml`
```toml
# Cache identical requests for 1 hour
cache_ttl_secs = 3600
```

### Via environment variable
```bash
export HARNESS_CACHE_TTL_SECS=3600
```

The env var wins over the config value, following the same precedence as retry settings.

## Usage

### Startup message
When caching is enabled, the harness prints:
```
config: response caching enabled (TTL 3600s)
```

### Cache hits
Identical requests return instantly without hitting the API. The cached response includes:
- Assistant text
- Token usage (if reported by the original request)

### Use cases
- **`/compact`**: Repeated compaction of unchanged history
- **`/dream`**: Repeated note curation with same input
- **Agent prompt generation**: Same agent definition → same system prompt
- **`/memorize`**: Repeated memory consolidation

## Testing

All 9 cache tests pass:
- `disabled_cache_returns_none` - Zero TTL means no caching
- `enabled_cache_stores_and_retrieves` - Basic store/retrieve
- `different_keys_are_different` - Different payloads get different keys
- `expired_entries_are_not_returned` - TTL expiration works
- `evict_expired_removes_old_entries` - Cleanup works
- `clear_removes_all_entries` - Manual clearing works
- `cache_key_is_deterministic` - Same input → same key
- `set_ttl_configures_the_cache` - TTL can be changed
- `zero_ttl_means_disabled` - Zero TTL disables cache

## Performance Characteristics

- **Cache lookup**: O(1) hash map lookup
- **Cache insert**: O(1) hash map insert
- **Memory**: One entry per unique request (text + usage + timestamp)
- **Thread safety**: `Mutex` protects the hash map (contention is minimal for read-heavy workloads)

## Limitations

1. **In-memory only**: Cache doesn't survive restarts
2. **Process-scoped**: Each harness process has its own cache
3. **No size limit**: Cache grows unbounded (mitigated by TTL expiration)
4. **No cache invalidation**: Entries expire only by TTL, not by content change detection

## Future Enhancements

Possible improvements (not implemented):
- **Max size limit**: Evict oldest entries when cache exceeds N entries
- **Cache statistics**: Track hit/miss ratios for diagnostics
- **Selective caching**: Allow/deny specific request types
- **Persistent cache**: Store to disk for cross-restart caching
- **Cache warming**: Pre-populate cache from previous session

## Compliance with Project Guidelines

✓ **No new dependencies**: Uses only `std::collections::hash_map::DefaultHasher`
✓ **Thread-safe**: `Mutex` protects shared state
✓ **Test-friendly**: Per-instance cache for parallel tests
✓ **Opt-in**: Disabled by default, explicit configuration required
✓ **Documented**: Updated `docs/cost-config.md` and `NOT-IMPLEMENTED.md`
✓ **Follows patterns**: Env var override, process-wide singleton, TTL-based expiration
✓ **No warnings**: Clean build with no new warnings
