# AGENTS.md

Single-binary Rust workspace that talks to an OpenAI-compatible chat API with **native tool calling** (`tools` + `tool_choice: "auto"`), executes the model's tool calls locally, and feeds results back. The binary owns the CLI/REPL; `tools`, `store`, `chat`, and `commands` are library crates.

## Commands

```bash
cargo build                  # compile check (whole workspace)
cargo test                   # 21 offline tests across all crates
cargo test -p store          # one crate only
cargo run                    # new session: last-used model from ~/.agents/active.json
MY_RUST_HARNESS_DB=/tmp/opencode/h.db ./target/debug/my-rust-harness --prompt "explain @src/main.rs"
printf '0\n0\n<prompt>\nexit\n' | MY_RUST_HARNESS_DB=/tmp/opencode/h.db ./target/debug/my-rust-harness --choose
```

- `cargo test` needs no network or API key. `default-members` includes every crate, so plain `cargo test` runs the whole suite. `cargo run` still resolves to the root binary. There is still no lint/CI/formatter config.
- Unit tests live outside the source files: `crates/chat/test/chat.rs`, `crates/store/test/store.rs`, `crates/commands/test/commands.rs`, and the root package's `test/active.rs` / `test/mentions.rs`. Each is wired with `#[cfg(test)] #[path = "../test/<name>.rs"] mod tests;`, which keeps access to private items while shortening the source files.
- Always set `MY_RUST_HARNESS_DB` for scripted runs: the default DB is the real `$HOME/.agents/harness.db` and sessions are written immediately.
- The workspace builds without warnings; don't reintroduce the old unused `toml` dep.

## Workspace layout

- Root package `my-rust-harness`: `src/main.rs` (CLI/session setup), `src/repl.rs` (prompt loop + one-shot `run_once`), `src/mentions.rs` (`@path` expansion), `src/config.rs`, `src/models.rs`, `src/prompt.rs`.
- `crates/tools`: `ToolSpec` schemas, `execute_tool` dispatch, file/search implementations, and the `sandbox` module.
- `crates/store`: SQLite persistence split into `connection.rs` (handle/pragmas), `sessions.rs` (session rows + lookup), `messages.rs` (message rows + repair), and `migrate.rs` (schema versions); `lib.rs` only declares modules and re-exports the API. No HTTP or chat-wire knowledge.
- `crates/chat`: wire types, `SessionOptions`, history conversion, and `run_turn` (the native tool-calling loop). No prompts or slash-command parsing.
- `crates/commands`: slash-command parsing/handling and history rendering. It depends on `chat` (message/options types) and `store` (persisting `/thinking`), but owns no HTTP or prompt input.
- Splitting these crates keeps `reqwest`/`tokio` out of `tools` and `store`, and lets edits to the binary avoid rebuilding the libraries.

## Runtime flow and gotchas

- `main.rs`: parse args -> open the SQLite store -> `--list`/`--rename`/`--delete`/`--resume` actions, otherwise resolve provider/model -> create session -> `repl::run_chat` (or `repl::run_once` for `--prompt`). A new session resolves in this order: `--provider` (provider only), then `~/.agents/active.json`, then the interactive menus. Only adding a provider rewrites `$HOME/.agents/config.json` (plaintext API key, no env-var support); the `/models` request happens only when the model menu is needed.
- `--prompt <TEXT>` sends exactly one user turn and exits without reading stdin; it works for a new session and with `--resume`, and the turn is persisted normally. It is rejected with `--list`/`--rename`/`--delete`, and empty text is rejected.
- `@path` mentions are expanded by `repl::run_once` (via `src/mentions.rs`) before the user message is sent and persisted, so resume replays the exact attached content instead of re-reading files. `@file` appends `<file path="…">…</file>`; `@dir` appends a sorted `<directory path="…">` listing. A mention must start the input or follow whitespace/`([{<`, so `dev@example.com` is untouched; `@"path with spaces"` works, and trailing sentence punctuation is ignored when resolving. Attachments are capped at 256 KiB per file and 1 MiB per message, binary files are skipped, and problems print a `warning:` without dropping the raw token. Add future kinds (e.g. `@<agent>`) in `resolve_mention` without changing the tokenizer.
- `~/.agents/active.json` stores the last-used model as `{"provider", "base_url", "model"}` (pretty JSON, trailing newline). It is written after every new session and on resume, and read only for new sessions. Missing/malformed files or a provider that disappeared from `config.json` fall back to the menus; `--choose` forces the menus anyway.
- `--resume <id|prefix|latest>` skips the provider/model menus and the `/models` request, uses the session row's stored provider/base_url/model, re-reads the API key by stored provider name, and replays the stored transcript. It warns if the current directory differs from the session's stored `cwd`. `--provider`/`--choose` are rejected with `--resume`; `--prompt` is allowed.
- `--thinking` / `--no-thinking` set extended thinking for a new session, or override it when resuming (the override is persisted in `options_json`). Inside chat, `/thinking [on|off]` toggles and persists it; `/history` reprints recent turns; `/help` lists commands. `exit` and `/exit` both quit.
- Chat request uses the stored session options: `stream` (always false in practice), `chat_template_kwargs: {thinking}`, and `tool_choice` (`auto`). With thinking on, the provider's `reasoning_content` is printed in `[thinking]…[/thinking]`, stored, and never replayed to the API.
- On resume the last 20 non-system messages are printed before the prompt (`/history` reprints them); tool calls show as `Assistant -> name(args)` with truncated result lines. The model still receives the full transcript.
- Interactive inputs come from stdin in order: provider index (or `N`; skipped when `active.json`/`--provider` decides), model index (default 0; skipped when `active.json` decides), then chat lines until `exit`. Piping input is the only non-interactive mode besides `--prompt`, which never reads stdin.
- Provider indices come from `HashMap` iteration, so their order is not stable across runs/processes once more than one provider is stored. Model indices follow the remote `/models` response order, not a fixed list.
- The model must support native tool calls; the old custom `<tool_call>` text format is gone.
- Model-visible tool output is a plain string prefixed `[tool result: name]` / `[tool error: name]`; the tool loop repeats until the model returns no `tool_calls`.

