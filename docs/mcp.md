# MCP

How the harness will connect to external **Model Context Protocol** servers and
offer their tools to the model — as an MCP *client*, over **stdio only**.

Companion documents: [`tools.md`](tools.md) — the built-in tools and the sandbox.
[`permissions.md`](permissions.md) — what a tool is allowed to do. This one is
about tools the harness does not own.

**Status: implemented** in `crates/mcp` (stdio transport, lazy background
discovery, alias registry, per-call timeout). The e2e proof spawns a real child
process from `crates/mcp/test/fixtures/`. The design findings below are in
[`.agents/knowledge/`](../.agents/knowledge/), with source URLs and access
dates.

## TL;DR

| You want… | Look at |
| --- | --- |
| To add a server | [Configuration](#configuration) |
| To know why an `mcp__` tool asked first | [Permissions](#permissions) |
| To know why a tool name looks ugly | [Names and aliases](#names-and-aliases) |
| To know why a tool appeared mid-session | [Lazy connect](#lazy-connect) |
| To know why a sub-agent cannot see it | [Sub-agents](#sub-agents-are-excluded) |
| To know why this is a separate crate | [Why not in `crates/tools`](#why-not-in-cratestools) |

The one-sentence version:

> **A connected MCP server is a second source of tool specs, executed over an
> awaited branch in the turn loop rather than inside `execute_tool` — and every
> call goes through the same permission gate as a built-in.**

## Decisions

Four decisions were made up front. They are recorded here because each one
closes off a design that would otherwise look reasonable.

| Decision | Choice | Why |
| --- | --- | --- |
| **Transport** | stdio only | Covers most of the ecosystem (filesystem, git, sqlite, most container images) with no auth surface and no network exposure |
| **Config location** | `<cwd>/.agents/mcp.json` (project) + `~/.agents/mcp.json` (global) | Keeps server definitions out of `~/.agents/config.json`, which holds provider credentials; also allows a repository to declare its own servers |
| **Connection** | lazy — on first use, not at startup | Startup stays fast and a broken server cannot delay every session |
| **Sub-agents** | **not allowed** to use MCP tools | The "when should a child reach an external system" scenario is not yet thought through, so the capability is withheld rather than guessed at |

Two of these deserve more than a table row, and get their own sections below:
[lazy connect](#lazy-connect) and [sub-agents](#sub-agents-are-excluded).

## Configuration

A server is a command to spawn. Same shape as Claude Desktop's config, because
that is what users will already have to hand:

```json
{
  "servers": {
    "filesystem": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-filesystem", "/tmp"],
      "env": {}
    }
  }
}
```

Both files are read. **Project wins** on a name collision.

| File | Trust |
| --- | --- |
| `~/.agents/mcp.json` | User-controlled. Trusted once. |
| `<cwd>/.agents/mcp.json` | Repository-controlled — as untrusted as a checked-in script. |

That asymmetry is the main security property of stdio transport: `command` +
`args` is arbitrary code execution at connect time, and a project file arrives
with a clone. **Inferred requirement:** the first connect from a project config
should be confirmed rather than silent, for the same reason `request_access`
always asks even on an unrestricted session. See
[`.agents/knowledge/mcp-security-and-consent.md`](../.agents/knowledge/mcp-security-and-consent.md).

### The empty-config trap

`AGENTS.md` records the near-miss: a `permissions: &[]` once made every `apply`
schedule job fully unrestricted while the UI displayed it as "safe" — *worse
than no flag, because it implied protection.*

The same shape of mistake is available here. **A missing, empty, or unparseable
`mcp.json` must mean zero servers.** It must not mean "unvalidated", and it must
not partially load: a typo in one server should not silently drop the others
while the UI still implies they are available. Parse the whole file, report the
error, and continue with nothing.

Config is JSON, not TOML — there is no TOML in this project, and `AGENTS.md`
notes the unused `toml` dependency was deliberately removed.

## Why not in `crates/tools`

The tool registry lives in `crates/tools`, so that is the intuitive home for
MCP. It is the wrong one, for two independent reasons.

**`execute_tool` is synchronous.** `crates/tools/src/dispatch.rs:4` is a plain
`fn`, invoked under `tokio::task::spawn_blocking`
(`crates/chat/src/turn/inner.rs:398`). `rmcp` is tokio-only. A blocking worker
has no runtime to drive it.

**`crates/tools` is deliberately runtime-free.** `AGENTS.md`: the crate split
"keeps `reqwest`/`tokio` out of `commands`, `tools`, `store`, and `context`".
Adding `rmcp` there would undo that on purpose.

So MCP lives in a new **`crates/mcp`**, and the turn loop gains an awaited
branch beside the one that already exists for delegation
(`crates/chat/src/turn/inner.rs:380-392`). That branch is the precedent:
`subagent` is not an arm in `execute_tool` because it must `.await` a nested
run, and the code says so.

```
crates/mcp/            NEW — tokio + rmcp, no store/chat deps
  config.rs            both mcp.json files, merged
  server.rs            one connection: lifecycle, tools/list, tools/call
  registry.rs          alias → (server, real name); caches the tool list
  convert.rs           MCP Tool → ToolSpec, CallToolResult → String
  lib.rs               McpHub: connect_if_needed(), tools(), call()
```

## Names and aliases

MCP permits `.` in a tool name and up to 128 characters. An OpenAI-compatible
endpoint requires `^[A-Za-z0-9_-]{1,64}$` — verified against upstream source, not
documentation. So a name cannot be passed through; it must be derived.

```
mcp__<server>__<tool>
```

- Both parts sanitized to `[a-z0-9_]`; `.` and any other disallowed byte → `_`.
- Past 64 characters: truncate, then append `_<6 hex of FNV(server \0 tool)>`.
  The hash makes the alias **deterministic across restarts**, which matters
  twice — a transcript must replay to the same call, and a stable string keeps
  the provider's prompt cache valid.
- The alias is **local only**. `tools/call` sends the server's real `name`; the
  alias never crosses the wire.
- Built-ins are all bare `snake_case`, so the `mcp__` prefix collides with
  nothing.

The user-chosen key in `mcp.json` is the disambiguator, not anything the server
reports: the spec states `serverInfo.name` is not guaranteed unique and should
not be relied on for this.

## Lazy connect

No server is spawned at startup. The first turn calls
`McpHub::ensure_discovered` (`crates/mcp/src/registry.rs`), which starts **one
background pass**: it connects each configured server and lists its tools. The
turn does not wait for it, so the built-ins are offered immediately and the
servers' tools appear from the next turn on. A failed pass clears the in-flight
flag, so a later turn retries instead of leaving MCP permanently empty.

Consequences worth designing around, because a lazy design fails in different
places than an eager one:

- **Turns must not block on it.** The offered tool list is built at the top of
  `run_turn_inner` (`crates/chat/src/turn/inner.rs`). A server that has not
  finished discovering yet contributes nothing *this* turn.
- **A tool can therefore be unavailable at turn start and available later.**
  Discovery happens **once per server per process**, then caches. Re-list only
  on `notifications/tools/list_changed` (a later phase).
- **Refresh at a turn boundary, never mid-turn.** Mutating the tool array between
  model requests in one turn invalidates provider prompt caches and can make the
  model's earlier reasoning about the available tools wrong.
- **Discovery can fail slowly**, so it runs off the turn and reports its failure
  as a transcript warning. A *call* that has to connect first distinguishes that
  failure with `mcp: connecting to <server> failed: …`, not a generic tool error.
- **One bad server must not hide the rest.** `refresh` connects and lists each
  server independently, keeps the previous routes of a server that fails, and
  returns the joined errors; it does not abort the pass at the first failure.
- **A hung server is not interruptible.** `chat::CancelToken` is checked only at
  tool boundaries, and a tool that has started runs to completion. A
  `tools/call` that never returns would ignore Esc entirely, so MCP calls have
  their own `MCP_CALL_TIMEOUT` (120 s).

## Permissions

Almost nothing to build, by construction.

`default_session_rules` ends with `Rule::ask_tool("*")`
(`crates/permissions/src/rules/defaults.rs:56`), added precisely so an unnamed
future tool asks instead of slipping through. `chat::run_turn` builds
`Action::tool(&tool_name)` unconditionally at
`crates/chat/src/turn/inner.rs:203`, before it knows which branch will execute
the call. So an MCP tool is **asked by default** with no policy change.

That is also the right default. The spec requires explicit user consent before
invoking any tool, and states that tool descriptions and annotations are
**untrusted** unless the server is trusted — they are attacker-controlled text
that reaches the model directly.

The one gap worth closing: an `mcp__<server>__*` wildcard would let a tool run
whose description the user has never read. Require the `(server, tool,
description)` triple to have been displayed once in the session before a wildcard
covers it, and never let a broad profile (`--prompt`, schedules, auto-approve)
cover MCP tools implicitly.

`action_for_tool` (`crates/chat/src/turn/policy.rs:10`) is left returning `None`
for MCP tools. A stdio server has no filesystem or network target the harness can
attribute, and inventing a `Network` action would grant a permission that means
nothing. Attribution is a property of the *server*, already gated above it.

## Results and errors

MCP separates **protocol errors** (JSON-RPC `error`) from **tool execution
errors** (`result.isError: true` with actionable text), and recommends surfacing
the latter to the model so it can self-correct. The harness already expresses
that split:

| MCP | Harness |
| --- | --- |
| `isError: true` | `[tool error: <name>]` + joined text |
| JSON-RPC `error` | `[tool error: <name>]` + `mcp <server>: <code> <message>` |
| success | `[tool result: <name>]` + flattened content |

Result handling:

- `content[]` flattens to text. `image`/`audio` blocks render as a one-line
  placeholder (`[image image/png 12kB]`) until multimodal tool output is
  supported — a `role: "tool"` message is a string in practice.
- `structuredContent`, when present, is appended as pretty JSON.
- Every result passes through `clip_tool_output`
  (`crates/tools/src/dispatch.rs:242`): 40k characters, 32k head + 8k tail. A
  chatty server must not be able to eat the context window in one call.

## Sub-agents are excluded

As decided: a sub-agent does not get MCP tools.

This is enforced **structurally**, not by a filter someone must remember to
update. `subagent_tools` returns `Vec<&'static str>`
(`crates/tools/src/spec.rs:156`). MCP tool names are runtime `String`s and can
never satisfy that return type, so they cannot appear in a child's tool list
without someone deliberately changing the signature.

The distinction matters:

- **Keep `Vec<&'static str>`** → MCP tools are invisible to children. Zero code.
- Widen to `Vec<String>` → MCP tools *would* flow into children, and then
  `run_subagent` would need the hub threaded through it, and a child's rules
  would need re-evaluating against tools the parent's policy never saw.

Take the first. A test should pin the observable behaviour, so that a future
well-meaning widening of that type fails loudly instead of quietly handing a
sub-agent an external system.

### The prerequisite refactor

`ToolSpec` is the one thing that must change for all of this
(`crates/tools/src/spec.rs:11-16`):

```rust
pub struct ToolSpec {
	pub name: &'static str,        // → Cow<'static, str>
	pub description: &'static str, // → Cow<'static, str>
	pub parameters: Value,
}
```

`tools()` returns `&'static [ToolSpec]` from a `OnceLock<Vec<ToolSpec>>`, and the
static shape is assumed at `crates/chat/src/turn/mod.rs:82` and `:129`
(`&'a [&'a str]`) as well as `turn/inner.rs:34-44`. `Cow` keeps the built-ins
zero-cost literals while allowing owned MCP specs; `&[&str]` becomes `&[String]`.

**This refactor touches no MCP code and needs no new dependency.** It is
mechanical, compile-driven, and the existing suite covers it — which is exactly
why it should land first, alone.

## Phasing

| Phase | Scope | Blocking? |
| --- | --- | --- |
| **0. Spike** | Add `rmcp` (`default-features = false`, `client`, `transport-child-process`, exact-minor pin). Confirm the 3.x API against real rustdoc | **Yes** — see below |
| **1. Refactor** | `Cow<'static, str>` + `&[String]` threading. No MCP. Suite stays green | No |
| **2. Client** | `crates/mcp`: config merge, stdio connect, `tools/list` pagination, alias map, result conversion | No |
| **3. Wire in** | Turn-loop branch, offered-list merge, per-call timeout | No |
| **4. Polish** | `tools/list_changed` invalidation, `/mcp` slash command (list/status/refresh), project-config consent prompt | No |

Phase 0 is blocking because the client API is **unverified**: no rustdoc page was
locatable for `TokioChildProcess` or `StreamableHttpClientTransport`, so the names
come from repository examples. `rmcp` also went 3.0 → 3.12.1 in five months, so
`model::*` types should be expected to churn. Pin `=3.12.1` and read the real
signatures before designing against them.

## Testing

Conventions hold: `crates/mcp/test/mcp.rs`, wired with
`#[cfg(test)] #[path = "../test/mcp.rs"] mod tests;`. `cargo test` stays offline.

- **Do not spawn `npx`.** `rmcp`'s `Transport` trait converts from
  `(AsyncRead, AsyncWrite)`, so a test can drive the client over in-memory pipes
  with a scripted server on the other end.
- Alias derivation is a pure function: table-driven, including a >64-character
  name and a name containing `.`.
- `tools/list` pagination: a multi-page fixture must yield every tool.
- A malformed `mcp.json` yields zero servers and a reported error — never a panic
  and never a partial load.
- The sub-agent exclusion: a connected MCP tool must be absent from
  `subagent_tools(...)`.
- A server whose `tools/call` never answers must hit the per-call timeout and
  produce a `[tool error:]` row, not a hung turn.

## References

- Spec, current revision `2026-07-28`:
  <https://modelcontextprotocol.io/specification/2026-07-28>
- Versioning (why `2026-07-28` removed the handshake that deployed servers still
  use): <https://modelcontextprotocol.io/docs/2026-07-28/learn/versioning.md>
- Tools capability, `2025-11-25` (the revision this client should target):
  <https://modelcontextprotocol.io/specification/2025-11-25/server/tools.md>
- stdio transport:
  <https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/stdio.md>
- `rmcp`, the official Rust SDK: <https://crates.io/crates/rmcp>
- Local findings with dates:
  [`mcp-spec-reference.md`](../.agents/knowledge/mcp-spec-reference.md),
  [`mcp-rmcp-rust-sdk.md`](../.agents/knowledge/mcp-rmcp-rust-sdk.md),
  [`harness-tool-integration-map.md`](../.agents/knowledge/harness-tool-integration-map.md),
  [`mcp-security-and-consent.md`](../.agents/knowledge/mcp-security-and-consent.md)