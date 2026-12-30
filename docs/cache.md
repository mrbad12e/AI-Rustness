# Response cache

**Status: implemented.** The cache is off by default. To reuse one-shot
responses for an hour, set this at the top level of
[`.agents/config.toml`](cost-config.md):

```toml
cache_ttl_secs = 3600
```

A positive `HARNESS_CACHE_TTL_SECS` overrides the file. Zero or an invalid value
in the environment falls back to the file. To disable caching, remove the override
and set `cache_ttl_secs = 0` or omit it from both config files.

## What can be reused?

`chat::complete` and `chat::complete_responses` can reuse responses for operations
such as `/compact` and `/dream`. The interactive tool loop (`run_turn`) is never
cached. A hit returns the stored text and original usage metadata without making
another request. The usage on a hit does not represent a new provider charge.

The key includes the model, messages or input, endpoint kind and response format.
It does **not** include the provider URL, credentials or every generation option.
Leave caching off if you need fresh responses or use the same model name across
providers in one process.

Entries are shared within a process, expire after the configured interval and are
not persisted. Lookups ignore expired entries; insertion removes expired entries
and replaces any previous response for the key.

Implementation: [cache storage](../crates/chat/src/cache.rs), [completion lookup](../crates/chat/src/complete.rs)
and [Responses lookup](../crates/chat/src/responses.rs).
