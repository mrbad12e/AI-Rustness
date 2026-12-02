# AGENTS.md

Single-binary Rust CLI that talks to an OpenAI-compatible chat API with **native tool calling** (`tools` + `tool_choice: "auto"`), executes the model's tool calls locally, and feeds results back.

## Commands

```bash
cargo build                  # only real verification step; no tests exist
cargo run                    # interactive: pick provider -> model -> chat
printf '0\n<model>\n<prompt>\nexit\n' | ./target/debug/my-rust-harness   # scripted run
```

- There is no test suite (`src/` has no `#[test]`), no CI, no linter/formatter config. Do not claim `cargo test` covers anything.
- Expected build warnings: unused deps `anyhow`/`toml`, unused `Path` import, unused `sandboxed` field/methods, unused `refusal`/`reasoning_content`. These are not failures.

## Runtime flow and gotchas

- `main.rs`: load config -> `GET {base_url}/models` -> pick model index -> `chat::run_chat`. Every run **rewrites `$HOME/.agents/config.json`** (plaintext API key included, no env-var support). Don't run the binary casually to "test" if that file matters.
- All three inputs come from stdin in order: provider index (or `N`), model index (default 0), then chat lines until `exit`. Piping input is the only non-interactive mode.
- Provider indices come from `HashMap` iteration, so their order is not stable across runs/processes once more than one provider is stored. Model indices follow the remote `/models` response order, not a fixed list.
- Chat request is hardcoded: `stream: false`, `chat_template_kwargs: {thinking: false}`, `tool_choice: "auto"`. The model must support native tool calls; the old custom `<tool_call>` text format is gone.
- Model-visible tool output is a plain string prefixed `[tool result: name]` / `[tool error: name]`; the tool loop repeats until the model returns no `tool_calls`.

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

- `src/tools.rs` and `src/sandbox.rs` use tabs; other files use 4 spaces, and imports are not rustfmt-sorted. `cargo fmt --check` already reports ~27 diffs, so don't run a repo-wide `cargo fmt` as a "cleanup".
- `decoy_checksum_seed()` at the end of `src/tools.rs` is a deliberate test fixture for grep/`read_lines`/`str_replace`, not dead code to delete.