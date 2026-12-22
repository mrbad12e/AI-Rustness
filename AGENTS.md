# Contributing to my-rust-harness

One Rust workspace builds a single chat client. Start with the [documentation index](docs/README.md)
for the feature you are changing. Keep implementation details in the relevant guide, not here.

## Build and run

Run from the repository root:

```sh
cargo build
cargo test                 # workspace; no provider credentials needed
cargo test -p store        # one crate
```

For manual runs, use a disposable database. The default is the user's real
`~/.agents/harness.db`, and the client writes messages immediately. `--db` overrides
`MY_RUST_HARNESS_DB`. This redirects SQLite only, not credentials, memory or project files.

```sh
scratch=$(mktemp -d) || exit 1
MY_RUST_HARNESS_DB="$scratch/harness.db" cargo run
MY_RUST_HARNESS_DB="$scratch/harness.db" cargo run -- --prompt 'Describe the workspace'
rm -rf -- "$scratch"
```

A terminal selects the TUI automatically. Piped stdin selects the line REPL; `--prompt`
sends one turn without reading stdin. Unlike the offline suite, these runs can call a provider.

## Where to change code

| Task | Start here |
| --- | --- |
| CLI, startup, session selection, child provider resolution | `src/main.rs`, `src/subagent.rs` |
| Config, prompts, models, cost, transcripts, diagnostics | `crates/app` |
| Line REPL, one-shot turns, schedule execution | `crates/repl` |
| Full-screen loop, input, drawing, Markdown | `crates/chat-tui`, `crates/tui`, `crates/tui-markdown` |
| Slash commands, mentions, agent definitions | `crates/commands`, `crates/mentions`, `crates/agents` |
| Provider requests, streaming, retries, tool loop | `crates/chat` |
| Shared messages, options, usage, observer callbacks | `crates/chat-protocol` |
| Context sizing, history splitting, compaction | `crates/context` |
| Tool schemas, execution, sandbox, MCP client | `crates/tools`, `crates/mcp` |
| Policy, approvals and access grants | `crates/permissions` |
| SQLite, migrations and file-backed memory | `crates/store` |
| Swarm plans, scheduling, workers, recovery | `crates/swarm` (library; see [status](docs/swarm.md)) |
| User background shells, decision prompts, TODO lists | `crates/shells`, `crates/decision`, `crates/todo` |

Keep HTTP and async execution out of the parser, storage, protocol and rendering layers.
See [runtime and extension points](docs/runtime.md) for the path from input to replay.

## Invariants

- **Permissions:** first match wins. An empty session rule list means unrestricted,
  not deny-all. Check the tool and its target. Filter disabled tools both when offering
  and executing them, including child sessions. See [permissions](docs/permissions.md).
- **Shells:** command-string checks are not isolation. Model commands must go through
  the [sandbox](docs/sandbox.md), including background jobs. The TUI's user-initiated
  shells are separate. Never use them to run a model command.
- **History:** persist every tool result, including denials and cancellations. Never
  compact across a tool call and its result. Append numbered migrations; don't edit
  applied migrations. Update `crates/store/src/migrate.rs` and migration tests together.
- **Shared behavior:** keep the REPL, TUI and unattended paths on the same policy and
  execution helpers. Scheduled jobs must not become unrestricted via a different entry point.
- **Rendering:** invalidate `Entry` layout caches when text or collapse state changes.
  Use `App::event_changes_screen` to avoid repainting on mouse motion or key releases.

## Tests and style

- Put unit tests in `crates/<crate>/test/` or the root `test/` directory. Follow the
  adjacent `#[cfg(test)]` and `#[path = "../test/…"]` pattern to access private items.
- Use in-memory stores or a named `Scratch` guard for temporary directories. Keep the
  guard alive until the last read. In `Drop`, ignore cleanup errors; never `unwrap`.
  The process-wide tools knowledge fixture instead lives under `target/` and prunes stale runs.
- Pass test settings explicitly rather than installing process-wide `OnceLock` values.
  Keep `grant_guard` and `background_guard` on the same mutex: both use the grant registry.
- Match the file's indentation and import order. Much of `tools`, `permissions` and
  `store` uses tabs; other files usually use four spaces. Avoid workspace-wide reformatting.
- Keep `decoy_checksum_seed()` in `crates/tools/src/web.rs`; it's a search/edit fixture.
- Update the relevant guide when behavior changes. Label proposals explicitly and link
  new guides from [docs/README.md](docs/README.md).
