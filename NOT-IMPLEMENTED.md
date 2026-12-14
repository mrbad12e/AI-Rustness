# Not Implemented

A grounded backlog of things this harness does **not** do today. Nothing here is
a roadmap commitment: pick by value and effort. Size is a rough guide — **S**
(hours), **M** (a day or two), **L** (a week or more, or a design change).

Deliberate design choices are listed separately at the end. Do not "fix" those
without revisiting the reason they exist.

---

## Providers and transport

- **Native Anthropic/Gemini adapters.** ~~`ProviderConfig.provider_type` is written
  as `"openai-compatible"` and effectively ignored; only the OpenAI chat
  completions wire format is spoken.~~ **Done.** The wire format is now a stored
  value (`chat_protocol::Dialect`: `openai`, `responses`, `anthropic`, `gemini`) on
  the session row, resolved from a provider's explicit `type` and otherwise from its
  base URL.
  `crates/chat/src/dialect/` holds one module per protocol behind a single `Wire`
  seam, so the retry policy, the silence bounds, cancellation and the tool loop are
  shared and only the shapes differ. `responses` is OpenAI's *second* shape
  (`POST /responses`, flat `input` items, named SSE events), added because gateways
  increasingly retire `/chat/completions`: a `400 chat_completions_disabled` (or a
  `404` naming the route) makes the turn switch the session to it and persist the
  change, so a provider deploying that change does not break the harness.
  *Where:* `crates/chat-protocol/src/dialect.rs`,
  `crates/chat/src/dialect/{openai,responses,anthropic,gemini}.rs`,
  `crates/chat/src/stream.rs`, `crates/store/src/migrations/013_session_dialect.sql`.
  **L** ✓
  What each one translates, and the traps found doing it: Anthropic needs the
  system prompt hoisted out of `messages`, answers tool calls with `tool_result`
  blocks inside a **user** turn, requires `max_tokens`, and states thinking as a
  token budget that must stay below it. Gemini puts the model in the *path*
  (`/models/{model}:generateContent`, `?alt=sse` to stream), uses two roles only,
  correlates a `functionResponse` by tool **name**, and rejects JSON Schema's
  lowercase `type` and `additionalProperties` — so the tool specs are translated
  into its own `Schema` vocabulary. Neither replays reasoning: both APIs require a
  signature this harness does not persist, and sending the text without it is a 400.
