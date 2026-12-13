# `/cost` and `.agents/config.toml`

Two features that share one theme: the harness should be able to tell you what it
has spent, and a repository should be able to say how it wants to be worked on
without editing anyone's global state.

## What `/cost` reports, and what it cannot

```
/cost            # this session
/cost total      # every request in this database
/cost prices     # the price table in effect and which files supplied it
```

The token half is **fact**. Every provider reply carries a `usage` object — in the
body for a non-streamed reply, in a trailing `choices`-less chunk for a streamed
one, and under `input_tokens`/`output_tokens` on the Responses API — and each one is
written to `usage_events` as its own row.

The money half is **arithmetic over a table you supply**. There is no built-in price
list, and that is deliberate: a wrong price baked into the binary is worse than no
price, because it looks authoritative. Without a table the report still shows exact
tokens and says which models it could not price.

### One row per request, not per message

A single user message is usually several requests: every tool round is another round
trip. The table is keyed by request for that reason, and it also holds the requests
that have **no message row at all**:

| kind | where it comes from |
| --- | --- |
| `chat` | one model request inside a tool-calling turn |
| `compact` | a `/compact` summarization (Responses API) |
| `dream` | a `/dream` curation pass |
| `memorize` | a `/memorize` consolidation plan |
| `schedule` | one scheduled job's model request |
| `other` | anything else (an agent's generated system prompt) |

`compact` and `dream` are input-heavy and easy to overlook. They are exactly the
spend a cost report must not miss, which is why the breakdown appears as soon as
more than one kind is present.

### An absent count is not a zero

A gateway that omits `usage`, or sends zeroes, gets **no row**. Recording a zero
would count the request while contributing nothing to the total, which reads as
broken accounting rather than as missing data. `/cost` says so when there is
nothing recorded:

```
No token usage recorded for this session yet.
  A provider that omits a `usage` object in its replies cannot be counted; an
  unrecorded request is not a free one.
```

### Deleting a session deletes its cost record

`usage_events.session_id` cascades. Unlike a sub-agent's transcript — which
deliberately survives its parent, because it is evidence a human may want — a bill
for a conversation nobody kept is just noise.

## Prices

```toml
[[price]]
model = "claude-sonnet-4"
input_per_million = 3.0
output_per_million = 15.0
```

Prices are **per million tokens** so the numbers are the ones on a provider's
pricing page. A per-token price is six orders of magnitude away from anything a
human can sanity-check by eye.

`model` is matched three ways, in order of how wrong they can be:

1. **exactly** — cannot be wrong;
2. **as a unique prefix** — a dated id (`claude-sonnet-4-20250514`) finds its base
   price without an entry per snapshot;
3. **case-insensitively as a substring** — accepted only when exactly one entry
   contains it.

An ambiguous substring resolves to **nothing**. Billing one model at another's rate
is worse than reporting the price as unknown.

A project's price for a model **replaces** the global one, so a local gateway's
cheaper rate is not averaged with the hosted one.

## `.agents/config.toml`

Two files, read in this order:

| File | Scope | Typical use |
| --- | --- | --- |
| `~/.agents/config.toml` | global, every project | your usual model, your price table |
| `<project>/.agents/config.toml` | this repository | pins, disabled tools, a local rate |

A project file is meant to be **committed and diffed**.

### Credentials are not here

API keys stay in `~/.agents/credential/config.json`, because that is the one
directory the sandbox masks with a `--tmpfs`: a `bash` or `python3` command can read
anything the harness can. Splitting credentials from settings is what makes this file
safe to share.

### Thinking effort

Use `cargo run -- --effort low` for faster replies, or set `effort = "low"`
in `.agents/config.toml` for new sessions. Levels are `low`, `medium` and
`high`. `thinking = false` disables the configured level. An explicit CLI level
enables thinking and overrides config or saved session settings, including on
`--resume`. `--effort default` restores the original thinking-on request;
`--effort off` clears the level and disables extended thinking. Settings persist.

In the REPL or TUI use `/thinking low`, `/thinking medium`, `/thinking high`
or `/thinking default`. `/thinking off` pauses thinking; `/thinking on` restores
the selected level.

Sub-agents inherit the current thinking switch and level, even when changing
models. The `subagent` tool can override both for one delegation, for example
`{"task":"Summarize the tests", "effort":"low"}`.

OpenAI-compatible chat requests send `reasoning_effort` only for an explicit
level. Anthropic and Gemini use thinking budgets of 1,024, 8,192 and 16,384
tokens respectively for low, medium and high. These are not time limits.
Models may ignore or reject a level or require reasoning even when off. Use
`default` if the endpoint does not accept the extra setting.

### Everything is optional, and absence means "no opinion"

A project that sets only `model` does not reset your thinking or streaming
preference. Merging is per field, with one deliberate exception: `disabled_tools` is
a **union**, so a cloned repository can never re-enable a tool you switched off
globally.

```toml
model    = "claude-sonnet-4"
provider = "anthropic"     # only needed when the model lives somewhere unusual
thinking = false
stream   = true
tool_choice = "auto"

retry_attempts        = 5
retry_max_wait_secs   = 15
request_timeout_secs  = 600

# Cache identical non-streaming requests (like /compact, /dream) for 1 hour.
# Zero (the default) disables caching. HARNESS_CACHE_TTL_SECS overrides this.
cache_ttl_secs = 3600

# What the provider sees as the client. `reqwest` sends no User-Agent by default
# and some gateways refuse a request without a recognised one (403
# client_not_allowed), so a relay that only admits named clients is told which
# name to expect here. HARNESS_USER_AGENT overrides it for one run.
# user_agent = "opencode/2.0.0"

# Tools this project never offers the model.
disabled_tools = ["web_search", "web_fetch"]

[compaction]
warn_percent     = 70
critical_percent = 90
keep_recent      = 12

[[context_window]]        # for a provider that reports no limit
model  = "local-8k"
tokens = 8192

[[permission]]
kind    = "write"         # read | write | run | network | tool
pattern = "secrets/**"
allow   = false
```

### Precedence

```
CLI flag  >  project config  >  global config  >  built-in default
```

The config sits **above** `~/.agents/active.json` on purpose: a repository that pins
a model must get it for a new session even though some other model was used last,
which is what makes a committed preference mean anything. `--provider` still wins,
and `--choose` clears everything because it is an explicit request to be asked.

### Request/response caching

The `cache_ttl_secs` setting enables a process-wide in-memory cache for
non-streaming, tool-less completions. When enabled, identical requests — such as
`/compact` on unchanged history, `/dream` with the same notes, or agent
system-prompt generation with the same input — return the cached response
instantly without hitting the API.

The cache is content-addressed: the key is a hash of the model and the full
request payload (messages, tools, options), so a different request always gets a
different key. Entries expire after the configured TTL. The cache is in-memory
and does not survive restarts.

**Scope:** Only `complete` and `complete_responses` use the cache. The main turn
loop (`run_turn`) is not cached: each tool round changes the history, so exact
matches are essentially impossible, and a cached tool-calling response would
replay stale tool calls.

**Configuration:**
- `cache_ttl_secs = 3600` in `.agents/config.toml` enables caching with a 1-hour TTL
- `HARNESS_CACHE_TTL_SECS=3600` environment variable overrides the config
- Zero (the default) disables caching entirely

**Example:**
```toml
# Cache identical /compact, /dream, and agent prompt requests for 1 hour
cache_ttl_secs = 3600
```

A startup message confirms when caching is enabled:
```
config: response caching enabled (TTL 3600s)
```

### The project's rules are prepended

`[[permission]]` rules go *in front of* the default profile, because the policy is
first-match-wins and the profile ends in catch-alls. A project deny placed after
them could never fire — that is the ordering bug the prepend prevents.

The vocabulary avoids the enum's Rust spelling on purpose: `kind = "read"` in a
hand-written file is what a user types, and a parse error there costs every other
setting in the same file.

### `disabled_tools` removes rather than denies

A deny is a refusal the model discovers by trying, which costs a request and shows
up as an error in the transcript. A removed tool is simply not in the request. Both
are enforced: the turn loop filters the offered list, and `execute_tool` refuses the
name anyway, so a stale transcript replayed after a config change cannot slip
through.

### A broken file is reported, never fatal

A project config is shared code, so a typo must not make the harness unusable for
whoever checks the repository out. An invalid file is skipped **whole** — half a
config applied silently is worse, because the user cannot tell which half took
effect — with a warning on stderr and again beside any `/cost` report.

Per-item problems cost one item, not the file:

- an unknown `[[permission]] kind` drops that rule;
- `compaction.warn_percent >= critical_percent` drops the whole `[compaction]` block
  (thresholds that cross are worse than none).

Unknown *keys* are ignored, so a setting written for a newer binary still loads.

TOML sections own everything after their header, so a top-level setting written
below `[embedding]` or `[image]` is read as part of that section and silently has no
effect at the top level — keep `model`, `provider`, `user_agent` and the rest above
the first `[section]`.

### What a config file cannot do

`retry_attempts` and the timeouts go through the same `SessionOptions` clamps the
flags do. A config file cannot set zero attempts ("never send a request") and cannot
widen a value past its documented maximum. A stored instruction must never be more
capable than the command line.