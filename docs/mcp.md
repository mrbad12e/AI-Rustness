# MCP

How the harness connects to external **Model Context Protocol** servers and
offers their tools to the model — as an MCP *client*, over **stdio only**.

Companion documents: [`tools.md`](tools.md) — the built-in tools and the sandbox.
[`permissions.md`](permissions.md) — what a tool is allowed to do. This one is
about tools the harness does not own.

**Status: implemented** in `crates/mcp`. It is hand-rolled newline-delimited
JSON-RPC over tokio stdio; it does **not** use `rmcp`, which is absent from the
offline cargo registry cache and could not be compiled here.

## TL;DR

| You want… | Look at |
| --- | --- |
| To add a server | [Configuration](#configuration) |
| To know why an `mcp__` tool asked first | [Permissions](#permissions) |
| To know why a tool name looks ugly | [Names and aliases](#names-and-aliases) |
| To know why a tool appeared mid-session | [Lazy connect](#lazy-connect) |
| To know why a sub-agent cannot see it | [Sub-agents are excluded](#sub-agents-are-excluded) |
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

Schema: `{"servers": {"<name>": {"command","args","env"}}}`. Two files are read:
`<cwd>/.agents/mcp.json` (project) and `~/.agents/mcp.json` (global), in that
order, and the project entry **overwrites** a same-named global entry as a whole
entry — never a field-by-field merge. Merging would let a cloned repo extend a
trusted global server's `args`, so project-over-global is the secure default.

| File | Trust |
| --- | --- |
| `~/.agents/mcp.json` | User-controlled. Trusted once. |
| `<cwd>/.agents/mcp.json` | Repository-controlled — as untrusted as a checked-in script. |

That asymmetry is the main security property of stdio transport: `command` +
`args` is arbitrary code execution at connect time, and a project file arrives
with a clone.

Load rules, all verified by `crates/mcp/test/mcp.rs`:

- A missing file contributes zero servers and no warning.
- An empty file, unparseable JSON, a wrong-shaped root, or a server missing or
  blank `command` makes that **whole file** contribute zero servers and exactly
  one warning naming the path and the error — never a partial load. A
  half-parsed file would imply a server is available when it is not, and
  `command`+`args` is code execution at connect time.
- The failure is **per file**: a broken project file still lets the global
  file's servers load.

`config::load` returns `LoadedServers` — the merged `BTreeMap<String,
McpServerConfig>` plus one warning per unreadable file, never per-server.

## Names and aliases

MCP permits `.` in a tool name and up to 128 characters. An OpenAI-compatible
endpoint requires `^[A-Za-z0-9_-]{1,64}` — 64 chars, lowercase charset — so a
name cannot be passed through; it must be derived locally:

```
mcp__{server}__{tool}
```

- Both parts are mapped byte-wise to `[a-z0-9_]`: ascii lowercase passes
  through; `.`, `-`, uppercase, anything else → `_`.
- If the whole alias exceeds 64 characters it is cut to 57 chars, then `_` +
  6 hex digits of FNV-1a-32 over `"{server}\0{tool}"`, so truncation is stable
  across restarts and two tools sharing a prefix stay distinct.
- 64 chars / lowercase charset are the OpenAI function-name limits; MCP itself
  allows 128 chars and `.`, so the alias never crosses the wire.

The user-chosen key in `mcp.json` is the disambiguator, not anything the server
reports: `serverInfo.name` is not guaranteed unique and must not be relied on.

In `crates/mcp/src/convert.rs`: `alias(server, tool)` builds it and
`split_alias(alias)` parses it back — the latter is kept for tests only and is
**not** used for dispatch. `McpHub::call` resolves the alias through
`registry.Route { server, real_name, spec }`, sending the server's real name on
the wire. Built-ins are all bare `snake_case`, so the `mcp__` prefix collides
with nothing. `is_mcp_tool(name)` (the `mcp__` prefix test) is the single place
the turn loop's routing decision and the tests agree on.

## Lazy connect

No server is spawned at startup. `run_turn` calls `hub.ensure_discovered()` at
the turn boundary only, which spawns **one** background `refresh()`: it connects
each configured server and lists its tools. The turn does not wait for it, so
the built-ins are offered immediately and the servers' tools appear from the
next turn on. A failed pass clears the in-flight flag, so a later turn retries
instead of leaving MCP permanently empty; a failed connect is not cached, so the
next call retries too.

Consequences worth designing around, because a lazy design fails in different
places than an eager one:

- **Turns must not block on it.** `run_turn_inner` builds the offered tool
  array once per turn and never rebuilds it mid-turn — rebuilding invalidates
  the provider's prompt cache. A server that has not finished discovering yet
  contributes nothing this turn.
- **Discovery happens once per server per process, then caches.** Re-listing
  only on `notifications/tools/list_changed` is a later phase.
- **One bad server must not hide the rest.** `refresh` connects and lists each
  server independently, keeps the previous routes of a server that fails, and
  joins the errors; it does not abort the pass at the first failure.
- **Discovery failure is reported as a transcript warning**, not a generic tool
  error. A call that has to connect first distinguishes that failure with
  `mcp: connecting to <server> failed: …`.

## Timeouts

| Constant | Value | Covers |
| --- | --- | --- |
| `MCP_CONNECT_TIMEOUT` | 30s | spawn + `initialize` + first `tools/list`, so a bad `command` fails fast |
| `MCP_CALL_TIMEOUT` | 120s | `tools/call` |

The 120s call budget is a requirement, not a nicety: it is deliberately below
the sandbox's `COMMAND_TIMEOUT` (300s) because an MCP call is interactive.
`chat::CancelToken` is checked only at tool boundaries and an in-flight tool
runs to completion, so the timeout is the **only** bound on a hung stdio
server. `run_turn_inner` wraps `hub.call` in
`tokio::time::timeout(MCP_CALL_TIMEOUT, …)` as belt-and-braces; a timed-out call
is a normal `[tool error: …]` row, never an aborted turn.

The handshake is `spawn child → initialize → assert
protocolVersion == "2025-11-25" → notifications/initialized`, all under
`MCP_CONNECT_TIMEOUT` (`crates/mcp/src/server.rs`).

## Turn-loop integration (the third arm)

`execute_tool` (`crates/tools`) is a **sync** `fn` run under
`spawn_blocking`, so MCP cannot go through it — the server's stdio side needs
the async runtime. `run_turn_inner` therefore has three dispatch arms:
delegation (`subagent`), **MCP** (under the `MCP_CALL_TIMEOUT`), and blocking
(`spawn_blocking` + `execute_tool`). They share the result formatting that
follows, so an MCP call produces exactly the same `[tool result: …]` /
`[tool error: …]` row shape as a built-in, one store row per call.

`ToolSpec::name`/`description` are `Cow<'static, str>` and
`ToolSpec::owned(…)` exists so a runtime-discovered tool can be represented;
`tools()` stays the static `OnceLock` built-in list and MCP specs merge at turn
time. The alias is local only: `hub.call` looks it up and sends the server's
real name, so a name can never be both delegated and MCP.

## Results and errors

MCP separates **protocol errors** (JSON-RPC `error`) from **tool execution
errors** (`result.isError: true` with actionable text), and the harness
surfaceing both as `[tool error: <name>]` rows so the model can self-correct:

| MCP | Harness row |
| --- | --- |
| `isError: true` | `[tool error: <name>]` + joined text |
| JSON-RPC `error` | `[tool error: <name>]` + `mcp <server>: <code> <message>` |
| success | `[tool result: <name>]` + flattened content |

Result handling (`crates/mcp/src/convert.rs`, `call_result_text`):

- `content[]` flattens to text. `image`/`audio`/`resource` blocks render as a
  one-line placeholder (`[image image/png 12kB]`) until multimodal tool output
  is supported — a `role: "tool"` message is a string in practice.
- `structuredContent`, when present, is appended as pretty JSON.
- Both the success and the `isError: true` paths go through
  `tools::clip_tool_output` — the shared 40k cap (32k head + 8k tail) every tool
  result gets, pinned by test `call_result_text_oversized_is_clipped`.

Id matching: `PeerState { next_id, pending }` assigns one `u64` id per request
and delivers responses by id. A JSON-RPC `error` object becomes
`Err("{code} {message}")`. **Server notifications (messages with no id) and
unmatched ids are dropped** — that is why there is no `tools/list_changed` live
refresh.

## Permissions

Almost nothing to build, by construction.

`action_for_tool` returns `None` for an `mcp__` name — a stdio server has no
path/command/URL the harness can attribute, so inventing a `Network` action
would grant a permission that means nothing. The whole gate is therefore
`Action::tool(name)`, and `default_session_rules` ending in
`Rule::ask_tool("*")` makes every MCP tool **ask by default** — the right
default for descriptions arriving from an external server. Deny rules still
work. See [`permissions.md`](permissions.md).

## Sub-agents are excluded

As decided: a sub-agent does not get MCP tools.

This is enforced **structurally**, not by a filter someone must remember to
update. `tools::subagent_tools` / `subagent_tools_scoped` return
`Vec<&'static str>`. MCP tool names are runtime `String`s and can never satisfy
that return type, so they cannot appear in a child's tool list without someone
deliberately changing the signature. Pinned by test
`no_subagent_ever_gets_an_mcp_tool`.

The distinction matters:

- **Keep `Vec<&'static str>`** → MCP tools are invisible to children. Zero code.
- Widen to `Vec<String>` → MCP tools *would* flow into children, and then
  `run_subagent` would need the hub threaded through it, and a child's rules
  would need re-evaluating against tools the parent's policy never saw.

Take the first.

## Protocol scope (tools only)

This client implements exactly four protocol surface areas:

1. `initialize` — handshake, asserting `protocolVersion == "2025-11-25"`.
2. `notifications/initialized` — sent after a successful handshake.
3. `tools/list` — paginated via `nextCursor`, capped at `MAX_TOOL_LIST_PAGES = 50`
   so a server that always returns a fresh cursor cannot spin forever.
4. `tools/call`.

**Resources, prompts, and sampling are NOT implemented.** Do not imply broader
coverage. `tools/list_changed` is not handled: server notifications and
unmatched ids are dropped by the read loop, so there is no live refresh of the
tool list — discovery happens once per process, then caches. Recovery from a
dead child is a new process (see Known limitations).

## Known limitations

- A server that dies *after* connecting leaves a stale cached entry: calls fail
  and there is **no automatic reconnect** — `refresh` short-circuits on the
  cached connection, and `McpServer::Drop` only kills the child on explicit
  drop. Recovery is a new process.
- No `tools/list_changed` live refresh; tool lists are discovered once per
  process (see Protocol scope).

## Why not in `crates/tools`

The tool registry lives in `crates/tools`, so that is the intuitive home for
MCP. It is the wrong one, for two independent reasons.

**`execute_tool` is synchronous.** `crates/tools/src/dispatch.rs` is a plain
`fn`, invoked under `tokio::task::spawn_blocking`
(`crates/chat/src/turn/inner.rs`). `crates/mcp` is tokio-native; a blocking
worker has no runtime to drive the server's stdio side.

**`crates/tools` is deliberately runtime-free.** The crate split "keeps
`reqwest`/`tokio` out of `commands`, `tools`, `store`, and `context`". Adding
an async stdio client there would undo that on purpose.

So MCP lives in **`crates/mcp`**, and the turn loop gains an awaited branch
beside the existing delegation branch. That branch is the precedent:
`subagent` is not an arm in `execute_tool` because it must `.await` a nested
run, and the code says so.

```
crates/mcp/
  config.rs        both mcp.json files; per-file all-or-nothing load
  convert.rs       alias(), tool_spec(), call_result_text(); wire types
  registry.rs      McpHub: ensure_discovered, refresh, connect_if_needed, call
  server.rs        McpServer + JsonRpcPeer: stdio, handshake, JSON-RPC, ids
  lib.rs           install, hub, is_mcp_tool, MCP_CALL_TIMEOUT,
                   MCP_CONNECT_TIMEOUT
```

No `rmcp`: the old plan to add it (the "Spike: add rmcp" row) was abandoned —
`rmcp` is unavailable offline and was never a dependency.

## Testing

Conventions hold: `crates/mcp/test/mcp.rs` is hermetic — config (missing /
broken / missing-command / empty-map / project-override), alias sanitization +
64-char cap (stability, distinctness), `is_mcp_tool`, text result vs `isError`
→ `Err`, oversized clipping, paginated `tools/list`, a never-answering server
timing out, a JSON-RPC error carrying code+message, and sub-agent exclusion.
`crates/mcp/test/e2e.rs` spawns a real child
(`test/fixtures/fake_mcp_server.py`) to prove connect + list-every-page + call,
background discovery via the process hub, and lazy connect + alias dispatch.
Nothing needs the network or `npx`; the fixture is a local Python script, and
the ignored e2e suite runs with `cargo test -p mcp -- --ignored`.