## Session persistence

- DB path precedence: `--db` > `MY_RUST_HARNESS_DB` > `$HOME/.agents/harness.db`. `rusqlite` is compiled with `bundled`, so no system SQLite is needed. Schema lives in `crates/store/src/migrations/001_init.sql`; persistence code is in `crates/store/src/` (`connection.rs`, `sessions.rs`, `messages.rs`, `migrate.rs`).
- One `messages` row per API message, appended immediately as it happens. Assistant `tool_calls` are stored as raw JSON and replayed unchanged; tool rows store the exact `[tool result/error: …]` string the model saw plus `tool_call_id`/`tool_name`/`is_error`. `reasoning_content` is persisted for display but never sent back.
- `create_session` atomically inserts the session and its `seq = 0` system message. Resume replays that stored prompt instead of regenerating it. `repl::run_chat` owns the `next_seq` counter; `chat::run_turn` increments it as each message is persisted.
- `options_json` stores `{thinking, stream, tool_choice}`. It is parsed with defaults on load (`{}` and malformed JSON fall back to thinking off / `auto`), and `Store::update_options` persists `/thinking` and CLI overrides.
- A crash can leave assistant tool calls with missing results. `load_session` appends synthetic `interrupted before the tool result was saved` tool rows to keep the transcript API-valid; this repair is idempotent.
- Migrations are append-only: add `002_*.sql`, bump the version, never edit an applied file. A DB with a newer `user_version` is a hard error.
- `--list` prints 16-char ids: UUIDv7's first 8 hex chars only distinguish sessions ~65 seconds apart. Resume accepts any unique prefix and errors on ambiguity.
- Store tests use `open_in_memory()` plus temp dirs; `cargo test` is the fast regression suite. Don't point tests at the real DB.
- Adding a slash command: parse it in `crates/commands/src/lib.rs` (`Command` enum + `handle`), and make sure `is_command`/`is_exit` still gate the REPL correctly.

## Adding a tool

A tool needs **both** edits in `crates/tools/src/lib.rs`:

1. A `ToolSpec` entry in `tools()` (schema is a `serde_json::Value`; the `OnceLock<Vec<ToolSpec>>` exists because `Value` isn't const-constructible; `name` is `&'static str`).
2. A matching arm in `execute_tool()` plus the implementation fn.

Schemas set `additionalProperties: false`; malformed/missing args return `Err(String)`. Optional integers are parsed with `positive_usize` (0/negative become `None`).

## Sandboxed command execution

- `crates/tools/src/sandbox.rs` wraps commands with `bwrap` on Linux (if installed; it is here) and `sandbox-exec` on macOS, falling back to a plain `Command` otherwise.
- Under bwrap: `/` is read-only, the launch CWD is the only writable path, and the network is unshared. So `bash`/`execute` cannot reach the internet or write outside the repo even though the harness's own `reqwest` calls can.
- Relative paths in tools resolve against the harness's launch CWD, not a configurable root. `str_replace` requires exactly one match.
- Use `SandboxedCommand::run_output()` when a nonzero exit is a valid result (e.g. `grep` exit 1 = no matches); `run()` turns nonzero exits into errors.

## Style notes

- `crates/tools/src/lib.rs`, `crates/tools/src/sandbox.rs`, and all `crates/store/src/*.rs` files use tabs; other files use 4 spaces, and imports are not rustfmt-sorted. `cargo fmt --check` already reports many diffs, so don't run a repo-wide `cargo fmt` as a "cleanup".
- `decoy_checksum_seed()` at the end of `crates/tools/src/lib.rs` is a deliberate test fixture for grep/`read_lines`/`str_replace`, not dead code to delete.