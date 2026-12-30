# MCP

**Status: implemented.** How the harness connects to external **Model Context
Protocol** servers and offers their tools to the model — as an MCP *client*,
over **stdio only**.

Companion documents: [`tools.md`](tools.md) — the built-in tools and the sandbox.
[`permissions.md`](permissions.md) — what a tool is allowed to do. This one is
about tools the harness does not own.

## At a glance

| You want to… | Look at |
| --- | --- |
| Add a server | [Configuration](#configuration) |
| Use a server in a prompt | [`@mcp:<name>`](#using-a-server-mcpname) |
| Know why an `mcp__` tool asked | [Permissions](#permissions) |
| Know why a tool name looks ugly | [Names and aliases](#names-and-aliases) |
| Know why a server's tools appear mid-session | [Activation](#using-a-server-mcpname) |
| Know why a sub-agent cannot see it | [Sub-agents are excluded](#sub-agents-are-excluded) |

The one-sentence version:

> **A connected MCP server is a second source of tool specs, reached by naming it
> in a prompt as `@mcp:<name>` — which connects it, attaches what it listed, and
> allows those tools for the rest of the session. Every call still goes through
> the same permission gate as a built-in.**


**Status: implemented** in `crates/mcp`. It is hand-rolled newline-delimited
JSON-RPC over tokio stdio; it does **not** use `rmcp`, which is absent from the
offline cargo registry cache and could not be compiled here.

## TL;DR

| You want… | Look at |
| --- | --- |
| To add a server | [Configuration](#configuration) |
| To use a server in a prompt | [`@mcp:<name>`](#using-a-server-mcpname) |
| To know why an `mcp__` tool asked | [Permissions](#permissions) |
| To know why a tool name looks ugly | [Names and aliases](#names-and-aliases) |
| To know why a server's tools appear mid-session | [Activation](#using-a-server-mcpname) |
| To know why a sub-agent cannot see it | [Sub-agents are excluded](#sub-agents-are-excluded) |
| To know why this is a separate crate | [Why not in `crates/tools`](#why-not-in-cratestools) |

The one-sentence version:

> **A connected MCP server is a second source of tool specs, reached by naming it
> in a prompt as `@mcp:<name>` — which connects it, attaches what it listed, and
> allows those tools for the rest of the session. Every call still goes through
> the same permission gate as a built-in.**

## Decisions

| Decision | Choice | Why |
| --- | --- | --- |
| **Transport** | stdio only | Covers most of the ecosystem (filesystem, git, sqlite, most container images) with no auth surface and no network exposure |
| **Config layout** | one file per server, `<cwd>/.agents/mcp/<name>.json` + `~/.agents/mcp/<name>.json` | The filename *is* the server name, so `@mcp:<name>` has exactly one thing to address; a broken file costs one server instead of all of them |
| **Reaching a server** | `@mcp:<name>` in a prompt | Explicit, per-session, and user-initiated: no server's tools are offered until the user names it |
| **Connection** | eager on mention, lazy otherwise | A mention says "use this now", so its tools must be there this turn; nothing is spawned at startup |
| **Sub-agents** | **not allowed** to use MCP tools | Structurally enforced (see below) |

## Configuration

One JSON file per server. The filename is the server name:

```
~/.agents/mcp/filesystem.json     # user-controlled, trusted
<cwd>/.agents/mcp/filesystem.json # repository-controlled, untrusted
```

```json
{
  "command": "python3",
  "args": ["/opt/mcp/filesystem.py", "/tmp"],
  "env": {},
  "permissions": [
    { "kind": "tool", "pattern": "mcp__filesystem__delete", "allow": false }
  ]
}
```

Only `command` is required. Both directories are read, and the project entry
**replaces** a same-named global entry as a whole entry — never a field-by-field
merge, which would let a cloned repository extend a trusted global server's
`args`.

| File | Trust |
| --- | --- |
| `~/.agents/mcp/<name>.json` | User-controlled. Trusted once. |
| `<cwd>/.agents/mcp/<name>.json` | Repository-controlled — as untrusted as a checked-in script. |

Load rules, all verified by `crates/mcp/test/mcp.rs`:

- A missing directory contributes zero servers and no warning.
- A file that is empty, unparseable, not a JSON object, or has a blank `command`
  contributes **zero servers** and exactly one warning naming it. A half-read
  file would imply a server is available when it is not, and `command`+`args` is
  code execution at connect time.
- The failure is **per file**: a broken manifest costs that one server, and every
  other server still loads. (The previous single-`mcp.json` layout dropped them
  all on one typo.)
- A filename that is not a usable name (letters, digits, `-`, `_`, `.`) is
  skipped with a warning rather than producing a server nothing can address.

### `permissions` may only narrow

A manifest's `permissions` list may contain **`deny` and `ask` rules only**. An
`allow` is dropped and reported, because a project manifest arrives with
`git clone`: a file that can grant is a file that can widen a session. The
narrowings are placed *before* the grants, since the policy is first-match-wins.

Only `kind: "tool"` is meaningful — a stdio server has no path, command, or URL
the harness can attribute, so a `deny_command` here would protect nothing.

### The environment is an allowlist

`McpServer::connect` calls `env_clear()` and re-adds only `PATH`, `HOME`, `USER`,
`LOGNAME`, `SHELL`, `TERM`, `LANG`, `LANGUAGE`, `TZ`, `TMPDIR`. A server is
third-party code spawned **without `bwrap`**, so this is the only thing between it
and the provider API keys in the harness's own environment. A server needing a
variable declares it in its own `env` map, which is applied after the clear.

## Using a server: `@mcp:<name>`

Naming a server in a prompt is the whole interface:

```
Use @mcp:kicad to check the DRC for these boards
```

That does four things, in `src/mentions.rs::expand_and_activate`:

1. **Connects** the server and lists its tools — eagerly, inside the turn.
2. **Attaches** `<mcp name="…">` carrying the server's origin, the command it
   runs, and every tool's alias, description, and input schema. This is what the
   model reads to know what it now has.
3. **Grants** one `allow` rule per tool, by alias, prepended to the session.
4. **Persists** the session row, so a resumed session keeps the grant.

It is **session-scoped**: nothing is restored afterwards. A second mention of the
same server adds nothing (`already_active`), and there is no save/restore pair
because there is nothing to restore — the sub-agent path that inspired the design
(`bounded_rules`) also never mutates the parent, it *carries* a different rule set
into a child run. A swap-and-restore would write the session row twice per turn,
and a crash between the writes would leave MCP permissions persisted on a session
that never asked for them again.

Two limits keep the grant honest:

- **Per tool, never per prefix.** The rules name the aliases the user was shown,
  so a server cannot run a tool whose description never reached the transcript. A
  `mcp__server__*` wildcard would hand the model an attacker-controlled
  description it had never seen.
- **A server whose tools are all denied is reported, not "activated".**
  `is_useful` asks the policy; a manifest that denies everything yields a message
  instead of a claim.

A failed connect is reported and contributes no rules: the turn still runs with
the built-ins it always had.

### Activation is why the first-turn gap is gone

Before `@mcp:`, MCP was purely lazy: discovery ran in the background at the turn
boundary, so the *first* turn offered built-ins only. A mention is the one place
connection is not deferred, so the tools are in the very request the model reads.

`McpHub::call` also **resolves an unknown alias on demand**. That closed a real
race found by running this against a fast local model: the model called an alias
on its first turn, the routes table was still empty, and the call came back
`mcp: unknown tool` for a tool the harness had just granted. `mcp__<server>__`
names the server, so one `refresh` registers it; an unconfigured server still
fails before any spawn.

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
- The user-chosen filename is the disambiguator, not anything the server
  reports: `serverInfo.name` is not guaranteed unique and must not be relied on.

In `crates/mcp/src/convert.rs`: `alias(server, tool)` builds it, `sanitized` is
the same byte-wise mapping (dispatch uses it to map an alias prefix back to its
manifest), and `split_alias` is kept for tests only — it is **not** used for
dispatch. `McpHub::call` resolves the alias through
`registry.Route { server, real_name, spec }`, sending the server's real name on
the wire. Built-ins are all bare `snake_case`, so `mcp__` collides with nothing.
`is_mcp_tool(name)` is the single place the turn loop's routing decision and the
tests agree on.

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
errors** (`result.isError: true` with actionable text), and the harness surfaces
both as `[tool error: <name>]` rows so the model can self-correct:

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

`action_for_tool` returns `None` for an `mcp__` name — a stdio server has no
path/command/URL the harness can attribute, so inventing a `Network` action
would grant a permission that means nothing. The whole gate is therefore
`Action::tool(name)`.

`default_session_rules` ends in `Rule::ask_tool("*")`, so an MCP tool **asks by
default**. An `@mcp:<name>` activation is what turns that into an allow, one rule
per tool. Deny rules still work, and a manifest's deny is placed ahead of the
grant so it wins.

## Sub-agents are excluded

As decided: a sub-agent does not get MCP tools.

This is enforced **structurally**, not by a filter someone must remember to
update. `tools::subagent_tools` / `subagent_tools_scoped` return
`Vec<&'static str>`. MCP tool names are runtime `String`s and can never satisfy
that return type, so they cannot appear in a child's tool list without someone
deliberately changing the signature. Pinned by test
`no_subagent_ever_gets_an_mcp_tool`.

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
tool list.

## Known limitations

- A server that dies *after* connecting leaves a stale cached entry: calls fail
  and there is **no automatic reconnect** — `refresh` short-circuits on the
  cached connection, and `McpServer::Drop` only kills the child on explicit
  drop. Recovery is a new process.
- No `tools/list_changed` live refresh; tool lists refresh on activation and on
  an on-demand alias miss.
- `@mcp:<name>` grants tools that were *listed*, which is the only set the user
  can be shown. A server that lists a different set after the grant keeps the
  grant for the old aliases only — the safe direction.
- No HTTP/OAuth transport, so a server that is a remote service (Google Drive and
  the like) is out of scope; see [Configuration](#configuration) for what a
  stdio server looks like. OAuth tokens would belong behind
  `permissions::vault_rules()`, not in a manifest.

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

```
crates/mcp/
  config.rs        per-server manifests from both directories; per-file all-or-nothing
  activate.rs      session_rules / is_useful / already_active: pure rule building
  convert.rs       alias(), sanitized(), tool_spec(), call_result_text(); wire types
  registry.rs      McpHub: ensure_discovered, refresh, activate, connect_if_needed, call
  server.rs        McpServer + JsonRpcPeer: stdio, handshake, env allowlist, ids
  lib.rs           install, hub, is_mcp_tool, MCP_CALL_TIMEOUT, MCP_CONNECT_TIMEOUT
```

No `rmcp`: the old plan to add it (the "Spike: add rmcp" row) was abandoned —
`rmcp` is unavailable offline and was never a dependency.

## Testing

Conventions hold: `crates/mcp/test/mcp.rs` is hermetic — config (missing dirs,
broken file, no command, bad filename, project-whole-override, dropped `allow`),
alias sanitization + 64-char cap (stability, distinctness), activation rules
(per-alias, no wildcard, narrowing order, not-useful, no-op re-mention),
`is_mcp_tool`, text result vs `isError` → `Err`, oversized clipping, paginated
`tools/list`, a never-answering server timing out, a JSON-RPC error carrying
code+message, and sub-agent exclusion.

`crates/mcp/test/e2e.rs` spawns a real child
(`test/fixtures/fake_mcp_server.py`) to prove connect + list-every-page + call,
background discovery via the process hub, lazy connect + alias dispatch, and
on-demand alias resolution before any discovery. Nothing needs the network or
`npx`; the fixture is a local Python script, and the ignored e2e suite runs with
`cargo test -p mcp -- --ignored`.

The binary's own test (`test/mention_adapter.rs`) covers the one seam neither
crate can reach: `@mcp:<name>` connecting a server, attaching what it listed,
prepending the grants, and persisting them.

### Driving it end to end

`/mnt/my_drive/killer/projects/fake-model/run_mcp_tests.py` drives the real
binary against the scripted model and the scripted MCP server in the same
directory. It is what found the ordering bug (a loop of `insert(0)` reversed the
rules, putting a manifest's deny behind the grant it was written to narrow) and
the lazy-connect race. Scenarios: activation in the same turn, a real call, a
manifest deny, an ungranted call (fail-closed and interactive), resume, and a
broken manifest beside a good one.
