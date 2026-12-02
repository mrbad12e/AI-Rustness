# AGENTS.md

Single-binary Rust CLI that talks to an OpenAI-compatible chat API with **native tool calling** (`tools` + `tool_choice: "auto"`), executes the model's tool calls locally, and feeds results back.

## Commands

```bash
cargo build                  # compile check
cargo test                   # 9 offline tests: store migrations/round-trip/repair + replay/options
cargo run                    # interactive: pick provider -> model -> chat
printf '0\n<model>\n<prompt>\nexit\n' | MY_RUST_HARNESS_DB=/tmp/opencode/h.db ./target/debug/my-rust-harness
```

- `cargo test` needs no network or API key. There is still no lint/CI/formatter config.
- Always set `MY_RUST_HARNESS_DB` for scripted runs: the default DB is the real `$HOME/.agents/harness.db` and sessions are written immediately.
- Expected build warnings: unused dep `toml`, unused `Path` import, unused `sandboxed` field/methods, unused `refusal` field. These are not failures.

## Runtime flow and gotchas

- `main.rs`: parse args -> open the SQLite store -> `--list`/`--rename`/`--delete`/`--resume` actions, otherwise load config -> `GET {base_url}/models` -> pick model index -> create session -> `chat::run_chat`. New-session runs **rewrite `$HOME/.agents/config.json`** (plaintext API key, no env-var support); `--resume` does not touch it.
- `--resume <id|prefix|latest>` skips the provider/model menus and the `/models` request, re-reads the API key by the session's stored provider name, and replays the stored transcript. It warns if the current directory differs from the session's stored `cwd`.
- `--thinking` / `--no-thinking` set extended thinking for a new session, or override it when resuming (the override is persisted in `options_json`). Inside chat, `/thinking [on|off]` toggles and persists it; `/history` reprints recent turns; `/help` lists commands. `exit` and `/exit` both quit.
- Chat request uses the stored session options: `stream` (always false in practice), `chat_template_kwargs: {thinking}`, and `tool_choice` (`auto`). With thinking on, the provider's `reasoning_content` is printed in `[thinking]…[/thinking]`, stored, and never replayed to the API.
- On resume the last 20 non-system messages are printed before the prompt (`/history` reprints them); tool calls show as `Assistant -> name(args)` with truncated result lines. The model still receives the full transcript.
- All three interactive inputs come from stdin in order: provider index (or `N`), model index (default 0), then chat lines until `exit`. Piping input is the only non-interactive mode.
- Provider indices come from `HashMap` iteration, so their order is not stable across runs/processes once more than one provider is stored. Model indices follow the remote `/models` response order, not a fixed list.
- The model must support native tool calls; the old custom `<tool_call>` text format is gone.
- Model-visible tool output is a plain string prefixed `[tool result: name]` / `[tool error: name]`; the tool loop repeats until the model returns no `tool_calls`.

## Session persistence

- DB path precedence: `--db` > `MY_RUST_HARNESS_DB` > `$HOME/.agents/harness.db`. `rusqlite` is compiled with `bundled`, so no system SQLite is needed. Schema lives in `src/migrations/001_init.sql`, logic in `src/store.rs`.
- One `messages` row per API message, appended immediately as it happens. Assistant `tool_calls` are stored as raw JSON and replayed unchanged; tool rows store the exact `[tool result/error: …]` string the model saw plus `tool_call_id`/`tool_name`/`is_error`. `reasoning_content` is persisted for display but never sent back.
- `create_session` atomically inserts the session and its `seq = 0` system message. Resume replays that stored prompt instead of regenerating it. `run_chat` owns the `next_seq` counter.
- `options_json` stores `{thinking, stream, tool_choice}`. It is parsed with defaults on load (`{}` and malformed JSON fall back to thinking off / `auto`), and `Store::update_options` persists `/thinking` and CLI overrides.
- A crash can leave assistant tool calls with missing results. `load_session` appends synthetic `interrupted before the tool result was saved` tool rows to keep the transcript API-valid; this repair is idempotent.
- Migrations are append-only: add `002_*.sql`, bump the version, never edit an applied file. A DB with a newer `user_version` is a hard error.
- `--list` prints 16-char ids: UUIDv7's first 8 hex chars only distinguish sessions ~65 seconds apart. Resume accepts any unique prefix and errors on ambiguity.
- Store tests use `open_in_memory()` plus temp dirs; `cargo test` is the fast regression suite. Don't point tests at the real DB.

## Adding a tool

A tool needs **both** edits in `src/tools.rs`:

1. A `ToolSpec` entry in `tools()` (schema is a `serde_json::Value`; the `OnceLock<Vec<ToolSpec>>` exists because `Value` isn't const-constructible; `name` is `&'static str`).
2. A matching arm in `execute_tool()` plus the implementation fn.

Schemas set `additionalProperties: false`; malformed/missing args return `Err(String)`. Optional integers are parsed with `positive_usize` (0/negative become `None`).

## Sandboxed command execution

- `src/sandbox.rs` wraps commands with `bwrap` on Linux (if installed; it is here) and `sandbox-exec` on macOS, falling back to a plain `Command` otherwise.
- Under bwrap: `/` is read-only, the launch CWD is the only writable path, and the network is unshared. So `bash`/`execute` cannot reach the internet or write outside the repo even though the harness's own `reqwest` calls can.
- Relative paths in tools resolve against the harness's launch CWD, not a configurable root. `str_replace` requires exactly one match.
- Use `SandboxedCommand::run_output()` when a nonzero exit is a valid result (e.g. `grep` exit 1 = no matches); `run()` turns nonzero exits into errors.

## Style notes

- `src/tools.rs`, `src/sandbox.rs`, and `src/store.rs` use tabs; other files use 4 spaces, and imports are not rustfmt-sorted. `cargo fmt --check` already reports many diffs, so don't run a repo-wide `cargo fmt` as a "cleanup".
- `decoy_checksum_seed()` at the end of `src/tools.rs` is a deliberate test fixture for grep/`read_lines`/`str_replace`, not dead code to delete.