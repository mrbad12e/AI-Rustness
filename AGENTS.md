# AGENTS.md

Single-binary Rust workspace that talks to an OpenAI-compatible chat API with **native tool calling** (`tools` + `tool_choice: "auto"`), executes the model's tool calls locally, and feeds results back. The binary owns the CLI/REPL; `tools`, `store`, `chat`, `commands`, `tui`, `tui-markdown`, `chat-protocol`, and `shells` are library crates.

## Commands

```bash
cargo build                  # compile check (whole workspace)
cargo test                   # 60 offline tests across all crates
cargo test -p store          # one crate only
cargo run                    # new session: last-used model from ~/.agents/active.json
MY_RUST_HARNESS_DB=/tmp/opencode/h.db ./target/debug/my-rust-harness --prompt "explain @src/main.rs"
MY_RUST_HARNESS_DB=/tmp/opencode/h.db ./target/debug/my-rust-harness --tui
printf '0\n0\n<prompt>\nexit\n' | MY_RUST_HARNESS_DB=/tmp/opencode/h.db ./target/debug/my-rust-harness --choose
```

- `cargo test` needs no network or API key. `default-members` includes every crate, so plain `cargo test` runs the whole suite. `cargo run` still resolves to the root binary. There is still no lint/CI/formatter config.
- Unit tests live outside the source files: `crates/chat/test/chat.rs`, `crates/store/test/store.rs`, `crates/commands/test/commands.rs`, `crates/tui/test/tui.rs`, `crates/tui-markdown/test/markdown.rs`, `crates/shells/test/shells.rs`, `crates/tools/test/tools.rs`, and the root package's `test/active.rs` / `test/mentions.rs`. Each is wired with `#[cfg(test)] #[path = "../test/<name>.rs"] mod tests;`, which keeps access to private items while shortening the source files.
- Always set `MY_RUST_HARNESS_DB` for scripted runs: the default DB is the real `$HOME/.agents/harness.db` and sessions are written immediately.
- The workspace builds without warnings; don't reintroduce the old unused `toml` dep.

## Workspace layout

- Root package `my-rust-harness`: `src/main.rs` (CLI/session setup), `src/repl.rs` (prompt loop + one-shot `run_once`), `src/chat_tui.rs` (full-screen chat loop), `src/mentions.rs` (`@path` expansion), `src/config.rs`, `src/models.rs`, `src/prompt.rs`.
- `crates/chat-protocol`: dependency-light wire types (`ChatMessage`, `ToolCall`, `SessionOptions`, `ThinkingKwargs`) and the `ChatObserver` trait. It has no HTTP, async runtime, storage, or tool dependencies, so `commands` and the UI can share these types without compiling the chat client.
- `crates/tui-markdown`: `pulldown-cmark`-based Markdown-to-blocks parser. Assistant messages become width-independent blocks (headings, emphasis, lists, quotes, code, tables); the renderer wraps them at draw time.
- `crates/tui`: crossterm-based UI layer only: `App` state/input editing, width-aware transcript rendering split across `render/` (`transcript`, `table`, `wrap`, `panel`, `picker`, `shells`, `input`), terminal raw-mode/alternate-screen guard, and a background `EventReader`. It knows nothing about chat, HTTP, or SQLite; the binary translates `ChatObserver` callbacks into `tui::Update`s. Wrapping is word-aware and uses `unicode-width`, so resizing reflows instead of keeping stale character breaks. Entries cache their parsed blocks; wrapping still runs at draw time. It owns a `Shells` registry and parses `str_replace` arguments with `serde_json` for its diff view.
- `crates/shells`: background shells for the TUI. `start` runs `bash -c <command>` with stdin closed and a bounded stdout/stderr tail (`OUTPUT_LINES`), `poll` reaps exits with `try_wait`, and `kill` sends `SIGKILL`. Reader threads, not an async runtime. Dropping the registry kills whatever still runs, so builds do not outlive the TUI.
- `crates/tools`: `ToolSpec` schemas, `execute_tool` dispatch, file/search implementations, and the `sandbox` module. `str_replace` requires exactly one exact match, rejects an empty `old_str`, and rejects a snippet that starts or ends inside a word or number (`let answer = 4` inside `let answer = 42;`), because that would silently rewrite only part of it. Its result reports the edited line number plus the changed lines; a miss explains itself (occurrence line numbers, a whitespace-only match, CRLF line endings) instead of only counting.
- `crates/store`: SQLite persistence split into `connection.rs` (handle/pragmas), `sessions.rs` (session rows + lookup), `messages.rs` (message rows + repair), and `migrate.rs` (schema versions); `lib.rs` only declares modules and re-exports the API. No HTTP or chat-wire knowledge.
- `crates/chat`: HTTP transport, history conversion, and the `run_turn` native tool-calling loop, split into `wire`, `stream`, `history`, `observer`, and `turn` modules. The observer reports streamed `thinking_delta`/`assistant_delta` fragments plus `thinking_end`/`assistant_end`, and emits `tool_call` before executing each tool. Tools run in `tokio::task::spawn_blocking` so the UI can repaint the request while a slow command runs. SSE streaming falls back to JSON when a provider ignores `stream: true`. No prompts or slash-command parsing.
- `crates/commands`: slash-command parsing/handling and history rendering. It depends on `chat-protocol` (message/options types) and `store` (persisting `/thinking` and `/stream`), but owns no HTTP or prompt input.
- Splitting these crates keeps `reqwest`/`tokio` out of `commands`, `tools`, and `store`, keeps `crossterm` out of everything but `tui`, and lets parser or command tests rebuild without the chat client or renderer. `tui` itself has no async runtime dependency: the binary polls its channels from the tokio loop.