- **Structured output / JSON mode.** ~~No `response_format` or JSON-schema request
  is ever sent.~~ **Done.** `chat_protocol::ResponseFormat` is one schema a caller
  declares; each dialect spells it in its own vocabulary, and a caller never sees a
  request field.
  *Where:* `crates/chat-protocol/src/format.rs`,
  `crates/chat/src/dialect/{openai,anthropic,gemini}.rs`,
  `crates/chat/src/responses.rs`. **M** ✓
  Three spellings, not one: OpenAI's `response_format` for chat completions and
  `text.format` for the Responses API (a different nesting, not a rename),
  Anthropic's `output_config.format` (no `name`, and no schema-less mode at all —
  which is why a schema is always required), and Gemini's
  `generationConfig.responseMimeType` plus `responseSchema`, which takes the same
  translated `Schema` vocabulary the tool declarations already use. Two shapes are
  repaired per dialect rather than forwarded: Anthropic refuses an object with
  `properties` and no `required` and refuses `additionalProperties: true`, both
  recursively; Gemini has no `additionalProperties` and capitalises type names. An
  endpoint that rejects the field is re-asked **once** without it rather than failing
  (`/dream`'s parser takes prose JSON), and a `400` that names something else is not
  retried. The chat turn never asks for a schema — a tool loop feeds a tool call
  back — so every caller is a one-shot completion. Only `/dream` uses it today;
  `/memorize` and `/compact` ask in prose because their plans are free-text rewrites.
- **Structured output for the remaining passes.** `/memorize` and `/compact` still
  ask for line-form plans. A schema would help `/memorize` most (its six verbs have
  distinct required fields), but its decisions carry multi-line `body` text that a
  strict schema constrains poorly and a lenient one barely improves on the line
  parser.
  *Where:* `crates/app/src/memorize.rs`, `crates/context/src/lib.rs`. **S**
- **A `/format` verb.** The capability is reachable from code only; there is no
  slash command that makes an ad-hoc turn answer in JSON, because nothing in the
  transcript would consume the parsed result. It also needs a schema to declare,
  which prose input cannot supply.
  *Where:* `crates/commands/src/lib.rs`, `crates/app/src/`. **S**

- **Dialect-specific one-shot paths.** `complete_responses` (`/compact`, `/dream`,
  `/memorize`) posts to OpenAI's Responses API and falls back to the session
  dialect's own tool-less chat shape when the session is not OpenAI, because
  neither Anthropic nor Gemini has a `/responses` equivalent. That fallback is
  correct but plainest-possible: a dedicated summarization request per dialect
  could use each one's caching and output controls.
  *Where:* `crates/chat/src/responses.rs`, `crates/chat/src/complete.rs`. **S**
- **Model/provider fallback.** A failed provider currently ends the turn (after
  retries). A configured fallback chain would recover from a dead endpoint or an
  exhausted quota.
  *Where:* `crates/chat/src/turn/`, `crates/app/src/config.rs`. **M** ✓
  Configured via `[[fallback]]` entries in `.agents/config.toml`. Each entry
  names a provider from `~/.agents/credential/config.json` and optionally a
  model. Only transient failures (429, 5xx, connection, timeout) trigger
  fallback; auth errors and bad requests do not. The switch is persisted on the
  session row so a resume keeps the provider it ended on — including its **dialect**:
  a fallback may be a different vendor, so the protocol switches with the endpoint.
- **Configurable reasoning effort.** `ThinkingKwargs` is a single `thinking:
  bool`. Providers increasingly accept an effort level (`low`/`medium`/`high`)
  or a token budget.
  *Where:* `crates/chat-protocol/src/lib.rs`, `crates/chat/src/dialect/`. **S**
  Two of the three dialects already take a *budget* rather than a flag
  (`thinking.budget_tokens` for Anthropic, `thinkingConfig.thinkingBudget` for
  Gemini), so what is missing is a knob on `SessionOptions` and a translation per
  dialect — the constants in `crates/chat/src/dialect/{anthropic,gemini}.rs` are
  where those numbers currently live.
- **Parallel tool-call control.** Multiple calls in one response are executed,
  but the request never sets `parallel_tool_calls` or exposes a switch to force
  sequential execution.
  *Where:* `crates/chat/src/turn/inner.rs`, `crates/chat-protocol/src/lib.rs`. **S**
  The three dialects now disagree about how to ask for it, which is the work:
  OpenAI wants `parallel_tool_calls: bool`, Anthropic wants
  `tool_choice.disable_parallel_tool_use`, and Gemini has
  `functionCallingConfig.mode = NONE`. A switch therefore belongs on
  `SessionOptions` and is spelled three ways in
  `crates/chat/src/dialect/*.rs`.
- **Local-model presets.** Ollama and LM Studio are already OpenAI-compatible,
  but there are no built-in presets or `/models` quirks for them.
  *Where:* `crates/app/src/config.rs`, `crates/app/src/models.rs`. **S**
- **Request/response caching.** A process-wide in-memory cache for non-streaming,
  tool-less completions. Keyed by a hash of the model and request payload, with
  configurable TTL via `cache_ttl_secs` in `.agents/config.toml` or the
  `HARNESS_CACHE_TTL_SECS` environment variable. Zero (the default) disables
  caching. Used by `complete` and `complete_responses` for repeated identical
  requests such as `/compact`, `/dream`, and agent system-prompt generation.
  *Where:* `crates/chat/src/cache.rs`, `crates/chat/src/complete.rs`,
  `crates/chat/src/responses.rs`, `crates/app/src/project.rs`. **M** ✓

## Workflows

`/workflow` create/list/show/edit/remove and `@workflow:<name>` recipe invocation
are implemented (see [`docs/workflows.md`](docs/workflows.md)). What remains is
Phase 3, the deterministic runner:

- **Deterministic workflow runner.** `@workflow:` today attaches the saved steps
  as reviewed procedural context and lets the model call `bash` itself; it does
  not automatically replay the commands. Add an invocation route that loads the
  named workflow and executes its steps through the existing turn permission and
  sandbox path, checking each step individually and stopping at the first
  failure, reporting partial completion.
  *Where:* `crates/commands/src/workflow.rs`, `crates/repl/src/lib.rs`. **M**

- **Project-local workflows.** Workflows live in `~/.agents/workflows` only.
  Checked-in recipes are deferred until trust semantics and first-use review are
  specified; a project-supplied workflow must be treated as untrusted input, not
  as user consent.
  *Where:* `crates/commands/src/workflow.rs`, `docs/workflows.md`. **M**

- **`@workflow:` in sub-agents.** A child cannot answer interactive approvals, so
  sub-agent access to workflows is deferred until there is a concrete need and a
  safe, bounded execution model. Start with leader-only.
  *Where:* `crates/repl/src/lib.rs`, `docs/subagents.md`. **S**

## Tools and execution

- **`apply_patch` tool.** `str_replace` and `write_file` cover edits; a unified
  diff tool would make multi-file refactors one call and one approval.
  *Where:* `crates/tools/src/spec.rs`, `crates/tools/src/dispatch.rs`, a new
  `patch.rs`. **M**
- **Pluggable web search.** `web_search` scrapes DuckDuckGo's HTML, which breaks
  when markup changes and has no API key or result metadata. Add Brave, Tavily,
  or Google backends behind config.
  *Where:* `crates/tools/src/web.rs`. **M**
- **Network grants for the sandbox.** `--unshare-net` was unconditional, and
  `request_access` only handled directories. `request_access` now accepts
  `network: true`, which keeps the sandbox's network namespace for the grant's
  lifetime (one turn, session, or project) while every unapproved command stays
  offline. It is still all-or-nothing per namespace — no per-host or per-port
  narrowing — because `bwrap` builds the namespace at `exec`.
  *Where:* `crates/tools/src/sandbox.rs`, `crates/permissions/`. **L** ✓
- **Persistent background jobs.** Jobs are killed when the harness exits
  (`--die-with-parent`), and there is no `background_list`. Add a list and an
  optional detached mode with a reattach story.
  *Where:* `crates/tools/src/background.rs`. **M**
- **Opt-in post-edit checks.** Automatically run a configured formatter, linter,
  or test command after `write_file`/`str_replace` and feed failures back.
  *Where:* `crates/tools/src/dispatch.rs`, project config. **M**
- **LSP diagnostics.** A tool that asks a language server for errors after an
  edit, instead of relying on a full `cargo check` per change.
  *Where:* a new `crates/lsp` and `crates/tools/src/dispatch.rs`. **L**
- **Lifecycle hooks.** User-configured `pre_tool`, `post_tool`,
  `session_start`, `session_end` commands (like other agent harnesses). Also
  enables audit logging and custom notifications.
  *Where:* `crates/chat/src/turn/`, `crates/app/src/config.rs`. **M**
- **User-defined slash commands.** Load `~/.agents/commands/*.md` as prompt
  templates with arguments, so repetitive prompts do not need a skill.
  *Where:* `crates/commands/src/lib.rs`, a new loader beside `agents`. **M**
- **Additional mention kinds.** `@todo`, `@note`, `@memory`, and `@session`
  would make the existing stores reachable from the input line. `@skill:` and
  `@workflow:` are implemented (the latter lands the recipe prompt through
  `WorkflowInvocation::prompt()` and does not execute anything deterministically
  yet). The extension point is already documented in `AGENTS.md` ("Adding a
  mention kind").
  *Where:* `crates/mentions/src/expand.rs`, `crates/mentions/src/walk.rs`. **S**

## Images

`@image.png`, `read_image`, `generate_image`, the content-addressed asset store and
the JSON export/import shipped — see [`docs/images.md`](docs/images.md). What is
left is the display and detection half, deliberately deferred:

- **Terminal graphics.** The transcript names an image's file; sixel/kitty/iTerm
  support would let the TUI draw it. Needs a graphics layer `crates/tui` does not
  have and a fallback per terminal.
  *Where:* `crates/tui/src/render.rs`. **M**
- **Clipboard paste.** Ctrl-V pasting a screenshot from the clipboard rather than
  saving and `@`-mentioning a file. Needs a clipboard dependency.
  *Where:* `crates/tui/src/app/keys.rs`, `crates/repl/src/lib.rs`. **S**
- **MCP image blocks.** `crates/mcp/src/convert.rs` still flattens `image`/`audio`
  blocks to a one-line placeholder. Fixing it properly means `execute_tool ->
  ToolOutcome { text, images }`, which is also the clean v2 of the `read_image`
  tool-result-to-user-part hop.
  *Where:* `crates/mcp/src/convert.rs`, `crates/tools/src/dispatch.rs`,
  `crates/chat/src/turn/inner.rs`. **M**
- **Vision capability detection.** `/models` reports input modalities on some
  providers and nothing on most; the harness attempts the request and surfaces the
  provider's error. A per-model `vision = true` override would let the turn warn
  before sending.
  *Where:* `crates/app/src/models.rs`, `crates/app/src/project.rs`. **S**
- **Per-image cost.** `usage_events` stores tokens, and generation is billed per
  image, so `/cost` reports token spend only and the tool result says so. A count
  column would make the number complete.
  *Where:* `crates/store/src/usage.rs`, `crates/app/src/cost.rs`. **S**

## Memory and knowledge

- **Semantic search.** ~~Memory, notes, and transcripts use FTS5 or substring
  scans. An optional embedding index (local or hosted) would find paraphrases that
  BM25 misses.~~ **Done.** The FTS and substring paths are unchanged and remain the
  default; a *hosted* embedding index now sits beside them, off unless
  `.agents/config.toml` has an `[embedding]` section. Vectors are stored in a
  `BLOB` column keyed by row kind and id, ranked by a Rust-side cosine over the
  existing tables (no vector extension exists in the bundled SQLite).
  *Where:* `crates/store/src/{embeddings,vector}.rs`,
  `crates/store/src/migrations/014_embeddings.sql`, `crates/app/src/semantic.rs`,
  `crates/tools/src/semantic.rs` (`semantic_search`), `crates/commands` (`/embed`).
  Design: [`docs/semantic.md`](docs/semantic.md). **L** ✓
  Three things were less obvious than they looked. **Freshness needs its own
  column**: a note body changes in place, so `text_sha256` carries current/stale/
  never-indexed, and the trigger watches `body` alone — watching the whole row
  would invalidate a vector on a `hits` bump, so a search would destroy the index
  that answered it. **A source is an endpoint *and* a model**, because two models'
  vectors are not comparable and neither are two endpoints serving one name; the
  reader filters on it, so a corpus from another model is skipped rather than
  mixed. **Three refusals, not one**: no configuration, an empty index and a
  foreign corpus each get a different sentence, because "no match" would be a lie
  the model cannot tell from a real empty result. Still open: a *local* backend
  (no model download machinery in the offline registry), embedding on write rather
  than by explicit `/embed`, and a vector reranker over the FTS paths.
- **Cross-session search UI.** The `recall` tool can search transcripts, but the
  TUI has no `/find` or picker over past sessions.
  *Where:* `crates/tui/src/render/picker.rs`, `crates/store/src/recall.rs`. **M**
- **Memory review UI.** `/memory` lists, edits, and removes; `/dream` and
  `/memorize` apply a printed plan. A diff/preview with per-entry accept/reject
  would make curation less all-or-nothing.
  *Where:* `crates/repl/src/knowledge.rs`, `crates/tui/src/`. **M**
- **Note triage queue.** Notes are an inbox for `/dream`. A UI that shows the
  inbox and lets a human promote, edit, or discard a note before dreaming would
  make the staging layer usable directly.
  *Where:* `crates/store/src/notes.rs`, `crates/tui/src/`. **M**
- **Import/export for memory.** Memory files are user-owned and portable by
  design, but there is no bulk import or merge from another checkout.
  *Where:* `crates/store/src/memory/`. **S**

## Sessions and TUI

- **Session branching.** `/rewind` deletes the chosen turn and everything after
  it. A fork/branch operation would let a user explore an alternative without
  losing the current path.
  *Where:* `crates/store/src/sessions.rs`, `crates/tui/src/app/`. **M**
- **Multiple live sessions.** The TUI switches sessions one at a time. Parallel
  panes/tabs (each with its own running turn) would make delegation and
  side-by-side comparison easier.
  *Where:* `crates/chat-tui/src/lib.rs`, `crates/tui/src/app/`. **L**
- **A target size for `/compact`.** The thresholds (warn/critical percentage and
  `keep_recent`) are now configurable — see `[compaction]` in
  [`docs/cost-config.md`](docs/cost-config.md) — but `/compact` still compacts to
  whatever `keep_recent` says rather than to a requested token or message count.
  `/compact 40k` would let a user ask for a specific size.
  *Where:* `crates/context/src/`, `crates/repl/src/session.rs`,
  `crates/chat-tui/src/lib.rs`. **S**
- **Theme and accessibility options.** Colors are hard-coded in `render.rs`.
  Add a theme file, a `NO_COLOR` mode, and a high-contrast/screen-reader layout.
  *Where:* `crates/tui/src/render.rs`. **M**
- **Completion notifications.** A turn or scheduled run that finishes while the
  terminal is unfocused sends no bell or desktop notification.
  *Where:* `crates/chat-tui/src/lib.rs`, `crates/repl/src/schedule.rs`. **S**
- **REPL quality of life.** The plain REPL has no path completion, history
  search (Ctrl-R), or fuzzy command palette; the TUI has the palette but the
  REPL does not.
  *Where:* `crates/repl/src/`. **M**
- **Mid-run cancellation for `/loop`.** The REPL `/loop` has no key handler, so
  the iteration cap is the only bound. The TUI already cancels at tool
  boundaries with Esc.
  *Where:* `crates/repl/src/lib.rs`, `docs/loop.md`. **M**

## Swarm (proposed)

Durable multi-agent orchestration is a design proposal, not implemented. The
internal ACP/mailbox protocol and SQLite ledger proposal are in
[`docs/mailbox-acp.md`](docs/mailbox-acp.md); the dedicated orchestrator role,
`swarm-god` procedure, coordinator, workers, workspaces, sleep/resume, and optional
read-only monitor are in [`docs/swarm-architecture.md`](docs/swarm-architecture.md).
The entry point remains undecided. Parallel writes should wait until tool runtime
state is run-scoped and workspace isolation is enforced by tools and sandbox.

## Sub-agents

- **Nested delegation.** `MAX_SUBAGENT_DEPTH` is 1, and `subagent` is filtered
  out of a child's tool list. Allowing depth > 1 needs a budget and a clear
  ownership story for notes and cancellation.
  *Where:* `crates/chat/src/subagent.rs`, `src/subagent.rs`. **L**
- **Per-delegation budget.** There is deliberately no step cap; adding an
  optional token/time/step budget per delegation would help unattended runs
  without reintroducing the old hard cutoff as a default.
  *Where:* `crates/chat/src/subagent.rs`. **M**
- **Sub-agent model presets.** An agent can carry a preferred model and
  provider, but there is no per-task override UI beyond the tool argument.
  *Where:* `crates/agents/src/`, `/agents`. **S**

## MCP

`docs/mcp.md` is explicit that the client is stdio + tools only. These are the
documented gaps:

- **MCP resources and prompts.** Only `tools/list` and `tools/call` are used;
  `resources/list`, `resources/read`, `prompts/list`, and `prompts/get` are not.
  *Where:* `crates/mcp/src/server.rs`, `crates/mcp/src/registry.rs`. **M**
- **HTTP/SSE transport and OAuth.** Remote MCP servers cannot be reached. This
  also needs a credential story, since tokens must not land in the sandbox.
  *Where:* `crates/mcp/src/server.rs`, `crates/mcp/src/config.rs`. **L**
- **`tools/list_changed` refresh.** Server notifications are not handled; tool
  lists refresh only on activation or an unknown alias. A live refresh needs a
  notification loop and a rule for invalidating cached aliases.
  *Where:* `crates/mcp/src/registry.rs`. **M**
- **MCP sampling.** Servers cannot ask the harness's model to complete anything.
  *Where:* `crates/mcp/src/server.rs`. **L**
- **Harness as an MCP server.** Expose the built-in tools (read/search/edit) to
  other MCP clients, reusing the policy layer. This is the inverse of the current
  client and a separate design.
  *Where:* a new crate. **L**

## Platform and sandbox

Step-by-step implementation guide: [`PLATFORM.md`](PLATFORM.md). Tasks 0–3
(fail closed, resource limits, the Landlock fallback and the Windows backend)
have shipped. The Windows backend is compile-checked but not executed on
Windows here, so its runtime/CI verification is the remaining work.

- **Windows sandbox backend.** `SandboxedCommand` now supports a native
  AppContainer profile plus a Job Object on Windows. The AppContainer SID is
  granted the project, temp, `CARGO_HOME`/`RUSTUP_HOME`, skills and session
  grants with `icacls`, and nothing else, so `%USERPROFILE%` is denied; with no
  network capability the child cannot open a socket. The Job Object supplies
  `--die-with-parent` (kill-on-close), the whole-tree timeout kill and the
  memory/process ceilings. Because `CommandExt::raw_attribute` is still
  unstable, `sandbox/windows.rs` calls `CreateProcessW` itself. The old
  unsandboxed `Command` fallback is gone (PLATFORM.md Task 0), and a profile
  that cannot be created refuses the command.
  *Where:* `crates/tools/src/sandbox/windows.rs`, `crates/tools/src/sandbox.rs`. **L** ✓
  Runtime behaviour (ACL grants, network denial, job-object kill) is not
  verified on Linux; a Windows host or CI job is still needed for that.
- **Fallback confinement on Linux.** A missing `bwrap` is fatal by design. A
  Landlock/seccomp backend would extend support to hosts where `bwrap` is not
  installable, without silently running unsandboxed.
  *Where:* `crates/tools/src/sandbox.rs`. **L** ✓
  A Landlock backend exists behind `HARNESS_SANDBOX_BACKEND=landlock` (ABI 4+,
  i.e. Linux 6.7+, so the network can be denied). It is deliberately **not** the
  automatic replacement for a missing `bwrap`: `auto` still refuses, because
  Landlock has no PID namespace, a grant cannot narrow a writable parent, and
  (until ABI 10) it cannot deny UDP. A seccomp layer and user namespaces would
  close the first and third of those; that is still open.
- **Sandbox resource limits.** `bwrap` set no memory/CPU ceiling; only the
  background-job count and command timeout bounded a run.
  *Where:* `crates/tools/src/sandbox.rs`, `crates/tools/src/background.rs`. **M** ✓
  Linux commands now run under `prlimit --as/--cpu/--nproc` applied before
  `bwrap` (`RLIMIT_AS` 8 GiB by default, CPU and processes opt-in through
  `HARNESS_SANDBOX_*`; `0` disables). A requested ceiling that `prlimit` cannot
  apply refuses the command, `/doctor` prints the effective values, and a
  signal exit is reported as a signal rather than as a timeout. macOS applies
  no limits, and says so.

## Developer experience and observability

- **CI and lint config.** The repo has no formatter, clippy, or CI configuration.
  Add `rustfmt.toml` (matching the tab/space conventions), a clippy allowlist,
  and a workflow that runs `cargo test`.
  *Where:* repository root. **S**
- **Structured audit log.** Tool calls, approvals, denials, and permission
  decisions are rendered but not recorded in a machine-readable log.
  *Where:* `crates/chat/src/turn/`, `crates/permissions/`. **M**
- **Encryption at rest.** The SQLite database stores full transcripts in plain
  text. Optional encryption (or a documented "put the DB on an encrypted disk"
  check) would matter for shared machines.
  *Where:* `crates/store/src/connection.rs`. **M**
- **Performance benchmarks.** No benchmark covers context compaction, FTS
  recall, or TUI frame cost; regressions are caught only by tests.
  *Where:* new `benches/`. **S**
- **Crash reporting.** Besides repairing missing tool results on load, there is
  no capture of panics or failed turns for later inspection.
  *Where:* `src/main.rs`, `crates/chat/src/turn/`. **M**

---

## Deliberate non-goals

These look like gaps but are intentional. Revisit the linked design before
changing them.

- **Running unsandboxed when no backend is available.** The sandbox is the only
  read boundary a shell has; a fallback would silently widen it, so a missing
  `bwrap`/`sandbox-exec` and a target with neither both refuse. See
  `docs/sandbox.md`.
- **Retrying a broken stream.** Its deltas are already in the transcript, so a
  retry would duplicate text. See `AGENTS.md` (retry).
- **Recursive sub-agents with no bound.** `MAX_SUBAGENT_DEPTH = 1` and the
  filtered tool list exist to keep delegation from becoming unbounded fan-out.
- **Storing curated memory in SQLite.** Memory is user-owned Markdown so it can
  be read, diffed, and committed. See `docs/notes-memory-dream.md`.
- **Auto-approving an interpreter grant.** `allows_bash` reads the command
  string, not the child process, so an interpreter grant is effectively
  arbitrary code execution. See `docs/permissions.md`.
- **Merging project MCP manifests into global ones.** A cloned repository must
  not be able to widen a trusted global server's permissions. See `docs/mcp.md`.
- **A `mcp__server__*` wildcard.** It would hand the model an
  attacker-controlled tool name; aliases are granted one by one. See `docs/mcp.md`.
- **Parallel tool execution inside one turn.** Tools run in `spawn_blocking` and
  the turn checks cancellation at each boundary; parallel execution would need a
  separate cancellation and ordering story.