## Runtime flow and gotchas

- `main.rs`: parse args -> open the SQLite store -> `--list`/`--rename`/`--delete`/`--resume` actions, otherwise resolve provider/model -> create session -> `repl::run_chat` (or `repl::run_once` for `--prompt`). A new session resolves in this order: `--provider` (provider only), then `~/.agents/active.json`, then the interactive menus. Only adding a provider rewrites `$HOME/.agents/config.json` (plaintext API key, no env-var support); the `/models` request happens only when the model menu is needed.
- `--prompt <TEXT>` sends exactly one user turn and exits without reading stdin; it works for a new session and with `--resume`, and the turn is persisted normally. It is rejected with `--list`/`--rename`/`--delete`, and empty text is rejected.
- `--tui` swaps the line REPL for the crossterm front end. It works for new and resumed sessions, can be combined with `--thinking`/`--stream`/`--provider`/`--choose`, and is rejected with `--prompt` and the management actions (`--list`/`--rename`/`--delete`). The TUI owns the alternate screen, so the chat turn runs concurrently with key handling and reports output through `chat::ChatObserver` instead of printing to stdout. `/thinking`, `/stream`, `/history`, `/help`, and `exit` work there; Ctrl-T toggles thinking and Ctrl-C quits. Assistant output is rendered as Markdown with compact gutters (user `▌ `, assistant none, tool requests `→ `, tool/thinking output `│ `) rather than `You:`/`Assistant:` labels. Tool requests are shown before their results, and streamed text is appended to one entry per block (deltas are coalesced per frame so Markdown is not reparsed per token). Successful tool output is stored and replayed to the model but drawn only after Ctrl-O expands it (the status line shows `tools:hidden` until then); tool errors always appear. `str_replace` never shows its JSON arguments: it is drawn as `→ str_replace <path>` plus red `-` and green `+` lines (capped at 8 per side), and its result (edited line number and lines) expands like any other tool output.
- TUI scrollback: ↑/↓ one line, PgUp/PgDn ten, Shift-↑/↓ five, Ctrl-Home top, Ctrl-End bottom. When scrolled away from the bottom, new output increases the offset by the same number of rendered lines so the visible region stays anchored; a pure resize reflows without that adjustment. Ctrl-S (or `/sessions`) opens a session picker; ↑/↓ select, Enter switches (loading that session's stored options/history and provider key), Esc closes. The picker and switch are rejected while a turn is busy.
- TUI background shells: Ctrl-B with a non-empty input starts that line in the background (it is not sent to the model) and opens the shells panel; with an empty input it toggles the panel. In the panel ↑/↓ move, Ctrl-D kills the selected shell, Esc/Ctrl-B close it. The panel shows id, state, command, and the latest output line; the status line shows `tools:shown|hidden` and the running count. User shells run unsandboxed in the launch CWD, unlike the model's `bash` tool.
- `@path` mentions are expanded by `repl::run_once` (via `src/mentions.rs`) before the user message is sent and persisted, so resume replays the exact attached content instead of re-reading files. `@file` appends `<file path="…">…</file>`; `@dir` appends a sorted `<directory path="…">` listing. A mention must start the input or follow whitespace/`([{<`, so `dev@example.com` is untouched; `@"path with spaces"` works, and trailing sentence punctuation is ignored when resolving. Attachments are capped at 256 KiB per file and 1 MiB per message, binary files are skipped, and problems print a `warning:` without dropping the raw token. Add future kinds (e.g. `@<agent>`) in `resolve_mention` without changing the tokenizer.
- `~/.agents/active.json` stores the last-used model as `{"provider", "base_url", "model"}` (pretty JSON, trailing newline). It is written after every new session and on resume, and read only for new sessions. Missing/malformed files or a provider that disappeared from `config.json` fall back to the menus; `--choose` forces the menus anyway.
- `--resume <id|prefix|latest>` skips the provider/model menus and the `/models` request, uses the session row's stored provider/base_url/model, re-reads the API key by stored provider name, and replays the stored transcript. It warns if the current directory differs from the session's stored `cwd`. `--provider`/`--choose` are rejected with `--resume`; `--prompt` is allowed.
- `--thinking` / `--no-thinking` and `--stream` / `--no-stream` set extended thinking and response streaming for a new session (streaming defaults on), or override them when resuming (the overrides are persisted in `options_json`). Inside chat, `/thinking [on|off]` and `/stream [on|off]` toggle and persist them; `/history` reprints recent turns; `/help` lists commands. `exit` and `/exit` both quit.
- Chat request uses the stored session options: `stream`, `chat_template_kwargs: {thinking}`, and `tool_choice` (`auto`). Streamed responses are read as SSE (`data:` lines); if a provider ignores `stream: true` and returns JSON, the body is parsed as a normal response. With thinking on, the provider's `reasoning_content` is forwarded to the observer as it streams (`PrintObserver` prints `[thinking]…[/thinking]`), stored, and never replayed to the API. Tool requests are reported through `tool_call` before `execute_tool` runs.
- On resume the last 20 non-system messages are printed before the prompt (`/history` reprints them); tool calls show as `Assistant -> name(args)` in the CLI and `→ name(args)` in the TUI, with truncated result lines. The model still receives the full transcript.
- Interactive inputs come from stdin in order: provider index (or `N`; skipped when `active.json`/`--provider` decides), model index (default 0; skipped when `active.json` decides), then chat lines until `exit`. Piping input is the only non-interactive mode besides `--prompt`, which never reads stdin.
- Provider indices come from `HashMap` iteration, so their order is not stable across runs/processes once more than one provider is stored. Model indices follow the remote `/models` response order, not a fixed list.
- The model must support native tool calls; the old custom `<tool_call>` text format is gone.
- Model-visible tool output is a plain string prefixed `[tool result: name]` / `[tool error: name]`; the tool loop repeats until the model returns no `tool_calls`.

## Session persistence

- DB path precedence: `--db` > `MY_RUST_HARNESS_DB` > `$HOME/.agents/harness.db`. `rusqlite` is compiled with `bundled`, so no system SQLite is needed. Schema lives in `crates/store/src/migrations/001_init.sql`; persistence code is in `crates/store/src/` (`connection.rs`, `sessions.rs`, `messages.rs`, `migrate.rs`).
- One `messages` row per API message, appended immediately as it happens. Assistant `tool_calls` are stored as raw JSON and replayed unchanged; tool rows store the exact `[tool result/error: …]` string the model saw plus `tool_call_id`/`tool_name`/`is_error`. `reasoning_content` is persisted for display but never sent back.
- `create_session` atomically inserts the session and its `seq = 0` system message. Resume replays that stored prompt instead of regenerating it. `repl::run_chat` owns the `next_seq` counter; `chat::run_turn` increments it as each message is persisted.
- `options_json` stores `{thinking, stream, tool_choice}`. It is parsed with per-field serde defaults on load (`{}` falls back to thinking off / non-streaming / `auto`; malformed JSON uses `SessionOptions::default()`, which enables streaming), and `Store::update_options` persists `/thinking`, `/stream`, and CLI overrides.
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

- `crates/tools/src/lib.rs`, `crates/tools/src/sandbox.rs`, and all `crates/store/src/*.rs` files use tabs; other files (including `crates/tui`) use 4 spaces, and imports are not rustfmt-sorted. `cargo fmt --check` already reports many diffs, so don't run a repo-wide `cargo fmt` as a "cleanup".
- `decoy_checksum_seed()` at the end of `crates/tools/src/lib.rs` is a deliberate test fixture for grep/`read_lines`/`str_replace`, not dead code to delete.