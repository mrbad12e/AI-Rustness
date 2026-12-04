# AGENTS.md

Single-binary Rust workspace that talks to an OpenAI-compatible chat API with **native tool calling** (`tools` + `tool_choice: "auto"`), executes the model's tool calls locally, and feeds results back. The binary owns the CLI/REPL; `tools`, `store`, `context`, `chat`, `commands`, `mentions`, `tui`, `tui-markdown`, `chat-protocol`, and `shells` are library crates.

## Commands

```bash
cargo build                  # compile check (whole workspace)
cargo test                   # 371 offline tests across all crates
cargo test -p store          # one crate only
cargo run                    # new session: last-used model from ~/.agents/active.json
MY_RUST_HARNESS_DB=/tmp/opencode/h.db ./target/debug/my-rust-harness --prompt "explain @src/main.rs"
MY_RUST_HARNESS_DB=/tmp/opencode/h.db ./target/debug/my-rust-harness --tui
printf '0\n0\n<prompt>\n/quit\n' | MY_RUST_HARNESS_DB=/tmp/opencode/h.db ./target/debug/my-rust-harness --choose
```

- `cargo test` needs no network or API key. `default-members` includes every crate, so plain `cargo test` runs the whole suite. `cargo run` still resolves to the root binary. There is still no lint/CI/formatter config.
- Note: existing commands keep their space-separated form (`/agents add x`); `/skill` was fixed to a colon-delimited name so a name can never be confused with a trailing `edit`/`remove`.
- Unit tests live outside the source files: `crates/chat/test/chat.rs`, `crates/store/test/store.rs`, `crates/context/test/context.rs`, `crates/permissions/test/permissions.rs`, `crates/commands/test/commands.rs`, `crates/agents/test/agents.rs`, `crates/mentions/test/mentions.rs`, `crates/todo/test/todos.rs`, `crates/tui/test/tui.rs`, `crates/tui-markdown/test/markdown.rs`, `crates/shells/test/shells.rs`, `crates/tools/test/tools.rs`, and the root package's `test/active.rs` / `test/mention_adapter.rs` / `test/models.rs`. Each is wired with `#[cfg(test)] #[path = "../test/<name>.rs"] mod tests;`, which keeps access to private items while shortening the source files.
- Always set `MY_RUST_HARNESS_DB` for scripted runs: the default DB is the real `$HOME/.agents/harness.db` and sessions are written immediately.
- The workspace builds without warnings; don't reintroduce the old unused `toml` dep.

## Workspace layout

- Root package `my-rust-harness`: `src/main.rs` (CLI/session setup), `src/repl.rs` (prompt loop + one-shot `run_once`), `src/chat_tui.rs` (full-screen chat loop), `src/mentions.rs` (adapter that supplies `mentions` with the installed agents and seeds the `@` palette), `src/config.rs`, `src/models.rs` (model list + context-window metadata), `src/prompt.rs`.
- `crates/chat-protocol`: dependency-light wire types (`ChatMessage`, `ToolCall`, `SessionOptions`, `ThinkingKwargs`) and the `ChatObserver` trait. It has no HTTP, async runtime, storage, or tool dependencies, so `commands` and the UI can share these types without compiling the chat client.
- `crates/context`: context-window management. It estimates transcript size, splits history at a whole user turn (never orphaning a tool result), renders the summarization prompt, and folds older messages into a summary in bounded chunks. `summary_input` builds the single `input` string the Responses API takes (system instructions + optional previous summary + transcript), paired with `SUMMARY_MAX_OUTPUT_TOKENS` (131072) for `max_output_tokens`; `summary_request` still builds the equivalent two-message chat-completions form. `ContextUsage` turns tokens into the TUI's `12.3k/128k 10%` label and a Normal/Warning/Critical level (80% / 95% thresholds) against the session's provider-detected window, falling back to `DEFAULT_CONTEXT_WINDOW` (512k) when metadata is missing. `ContextAlert` remembers the last level so a crossing is acted on once and re-arms after usage drops back to normal. It takes a caller-supplied summarization callback and depends only on `chat-protocol`, so it stays free of HTTP and storage; `/compact` is executed by the binary because it needs the chat client.
- `crates/permissions`: dependency-light permission policy for model actions. `Action` carries an `ActionKind` (read, write, command, network, tool) and a target; `Rule` pairs a kind with a glob and an `Allow`/`Deny`/`Ask` decision, serialized as the historical `{"kind","pattern","allow": true|false|"ask"}`. `Policy` evaluates rules first-match-wins with a deny-by-default fallback, except the tool axis: a policy that never mentions a tool allows it, so an agent written before the axis keeps every tool (the default session closes that hole with `ask_tool("*")`). The glob matcher is iterative and supports `*` (within one path segment), `**` (across segments), and `**/` (zero or more directories), so long commands and URLs cannot overflow the stack or backtrack exponentially. It has no HTTP, storage, async, or UI dependencies. `Policy::allows_bash` splits a shell command into programs and evaluates command-level rules against the whole line and program-level rules against each program (deny beats ask beats allow), so `deny_command("sed")` catches `cd x && sed -i ...`, `sh -c 'sed ...'`, and `xargs sed`, while `allow_command("cargo test")` still matches the whole line. `Approver::poll` resolves `ask` verdicts without blocking a UI loop: `DenyApprover` for `--prompt` and schedules (fail closed), stdin `y`/`a`/`n` in the REPL, and the TUI permission modal. `Approval::Session` inserts an allow rule at the **front** of the session's rules (first-match-wins) and persists it, so it survives for that session but not others; because a shell ask is per program, `ApprovalRequest::grant_summary()` reports exactly which actions `a` will persist, and both the REPL and the TUI permission panel show it. The turn waits `APPROVAL_TIMEOUT` (300 s) for an answer, then warns and fails closed instead of polling forever. `default_session_rules()` is the builder profile installed on every new interactive session (startup, `/new`, and the TUI's `/new`): read anything inside the launch directory (leading `deny_read("/**")` / `..` rules keep escapes out), write targets allowed but `ask_tool` gates `str_replace`/`write_file`, shell replacements (`sed`, `cat`, `grep`, `find`, `ls`, ...) denied while `cargo`/`git`/`python3` run, `todo_*` and knowledge tools allowed, and network denied. `chat::run_turn` enforces it: a session with stored rules (the default set, an activated agent's rules, or a schedule's rule set) checks every tool call against them, while a session with **no** rules stays unrestricted — so anything that means to restrict a run must put rules on the session, not merely store them. `AccessGrant` is the sandbox counterpart of a `Rule`: a directory plus a `write` flag, with `covers()` deciding whether an existing grant already satisfies a `request_access` call (same directory or a parent, and at least as much access). It has no storage of its own; `store` owns the session-scoped list.
- `crates/tui-markdown`: `pulldown-cmark`-based Markdown-to-blocks parser. Assistant messages become width-independent blocks (headings, emphasis, lists, quotes, code, tables); the renderer wraps them at draw time.
- `crates/tui`: crossterm-based UI layer only: `App` state/input editing, width-aware transcript rendering split across `render/` (`transcript`, `table`, `wrap`, `panel`, `picker`, `shells`, `commands`, `mentions`, `agent_form`, `input`), terminal raw-mode/alternate-screen/mouse-capture guard, and a background `EventReader`. It knows nothing about chat, HTTP, or SQLite; the binary translates `ChatObserver` callbacks into `tui::Update`s. It depends on `agents`/`permissions` only to model the `/agents add` form (its steps, default permission rules, and the finished `Agent`), and on `mentions` for the `@` palette's query/ranking types. Wrapping is word-aware and uses `unicode-width`, so resizing reflows instead of keeping stale character breaks. It owns a `Shells` registry and parses tool-call arguments with `serde_json` — but only **once**, when the `Update` arrives (`app::tool_view`), never per frame.
  - **Frame cost is a real constraint, and repainting is the expensive part, not the tools.** Every repaint relaid out the entire transcript even though only ~43 rows are visible, and it re-parsed each tool call's argument JSON on the way. On a 900-row session that measured ~34 ms/frame in a debug build, before any mouse traffic — tools themselves are cheap (`bash` through bwrap ~17 ms, `write_file` 0.03 ms, `append_message` of a 40k result 0.6 ms). Two rules keep it fast:
    - Each entry memoizes its wrapped lines in `Entry::layout` (`EntryLayout`), keyed by width and the tool-output toggle, filled by `cached_wrapped_lines` (the `&mut` path `render::draw` uses; `wrapped_lines` stays the pure `&[Entry]` version for tests). Anything that changes an entry's text or collapse state must call `Entry::invalidate_layout()` — a stale cache silently shows old text, so `cached_layout_matches_uncached_rendering` pins both paths against each other. Measured: 600 entries went from ~80 ms/frame to ~1.5 ms in debug once warm; the first frame after a resume still pays full price, and the cache is ~1.8 KiB per entry, so it is bounded by `MAX_ENTRIES`.
    - `ToolView`/`TypedView` hold what the compact renderer needs (path, line/byte counts, capped preview lines, a `Command` whose body is already cut to `DIFF_LINES`). Tools without a compact view fall back to `name(args)` with the arguments clipped to 240 chars *before* formatting: rebuilding and clipping a 20 KiB blob every frame cost 210 ms/frame for 40 such rows.
  - Mouse capture deliberately does **not** use crossterm's `EnableMouseCapture`, which also turns on `?1003h` any-motion tracking: `mouse_capture_sequence` writes `?1000h ?1002h ?1006h` itself. The TUI has no use for pointer motion (click-to-collapse and the wheel need buttons), and because the loops repaint on any event, every motion event used to trigger a full relayout. `App::event_changes_screen` is the second half of that guard and the loops must use it instead of treating every event as a change: `Moved` and key *releases* never repaint, and mouse events are moot once Ctrl-G has released capture.
- `crates/mentions`: dependency-light `@`-mention handling. Owns the tokenizer (`parse_mentions`, `mention_at` for the cursor's token), the block formats (`@file` → `<file>`, `@dir` → `<directory>`, `@agent` → `<agent>` with the persona's system prompt and description), the palette ranking (`suggest`/`score`), and a bounded project walk (`walk`/`collect_entries`) that skips `.git`, `target`, and `node_modules`. It depends only on `agents` (for `AgentInfo::from_agent`), so `tui` and the binary share it without pulling in HTTP or storage; agent lookup is injected as a `&[AgentInfo]`, which keeps expansion testable without a home directory. The binary's `src/mentions.rs` is the thin adapter that loads the real agents and seeds the palette.
- `crates/shells`: background shells for the TUI. `start` runs `bash -c <command>` with stdin closed and a bounded stdout/stderr tail (`OUTPUT_LINES`), `poll` reaps exits with `try_wait`, and `kill` sends `SIGKILL`. Reader threads, not an async runtime. Dropping the registry kills whatever still runs, so builds do not outlive the TUI.
- `crates/tools`: `ToolSpec` schemas, `execute_tool` dispatch, file/search implementations, and the `sandbox` module. `str_replace` requires exactly one exact match unless `replace_all` is set, rejects an empty `old_str`, and rejects a snippet that starts or ends inside a word or number (`let answer = 4` inside `let answer = 42;`), because that would silently rewrite only part of it. Its result reports the edited line number plus the changed lines; a miss explains itself (occurrence line numbers, a whitespace-only match, CRLF line endings, or the first lines that matched before the snippet diverged) instead of only counting. Every tool result is clipped to 40k characters (32k head + 8k tail, with a truncation marker) before the model sees it, so one large command output cannot fill the context window. `request_access` asks the user for a directory outside the sandbox's writable roots and, when approved, installs an `AccessGrant` in the process-wide `sandbox` registry (read-only or read-write); `chat::run_turn` resets that registry from the session row at the start of every turn, so grants never leak between sessions or turns.
- `crates/store`: SQLite persistence split into `connection.rs` (handle/pragmas), `sessions.rs` (session rows + lookup), `messages.rs` (message rows, rewind points/truncation, repair), `recall.rs` (transcript FTS), `notes.rs`, `memory.rs` (**file-backed** `MemoryStore` + `MemoryFile` + the prompt renderer; no SQLite for memory), `dream.rs` (the curation pass), `schedule.rs`, and `migrate.rs` (schema versions); `lib.rs` only declares modules and re-exports the API. No HTTP or chat-wire knowledge.
- `crates/chat`: HTTP transport, history conversion, and the `run_turn` native tool-calling loop, split into `wire`, `stream`, `history`, `observer`, `complete`, `responses`, and `turn` modules. `responses` is the non-streaming, tool-less one-shot request `/compact` uses: `POST {base_url}/responses` with a `{model, input, max_output_tokens}` body (the OpenAI-compatible Responses API, e.g. `https://{WorkspaceId}.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1/responses`), whose `output[].content[].text` reply is read back (with `output_text`/chat-completions fallbacks). `complete` is the chat-completions equivalent, still used by the TUI's agent-system-prompt generation; `history_from_session` re-inserts a session's compaction summary on resume. `run_turn` maps each tool call to a `permissions::Action` (`action_for_tool`) and checks it against the session's rules before executing; a denied call is persisted as a normal `[tool error: …]` result so the model can react. `policy_for_session` rebuilds the policy for every call from the session's directory grants followed by its stored rules, so a grant approved mid-turn is usable by the very next `bash`/`write_file` call, and `run_turn` resets `tools::sandbox`'s grant registry from `session.sandbox_grants` at the start of each turn. `request_access` is decided by the user rather than the path policy: the tool axis can deny it, but otherwise it becomes an `ask` even in an unrestricted session, and an already-covered path skips the prompt. The observer reports streamed `thinking_delta`/`assistant_delta` fragments plus `thinking_end`/`assistant_end`, and emits `tool_call` before executing each tool. Tools run in `tokio::task::spawn_blocking` so the UI can repaint the request while a slow command runs. SSE streaming falls back to JSON when a provider ignores `stream: true`. No prompts or slash-command parsing.
- `crates/commands`: slash-command parsing/handling, the `COMMANDS` spec list (name, arguments, description) shared with the TUI palette, generated `help_text()`, and history rendering. It depends on `chat-protocol` (message/options types), `store` (persisting `/stream`), and `agents` (agent store plus its name validation, reused for skill names), but owns no HTTP or prompt input. `handle` returns `Handled::Compact` for `/compact`, `Handled::AgentAdd`/`AgentEdit` for the interactive agent prompts, and `Handled::Provider`/`Handled::Models` for the provider/model commands, so the binary can run the model request, read stdin, or call the provider's `/models` endpoint. The `/skill` family is parsed here into `SkillSubcommand` and rendered by `skill_report`, which returns a `SkillReport` (`Info`/`Error`/`Edit`/`Remove`) instead of printing, so the REPL and the TUI present it their own way; `edit`/`remove` are returned to the caller because they need the terminal or a confirmation prompt.
- `crates/agents`: dependency-light agent management. Defines the `Agent` struct (name, system prompt, optional model/provider, description, permission rules, timestamps) and `AgentStore`, which persists agents as individual JSON files under `~/.agents/agents/`. `permissions` is `#[serde(default)]`, so agent files written before the field existed still load (empty = no restrictions). Names are validated to prevent path traversal (ASCII letters, digits, `-`, `_` only, max 64 chars). No HTTP, storage, async, or UI dependencies.
- `crates/todo`: dependency-light TODO list feature. Defines `Todo`, `TodoId`, `NewTodo`, `TodoFilter`, `TodoStats`, and the `TodoStore` trait, plus a default `MemoryTodoStore` implementation. No HTTP, storage, async, or UI dependencies; intended so the binary, TUI, and commands can share the same TODO types. The model's `todo_add`/`todo_list`/`todo_toggle`/`todo_rename`/`todo_remove` tools use one process-wide `MemoryTodoStore` (`OnceLock` in `crates/tools`), so a list lasts for the process and is not persisted; `todo_toggle`/`todo_rename`/`todo_remove` accept a full UUID or any unique prefix of either the full UUID or the 16-char handle that `todo_list` prints (an empty id is rejected, and an ambiguous prefix names its candidates). `TodoId::short()` slices the *trailing* hex digits rather than the leading ones, because UUIDv7 leads with a millisecond timestamp: slicing the front gave every item added in the same millisecond an identical handle and made the whole batch unaddressable. `todo_list` reports the filter it applied alongside whole-list totals, so a filtered view cannot be mistaken for the whole list. Persistence across restarts can be added later by implementing `TodoStore` against `crates/store`.
  - `TodoApi` (`src/api.rs`, obtained from `todo::todo_api()`) is the single shared handle: the tools execute through it and the UI observes through it, so the two can never see different lists. It exposes `TodoSnapshot`/`TodoItem` (id as the short handle, title, `completed`, plus counts) with `to_json`, and `resolve`, which owns the full-UUID/prefix rules described above. Mutations emit a snapshot to an optional listener **synchronously, inside the mutation**, and only on success, so a failed call cannot leave the UI showing a change that did not happen; the callback must not mutate the list or it deadlocks.
  - The TUI observation path is: tool mutation → `TodoApi` listener → `todo::TodoSnapshot::to_json` → `Update::Todos(Todos)` on the chat TUI's update channel → `App::set_todos`. `tui::Todos::from_json` parses the snapshot and returns `None` for anything malformed, so a version skew leaves the panel stale rather than drawing a fake empty list. The payload crosses as a string to keep `tui` free of `todo` and `serde` model types; `crates/tui` does not depend on `crates/todo`.

### New commands

- `/review [path]`: reviews code at `path` (or the current directory). Reads the target files with the same `@path` attachment machinery, then sends them to the model with a code-review prompt that asks for severity-graded findings and fixes. Implemented as `Handled::Review(Option<String>)` in `commands`; the binary/TUI runs the actual model turn via `run_once`/`run_once_with`.
- `/init`: creates `AGENTS.md` in the current working directory with a template for coding agents (it refuses to overwrite an existing file). Implemented as `Handled::Init` in `commands`; the binary/TUI writes the file and reports its path.
- Splitting these crates keeps `reqwest`/`tokio` out of `commands`, `tools`, `store`, and `context`, keeps `crossterm` out of everything but `tui`, and lets parser or command tests rebuild without the chat client or renderer. `tui` itself has no async runtime dependency: the binary polls its channels from the tokio loop.

## Runtime flow and gotchas

- `main.rs`: parse args -> open the SQLite store -> `--list`/`--rename`/`--delete`/`--resume` actions, otherwise resolve provider/model -> create session -> `repl::run_chat` (or `repl::run_once` for `--prompt`). A new session resolves in this order: `--provider` (provider only), then `~/.agents/active.json`, then the interactive menus. Only adding a provider rewrites `$HOME/.agents/config.json` (plaintext API key, no env-var support). `/models` is requested for the interactive model menu, and best-effort (5s timeout, failures ignored) for a saved model so its context window can be recorded. The request retries connection errors, per-attempt timeouts, `429`, and `5xx` up to three attempts with 250/500ms backoff (each attempt bounded to 5s); other errors fail immediately.
- `--prompt <TEXT>` sends exactly one user turn and exits without reading stdin; it works for a new session and with `--resume`, and the turn is persisted normally. It is rejected with `--list`/`--rename`/`--delete`, and empty text is rejected.
- New sessions start with `chat::system_prompt()`, which tells the model to read the repository's `AGENTS.md` first, to prefer the built-in tools (`read_file`, `read_lines`, `list_dir`, `find_files`, `grep`, `str_replace`, `write_file`) over `bash` for file work, reserving `bash`/`execute` for builds, tests, git, and pipelines, and to avoid over-thinking (write the code first when the fix looks obvious, refine afterwards). It also states that each `bash` call is a **fresh shell**: a `cd`, exported variable, or modified `PATH` disappears with that call and the file tools never observe it, so paths should be repo-root-relative (`crates/todo/src/lib.rs`) for both the tools and `cargo`. The prompt is stored in the session row at creation, so resumed sessions keep the prompt they started with; activating an agent replaces it.
  - Because the model could not see its own location, the live directory is now appended to the system message at history-build time by `chat::with_launch_dir`, after a `<!-- harness:launch-dir -->` marker. It is deliberately **not** stored: `Store::create_session` keeps the bare `chat::system_prompt()` at `seq = 0`, and both `initial_history` and `history_from_session` append the note to whatever prompt the history ended up with. That makes re-application idempotent (it strips an earlier note first) and makes a `--resume` from a different directory report the directory the tools actually resolve against, instead of the one recorded in `sessions.cwd` at creation — which is why `crates/chat` takes the directory as an explicit argument instead of calling `std::env::current_dir()`, keeping the crate free of ambient state and the behaviour testable. Call sites pass `chat::launch_dir()`.
  - Audit of the four most recent real sessions (`~/.agents/harness.db`, Dec 2026) found that 295 of 366 `bash` calls started with `cd <dir> && …` and 317 of them contained a read-only command (`cat`/`sed -n`/`head`/`tail`/`grep`/`ls`/`find`/`wc`/`file`) that a built-in could have served: ~1340 lines of shell output went through the context instead of ~430 lines of file output. The model was not ignoring the prompt so much as routing around the missing CWD: the launch directory is stored in `sessions.cwd` but was never told to the model, so it had no way to name a file outside `.` and reached for `cd`. Two further mitigations sit where the model is guaranteed to read them — the `bash` tool description says the shell is fresh per call, and `read_lines` advertises itself as the replacement for `sed -n`/`head`/`tail`. Wording alone is not a guarantee: if the shell leak returns, the next step is mechanical (reject or hint on shell read commands inside `bash`) rather than more prompt text.
- `--tui` swaps the line REPL for the crossterm front end. It works for new and resumed sessions, can be combined with `--thinking`/`--stream`/`--provider`/`--choose`, and is rejected with `--prompt` and the management actions (`--list`/`--rename`/`--delete`). The TUI owns the alternate screen, so the chat turn runs concurrently with key handling and reports output through `chat::ChatObserver` instead of printing to stdout. Enter sends, while Shift+Enter inserts a newline (Alt+Enter is the fallback on terminals that do not implement the kitty keyboard protocol; `Terminal::enter` pushes `DISAMBIGUATE_ESCAPE_CODES` so modified Enter is reported). The input wraps across as many bottom rows as needed, scrolls to keep the cursor visible, and never pushes the status line off screen; bracketed paste preserves newlines. `/compact`, `/rewind`, `/stream`, `/mouse`, `/history`, `/sessions`, `/init`, `/review`, `/provider`, `/models`, `/help`, and `/quit` work there; Ctrl-T toggles thinking, Ctrl-K (also F4/Ctrl-`) collapses or restores the docked TODO pane, Ctrl-G releases mouse capture for native text selection (and restores it), and Ctrl-C quits. Ctrl-G is also every editor's cancel/go-to-line key, so `/mouse [on|off]` is the discoverable path: both drive the one `apply_mouse_capture` helper, which keeps `App::mouse_capture`, the terminal's reporting modes, and the confirmation message in step. `/init` creates `AGENTS.md` in the current directory. `/review [path]` reviews code at `path` (or `.`). Thinking is on by default, so Ctrl-T is the only way to turn it off inside the TUI. The status line shows an estimated context gauge against the session's detected window (`ctx 12.3k/128k 10%`), colored yellow at 80% and red at 95%. Crossing either threshold appends a warning and automatically runs a compaction (`run_ui_compact`) once per crossing; a failed or useless compaction is not retried at the same level, and dropping back to normal re-arms it. When the transcript has no older user turn to split at (for example a single-turn session whose one tool result filled the window), it warns that the context cannot be compacted and suggests `/new` or `/rewind` instead of running a pointless compaction. Usage is recomputed after startup, each turn, a compaction, and a session switch, so a resumed session over 80% compacts as soon as the TUI opens. Assistant output is rendered as Markdown with compact gutters (user `▌ `, assistant none, tool requests `→ `, tool/thinking output `│ `) rather than `You:`/`Assistant:` labels. Tool requests are shown before their results, and streamed text is appended to one entry per block (deltas are coalesced per frame so Markdown is not reparsed per token). Successful tool output is stored and replayed to the model but drawn only after Ctrl-O expands it (the status line shows `tools:hidden` until then); tool errors always appear. When an `ask` rule fires, a centered Permission panel takes the keyboard (`y` allow once, `a` allow for this session, `n`/Esc deny) and the turn polls for the answer without freezing the UI. Tool requests hide their JSON per tool: `str_replace` is drawn as `→ str_replace <path>` plus red `-` and green `+` lines (capped at 8 per side); `write_file` as `→ write_file <path>` plus a `+N lines, M bytes` note; `bash`/`execute` as one command line plus a `… N lines, M chars` note when longer. Ctrl-O also expands capped previews of `write_file` content and `bash` bodies.
- TUI scrollback: ↑/↓ one line, PgUp/PgDn ten, Shift-↑/↓ five, Ctrl-Home top, Ctrl-End bottom, and the mouse wheel three lines. Mouse capture is enabled for the click-to-collapse feature, so wheel events are handled in `App::handle_mouse` rather than by the terminal; Ctrl-G or `/mouse off` toggles it off so drag-select/copy belongs to the terminal again (the status line shows `mouse:off` while released, and a one-time info line explains how to restore it — `Shift`+drag bypasses capture without toggling, including inside tmux, where the harness's requests are proxied). The hint leads the status line while capture is on or off, because as a trailing hint it was the first thing clipped on narrow terminals and the feature looked unreachable. When scrolled away from the bottom, new output increases the offset by the same number of rendered lines so the visible region stays anchored; a pure resize reflows without that adjustment. The renderer stores only the currently visible row-to-entry map, so a click on a scrolled transcript toggles the entry actually under the cursor. Ctrl-S (or `/sessions`) opens a session picker; ↑/↓ select, Enter switches (loading that session's stored options/history and provider key), Esc closes. The picker and switch are rejected while a turn is busy. Typing `/` opens an inline command palette attached above the input (it occupies composer rows instead of floating over the transcript); the query is matched as a case-insensitive subsequence with exact/prefix matches ranked first, each row shows the command's argument hint (for example `/stream [on|off]`), ↑/↓ move, Tab completes, Enter runs the highlighted command immediately (so selecting `/sessions` needs one Enter), and Esc dismisses the palette until the input changes. A command whose hint requires an argument (`<name>`) is completed with a trailing space instead of being run, while optional-argument commands (`[on|off]`) still run. The palette is fed from `commands::COMMANDS`, so adding a spec makes it discoverable. The `@` palette shares that widget (see the mentions bullet below); the two never open together because a mention is suppressed when the input starts with `/`. `/rewind` opens a chronological picker of every stored user turn (including turns hidden by a compaction, newest selected); Enter deletes that turn and everything after it from the database, drops an invalidated compaction summary, recomputes the title, and rebuilds the transcript. The old screen is wiped with `App::reset` and reseeded from the reloaded history, so deleted messages never remain on screen.
- TUI background shells: Ctrl-B with a non-empty input starts that line in the background (it is not sent to the model) and opens the shells panel; with an empty input it toggles the panel. In the panel ↑/↓ move, Ctrl-D kills the selected shell, Esc/Ctrl-B close it. The panel shows id, state, command, and the latest output line; the status line shows `tools:shown|hidden` and the running count. User shells run unsandboxed in the launch CWD, unlike the model's `bash` tool.
- TUI TODO pane: the model's `todo_*` list is a read-only pane docked to the **right** of the transcript whenever a list exists (`TodosPane::Auto`), so it is ambient rather than something to summon. Ctrl-K (also F4 and Ctrl-`) collapses it for the session and restores it; an empty list re-arms `Auto` and Ctrl-K explains that the model adds items with `todo_add` instead of silently doing nothing (the old no-op was indistinguishable from a dead key). The pane is **not** an overlay, so transcript clicks, Esc-to-interrupt, and picker/shells/agent-form behaviour are unaffected, and `reset` re-arms `Auto`. The split is a step function of terminal width (`width/3` clamped to 24–40, transcript never below 40 columns), skipped entirely below 72 columns; `render::draw_spans_at` writes at a column without clearing so the pane and transcript coexist, and `EntryLayout` is keyed by the narrowed width (it misses once, then stays warm). Each row is `☐ <short id>  <title>`; the short ids are the handles `todo_toggle`/`todo_rename`/`todo_remove` accept. The progress bar shrinks to the pane width so the count is never clipped. The status line carries the `todos 2/4` gauge (green when complete) at the **front**, before the mode flags, because the flags alone are ~36 columns and used to push the gauge off narrow terminals. A malformed snapshot leaves the previous list (`Todos::from_json` returns `None`), and a zero-total snapshot draws nothing rather than a bare title over a blank progress row.
- `@` mentions are expanded by `repl::run_once` (via the `mentions` crate) before the user message is sent and persisted, so resume replays the exact attached content instead of re-reading files. The turn path **must** use `mentions::expand_with_installed_agents` (the adapter's agent-aware wrapper), never the bare `mentions::expand_mentions`: the latter passes an empty agent list, so `@explorer` resolves as a *file only* and warns `no file, directory, or agent at 'explorer'` while attaching nothing — even though the agent exists and the TUI palette just offered it. `expand_mentions` still exists in the crate for callers with no agent directory; `repl::run_once_with` and the `/review` path both go through the adapter, and the TUI shares `run_once_with`. `@file` appends `<file path="…">…</file>`; `@dir` appends a sorted `<directory path="…">` listing; `@agent` appends `<agent name="…" description="…">` with the persona's system prompt, so the model can adopt that role for the turn. An agent is resolved before a path (`@reviewer` wins), because agent names cannot contain `/` or `.`; a same-named file stays reachable as `@./reviewer` and a warning says so. A mention must start the input or follow whitespace/`([{<`, so `dev@example.com` is untouched; `@"path with spaces"` works, and trailing sentence punctuation is ignored when resolving. Attachments are capped at 256 KiB per file (and per agent prompt) and 1 MiB per message, binary files are skipped, and problems print a `warning:` without dropping the raw token. Add future kinds in `mentions::expand` without changing the tokenizer.
- The TUI offers an `@` palette: typing `@` anywhere in a message opens the same composer widget as the slash-command palette, seeded at startup (and after a session switch) with every installed agent plus a bounded walk of the project (`mentions::palette_entries`). The query is only the cursor's token, so prose before it is untouched. ↑/↓ move, Tab or Enter inserts the highlighted target in place, and Esc dismisses until the input changes; a target containing a space is inserted quoted. A second Enter, with the palette closed, sends the message. `@` and `/` never fight: the mention palette is suppressed when the input starts with `/`. The palette is seeded once, like the skill list, so a file created mid-session needs a restart to be suggested (it still attaches if typed).
- `~/.agents/active.json` stores the last-used model as `{"provider", "base_url", "model"}` (pretty JSON, trailing newline). It is written after every new session and on resume, and read only for new sessions. Missing/malformed files or a provider that disappeared from `config.json` fall back to the menus; `--choose` forces the menus anyway.
- `--resume <id|prefix|latest>` skips the provider/model menus and the `/models` request, uses the session row's stored provider/base_url/model, re-reads the API key by stored provider name, and replays the stored transcript. It warns if the current directory differs from the session's stored `cwd`. `--provider`/`--choose` are rejected with `--resume`; `--prompt` is allowed.
- `--thinking` / `--no-thinking` and `--stream` / `--no-stream` set extended thinking and response streaming for a new session (both default on), or override them when resuming (the overrides are persisted in `options_json`). Inside chat, Ctrl-T toggles thinking (there is no `/thinking`) and `/stream [on|off]` toggles streaming; `/compact` summarizes older turns and frees the context window; `/history` reprints recent turns; `/skill` loads an installed skill; `/agents` manages assistant personas; `/provider` lists saved providers, can add one (name, base URL, API key), fetches the selected provider's models, and starts a new session with the chosen model; `/models` lists the current session provider's models (both bound the whole `/models` request sequence to 10 seconds and retry transient failures); `/help` lists commands. Only `/quit` quits.

### `/agents`

Manages assistant personas (agents). Agents are stored as JSON files under `~/.agents/agents/<name>.json`, one file per agent.

```
/agents                    # list all agents
/agents <name>             # activate an agent (applies its system prompt to this session)
/agents add <name>         # create a new agent (prompts for system prompt, model, provider, description; in the TUI also collects AI-generated system prompt, model/provider, and permissions)
/agents remove <name>      # delete an agent
/agents show <name>        # print an agent's full definition
/agents edit <name>        # edit an existing agent's fields
```

An agent carries a `system_prompt` (applied to the session when activated), an optional preferred `model` and `provider` (activating an agent with different model/provider creates a new session), and a `description`. Agent names must be ASCII letters, digits, `-`, or `_` (max 64 chars). An agent can also be mentioned from a prompt with `@<name>`, which attaches its definition to that single turn without activating it or changing the session.

Activation updates the session's system prompt in both memory and the database, including the stored `seq = 0` system message so a resume keeps it, and replaces the leading system message in the current transcript. It also copies the agent's permission rules into the session row (`update_permissions`), and `chat::run_turn` enforces them; an agent with no rules leaves the session unrestricted. `/new` starts a fresh, agent-less session with `permissions::default_session_rules()` (the builder profile: project reads, asks before writes, shell replacements denied), not an empty, unrestricted list. If the agent specifies a different model or provider, a new session is created with the agent prompt, model/provider, and rules; a provider switch re-reads that provider's base URL and API key from `config.json`. The TUI supports list/show/activate/create; `remove` and `edit` are REPL-only (the TUI reports that a form is not available). `/agents add <name>` opens a dedicated full-screen form: name → description → preferred model → preferred provider → AI-generated system prompt → review → permissions → save. The chat transcript, status line, and input are hidden while it is open, so each step reads as its own screen with a field cursor instead of sharing the chat input. The AI generates the system prompt from the name + description in a background task (the TUI stays responsive), the prompt can be edited by going back from Review, and `A` at the permissions step toggles allow-all (stored as no rules). The description and system-prompt fields accept Shift+Enter newlines; Review wraps both fields across multiple rows, and the box is capped above the bottom help row so a long prompt cannot draw off screen. Permissions default to a small allowlist (read `src/**`, `*.md`, `*.toml`; write `src/**`; run `cargo test`/`cargo build`) and each rule can be toggled between allow/deny before saving. Saves use the same duplicate-name rule as the REPL: `/agents add` refuses an existing name rather than overwriting it.
- Chat request uses the stored session options: `stream`, `chat_template_kwargs: {thinking}`, and `tool_choice` (`auto`). Streamed responses are read as SSE (`data:` lines); if a provider ignores `stream: true` and returns JSON, the body is parsed as a normal response. With thinking on, the provider's `reasoning_content` is forwarded to the observer as it streams (`PrintObserver` prints `[thinking]…[/thinking]`), stored, and never replayed to the API. Tool requests are reported through `tool_call` before `execute_tool` runs.
- On resume the last 20 non-system messages are printed before the prompt (`/history` reprints them); tool calls show as `Assistant -> name(args)` in the CLI and `→ name(args)` in the TUI, with truncated result lines. The model still receives the full transcript.
- Interactive inputs come from stdin in order: provider index (or `N`; skipped when `active.json`/`--provider` decides), model index (default 0; skipped when `active.json` decides), then chat lines until `/quit`. Piping input is the only non-interactive mode besides `--prompt`, which never reads stdin. End of input ends the repl like `/quit` (`prompt_or_eof`): before that fix, a closed stdin looked like an endless stream of blank prompts, and a scripted run whose `/quit` line was consumed by a permission answer spun printing `You:` forever. Keep that in mind when piping: every permission prompt (including `request_access`) consumes one line from the same stream.
- Provider indices come from `HashMap` iteration, so their order is not stable across runs/processes once more than one provider is stored. Model indices follow the remote `/models` response order, not a fixed list.
- The model must support native tool calls; the old custom `<tool_call>` text format is gone.
- Model-visible tool output is a plain string prefixed `[tool result: name]` / `[tool error: name]`; the tool loop repeats until the model returns no `tool_calls`.

### `/provider` and `/models`

- `/provider` lists the providers saved in `~/.agents/config.json` (sorted by name for stable indices), lets the user pick one or press `N` to add a provider (name, base URL, API key), fetches that provider's `/models`, and asks for a model index. Because the session row owns its provider/model, applying the choice creates a new session that keeps the current system prompt, options, and permission rules, updates `~/.agents/active.json`, and resets the transcript (`seq` starts again at 1). A newly added provider is written before the model request, so it is available on the next run even if the request fails.
- `/models` only lists the current session provider's models (id plus detected context window); it never changes the session.
- `fetch_models` first reads the normal `/models` response. When the base URL ends in `/compatible-mode/v1` and a model has no advertised limit, it paginates `{root}/api/v1/models` and copies `model_info.context_window` (falling back to `max_input_tokens`) onto the matching entries. Enrichment is best-effort (4s budget, failures ignored), and `lookup_context_window` allows 10s for the combined sequence.
- Both commands belong to `commands` as parsing/`Handled` variants (`Handled::Provider`, `Handled::Models`); the binary performs the HTTP request because `commands` has no `reqwest` dependency. The request is bounded to 10 seconds by `models::fetch_models_timeout`, so a hung provider cannot freeze an interactive session. `fetch_models` retries connection errors, per-attempt timeouts, `429`, and `5xx` up to three attempts with 250/500ms backoff; other client errors and malformed responses fail immediately. The REPL prompts on stdin; the TUI reuses the normal chat input for each step (indices or `N`, the word `cancel` at any step, and `-` for an empty API key).

## Skills

Installed skills live in `~/.agents/skills/<name>/SKILL.md`. `/skill` loads one into the conversation; the canonical form is `/skill:<name>` (the old space-separated `/skill <name>` still parses).

```
/skill                     # list installed skills (same as /skill list)
/skill list                # name + description from each SKILL.md front matter
/skill:<name>              # read the skill's SKILL.md into the transcript
/skill:<name> edit         # open SKILL.md in $VISUAL / $EDITOR / vi
/skill:<name> remove       # delete the skill directory (asks for confirmation)
```

- The list is long and the names are long, so the name argument is matched loosely: an exact name wins, then a unique prefix, then a case-insensitive substring. Ambiguous input reports the candidates instead of guessing, and a miss points at `/skill list`.
- The TUI palette completes skill names: typing `/skill:` or `/skill ` switches the picker from commands to installed skills (filtered with the same fuzzy matcher), Tab inserts `/skill:<name>`, and Enter selects the highlighted one instead of submitting a partial name. Completing `/skill` with Tab leaves the palette open on the skill list. The palette is seeded at startup by `set_skill_entries`, so a skill installed mid-session needs a restart to appear.
- `edit` runs the editor as an external program: the TUI restores the terminal (`Terminal::run_external`) and pauses the background `EventReader` first, so the editor owns stdin and redraws cleanly on return. `remove` never deletes silently — the REPL asks on stdin and the TUI asks for a `y` in the normal input.
- Skill names are validated with `agents::validate_name` before touching the filesystem (`skill_path`), so `../etc` and similar cannot escape `~/.agents/skills`. The parsing/formatting lives in `commands` (`SkillSubcommand`, `skill_report`, `list_skills`, `match_skills`); the confirmation prompt and the editor process belong to the binary.

## Session persistence

- DB path precedence: `--db` > `MY_RUST_HARNESS_DB` > `$HOME/.agents/harness.db`. `rusqlite` is compiled with `bundled`, so no system SQLite is needed. Schema lives in `crates/store/src/migrations/001_init.sql`; persistence code is in `crates/store/src/` (`connection.rs`, `sessions.rs`, `messages.rs`, `migrate.rs`).
- **Curated memory is not in the database.** It is `<project>/.agents/memory/*.json` and `$HOME/.agents/memory/*.json`; see the knowledge section below for the format and the reasoning. The `memory`/`memory_fts` tables from migration `005` are left in place but unused: migrations are append-only, so an already-migrated database keeps dead tables rather than being edited, and no code reads them. Deleting rows there does nothing.
- One `messages` row per API message, appended immediately as it happens. Assistant `tool_calls` are stored as raw JSON and replayed unchanged; tool rows store the exact `[tool result/error: …]` string the model saw plus `tool_call_id`/`tool_name`/`is_error`. `reasoning_content` is persisted for display but never sent back.
- `create_session` atomically inserts the session and its `seq = 0` system message. Resume replays that stored prompt instead of regenerating it. `repl::run_chat` owns the `next_seq` counter; `chat::run_turn` increments it as each message is persisted.
- Rewinding deletes every row at or after the chosen user message's `seq`. If the target is at or before `compacted_until`, the summary is cleared and `compacted_until` is reset to `-1`; the title is recomputed from the first remaining user message.
- `sessions.context_window` stores the provider-reported window (`0` = unknown, so consumers fall back to 512k) from migration `003_context_window.sql`. It is written once at session creation, which keeps resume offline and the TUI gauge stable.
- `sessions.permissions` (migration `004_permissions.sql`) stores the JSON array of `permissions::Rule` copied from the activated agent. An empty array means no policy is stored, so tool calls stay unrestricted; this keeps sessions created before the migration (and sessions without an agent) working unchanged. `Store::update_permissions` writes it on activation, and `/new` installs `permissions::default_session_rules()`. An "allow for this session" answer prepends the grant to this list and persists it.
- `sessions.sandbox_grants` (migration `008_sandbox_grants.sql`) stores the JSON array of `permissions::AccessGrant` approved through `request_access`. It is per-session state, not a global setting: `chat::run_turn` loads it into the sandbox registry at the start of each turn. A one-turn `y` answer installs the grant in memory only; `a` also writes it with `Store::update_sandbox_grants`, so a resume keeps the directory — `bash` works there immediately, and `policy_for_session` prepends allow rules so the built-in file tools accept it too.
- `/compact` keeps the raw `messages` rows but writes `sessions.context_summary` and `sessions.compacted_until` (migration `002_compaction.sql`). `load_session` drops rows at or below that seq (except system rows) and `chat::history_from_session` re-inserts the summary, so a compacted session stays compacted across resumes.
- `options_json` stores `{thinking, stream, tool_choice}`. It is parsed with per-field serde defaults on load (`{}` falls back to thinking on / non-streaming / `auto`; malformed JSON uses `SessionOptions::default()`, which enables thinking and streaming), and `Store::update_options` persists Ctrl-T, `/stream`, and CLI overrides.
- A crash can leave assistant tool calls with missing results. `load_session` appends synthetic `interrupted before the tool result was saved` tool rows to keep the transcript API-valid; this repair is idempotent.
- Migrations are append-only: add `002_*.sql`, bump the version, never edit an applied file. A DB with a newer `user_version` is a hard error.
- `--list` prints 16-char ids: UUIDv7's first 8 hex chars only distinguish sessions ~65 seconds apart. Resume accepts any unique prefix and errors on ambiguity.
- Store tests use `open_in_memory()` plus temp dirs; `cargo test` is the fast regression suite. Don't point tests at the real DB.
- `Store::open` sets the busy timeout **before** switching to WAL and retries the switch while locked (`enable_wal`). WAL needs a brief exclusive lock and SQLite does not consistently consult the busy handler for the pragma, so without both, two connections opening a fresh database at once fail with "database is locked" — which became common once the knowledge tools open their own connection per call. `migrate` likewise runs each migration inside `BEGIN IMMEDIATE` and re-reads `user_version` under the lock, so two processes cannot both apply the same migration and die on a duplicate column.
- `crates/store` has no `serde` dependency (only `serde_json`), so its model types do not derive `Serialize`; the TUI payloads cross as opaque JSON strings instead.
- Adding a slash command: add a `CommandSpec` with its `arguments` hint to `COMMANDS` (this updates `/help` and the TUI palette), then add the `Command` enum variant, parse arm, and `handle` arm in `crates/commands/src/lib.rs`, making sure `is_command`/`is_exit` still gate the REPL correctly. A command that needs the model (like `/compact`) returns a `Handled` variant and is executed by the binary, since `commands` has no HTTP dependency. `/rewind` is handled in `chat_tui` because it needs the store and must rebuild the screen; the REPL's `handle` only prints a TUI hint.

## Cross-session knowledge: recall, notes, memory, dreaming, schedules

Four layers, differing only in curation level and — for memory only — in where it
is stored. Transcript, notes, and schedules are SQLite tables (migrations
`005`/`006`/`007`); **curated memory is a directory of JSON files, not a table**.
Code in `crates/store/src/{recall,notes,memory,dream,schedule}.rs`.
Everything searchable is full-text over a plain scan or FTS5, no vector database: at
this size BM25 (or a substring scan) beats ANN on quality and costs no model call,
no network, and no extra dependency
(`store::tests::fts5_is_available_in_the_bundled_sqlite` pins the build flag).

| Layer | Stored in | Written by | Read by | Cost |
| --- | --- | --- | --- | --- |
| episodic | `messages` (+ `messages_fts`) | every turn | `recall` tool | none until searched |
| notes | `notes` (+ `notes_fts`) | `note_add` tool | `note_search` | none until searched |
| memory | **`<project>/.agents/memory/*.json`, `$HOME/.agents/memory/*.json`** | `memory_add`, `/dream`, `/memory edit`, any editor | **system prompt, every session** | permanent |
| schedules | `schedules`/`schedule_runs` | `--schedule-add` | `--run-schedules` | when they fire |

- **memory is files, and that is the point.** The database is a build artifact of the
  conversations; memory is knowledge the user owns, so it lives where the user can
  read it, edit it, review it in a diff, and commit it next to the code it describes.
  `scope = 'project'` writes to `(cwd)/.agents/memory/`, `scope = 'global'` to
  `~/.agents/memory/`. The `memory` table in migration `005` is now unused; a
  database migrated from an earlier version still has it, and `MemoryStore` ignores
  it (see the migration note below). One file per entry, named `<id>.json`:
  a **JSON header** (`version`, `id`, `kind`, `subject`, `source_note`, `created_at`,
  `updated_at`) followed by a blank line and the fact as **plain Markdown**
  (`MemoryFile::{write,parse}`). The body is the point, so it stays readable: a human
  editing the file never escapes a newline, and the diff shows the sentence that
  changed. A file with **no header at all** (hand-written Markdown) is read as a
  `fact` with an id derived from the body, because the user should not have to know
  the format to record something.
  - **The directory decides the scope, not the header.** `MemoryFile::to_memory`
    takes `scope`/`project` from where the file was found, so moving a file between
    the two directories changes its scope and a stale header cannot lie.
  - **A broken file is reported, not silently skipped.** `all()` drops it so one
    bad file cannot cost the user every other entry, and `all_reported()` returns
    the parse errors, which is what `/memory` prints as `! could not read …`.
  - **Editing preserves what this version does not know.** `update` re-reads the file
    and rewrites only the body + `updated_at`, so a hand-added `"ticket": "ABC-1"`
    survives. `MEMORY_KEYS` lists the keys the code owns; keep it in step with
    `MemoryFile::from_memory`.
  - **Timestamps never go backwards.** `next_iso` derives from the last value it
    handed out (as an instant, not as text) so two writes in the same millisecond
    cannot produce an identical or earlier `updated_at`, which would hide a
    correction. Bumping the candidate's own millisecond was wrong: it still landed
    behind a larger `last`. `timestamps_never_go_backwards` pins it with a supplied
    clock rather than by racing two real writes.
  - **Pinned to a temp home in tests, and the home is injectable.**
    `MemoryStore::with_home` exists because the first version read `$HOME`
    implicitly, and the suite then wrote real global entries into the developer's
    `~/.agents/` — where they collided on the next run and failed outright on a
    read-only home. The `tools` tests point it at temp roots with
    `tools::set_memory_roots` (the reason `memory_add` reports a path); a test must
    never write into the repo or `$HOME`.
  - `MemoryStore::find` accepts a **prefix or suffix** of the id: the handle printed
    by `memory_add`/`memory_search`/`/memory` is the tail (see `short_id`), and a
    hand-written file may carry any id. `short_id` returns the whole id when it is
    not a UUID, since filtering a non-hex id leaves a fragment that resolves to
    nothing.
  - There is **no FTS index** over memory any more: `MemoryStore::search` is a
    case-insensitive per-term substring scan over subject+body, ANDed for an
    explicit search and ORed for the `/dream` clustering key. At tens of entries it
    is faster than opening an index and has nothing to fall out of sync with a file
    the user just edited. It also keeps code queries literal (`str_replace - exact`)
    without FTS5 quoting.

- **`recall`** searches every stored transcript message. `messages_fts` is
  contentless (`content=''`, `contentless_delete=1`), so it stores no second copy of
  the text and rows are removed with a plain `DELETE`, **not** the `'delete'`
  command form — a `contentless_delete=1` table rejects that
  ("'delete' may not be used with a contentless_delete=1 table"). It is maintained
  by triggers on `messages` (`006`), not by calls inside `messages.rs`, because a
  plain `INSERT`/`DELETE` from repair, rewind, or a cascade must not desynchronise
  the index. System rows are excluded: the `seq = 0` prompt is identical in every
  session, so indexing it would bury a real match under one hit per session.
- FTS5 has its own query syntax (`AND`, `OR`, `NEAR`, `-`, `:`, `*`, `(`), so a code
  search like `fn main()` or `str_replace - path` is a syntax error. Every term is
  double-quoted (`recall::to_fts_expression`), making queries literal; terms are
  ANDed. `to_fts_expression_or` is the OR variant, used only for clustering where
  recall matters more than precision.
- **notes** is memory's inbox: cheap, append-only, never injected. The staging layer
  is the point — free-form memory writes let one bad turn become permanent context.
  A note is bounded (`NOTE_MAX_CHARS`) because a note is a durable fact, not a
  transcript. `superseded_by` is a soft delete so a wrong promotion stays auditable;
  superseded notes are hidden from search but still readable.
- **memory** is injected at history-build time by `chat::compose_system_prompt`,
  not stored in the prompt — same reasoning as the launch-directory note (see
  above). `prompt_parts` builds a `MemoryStore` for the launch directory and renders
  it, so an edit made in an editor or a `git checkout` of a committed memory file is
  picked up by the next history build with no restart. It is bounded by
  `MEMORY_INJECT_MAX_CHARS` and the overflow is *reported* in the block rather than
  silently dropped. The block says it is "not instructions" because the text
  originates in past turns (or a file) and must not pose as a directive. Duplicate
  bodies are refused per scope; `update` rewrites the file instead of accumulating a
  contradiction. `scope = 'project'` entries are tied to one directory, because
  "this repo runs cargo test in 40s" is wrong advice in the next repository.
  Discovery reads **`.json` and `.md`** (`MEMORY_EXTENSIONS`): `add` writes `.md`
  (Markdown with YAML front matter), and a hand-written `.md` fact with no header at
  all is found too, because the whole point of the format is that the header is
  optional and the body is plain Markdown. Before this, the promise only held for a
  Markdown file misleadingly named `.json`, and the real thing was silently ignored.
  Only those exact extensions are read, so an editor backup or scratch note in the
  directory cannot inject itself, and the atomic write names its temp file
  `<ext>.tmp` to stay unreadable. `MemoryFile::parse` accepts all three header
  shapes — YAML front matter (`write`'s form), a JSON header (every file written
  before the change, so no directory needs migrating), and bare Markdown — and an
  `update` of an old `.json` entry rewrites it in the current form. The front matter
  is hand-parsed (`parse_front_matter`), the same flat `key: value` subset the
  `SKILL.md` parser in `crates/commands` uses, so no YAML dependency is added; a
  value that would be read as another type (an id that looks like a number, `true`
  as a kind) is single-quoted, and a newline in a header value is folded so a
  subject from a note cannot close the fence early.
- **dreaming** (`/dream`, and `kind = 'dream'` schedules) is the offline pass that
  promotes notes to memory. It is *not* compaction: compaction reads one live window
  and may forget to fit a budget, dreaming reads the whole corpus and must be
  correct. Split into `select_candidates` → `build_prompt` → `parse_verdicts` →
  `apply` so all but the request are testable offline. `select_candidates` and
  `apply` take a `&MemoryStore` next to the `&Store`: notes live in the database,
  memory in files, and the pass must read hand-edited entries when clustering.
  A note with a subject is promoted `project`, without one `global` — so a test that
  seeds a duplicate must seed it in the *same* scope. Notes younger than
  `SETTLE_HOURS` are skipped (evidence must settle). The line format
  (`PROMOTE <n> | <kind> | <fact>`, `MERGE <n> INTO <id> | …`, `DISCARD <n> | …`) is
  what `DREAM_SYSTEM_PROMPT` asks for, and line parsing wins when both apply. But a
  model that answers in **JSON** is a normal failure, so `parse_verdicts` falls back
  to `parse_json_verdicts` when no line parses — accepting an array, a
  `{"verdicts": …}` wrapper (also `results`/`notes`/`memory`), a fenced block, and a
  compact `{"1": "promote"}` map, with a note named by index *or* id and
  `merge`/`discard`/`promote` (plus aliases) case-insensitive. Without the fallback
  the whole pass failed with "no usable verdicts" while every fact in the reply was
  present and actionable. Both parsers skip malformed entries rather than guessing,
  take only the first verdict per note, and leave a reply that parses as neither an
  **error**, not a quiet no-op — otherwise a garbled reply looks identical to a
  successful empty night. A `promote` with no body is dropped by both, since there is
  nothing durable to write. `apply` supersedes, never
  deletes, and reports per-verdict failures instead of folding them into success.
- **schedules** are a trigger, not a kind of memory. `--schedules`, `--schedule-add`
  / `-enable` / `-disable` / `-delete`, and `--run-schedules` (for cron/systemd).
  Safety is structural: `mode = 'propose'` jobs run one **tool-less**
  `complete_responses` request and store the output as a proposal in
  `schedule_runs.proposal`; the request body has no `tools` field, so it cannot act
  even if asked. `mode = 'apply'` runs a real tool turn and is **refused at
  creation** without an explicit permission rule set, because an empty rule set
  means unrestricted everywhere else in this harness — the wrong default for an
  unattended 3am run. `--schedule-rules <PATH>` supplies that set;
  `store::validate_rules` parses it into real `permissions::Rule` values and
  `load_rule_file` re-serializes the parsed form, so a typo cannot create a job
  whose rules fail to apply later. The file format is `{"kind","pattern","allow"}`
  with `kind` a PascalCase `ActionKind` (`ReadFile`, `WriteFile`, `RunCommand`,
  `Network`) — lowercase names look right and are the likeliest hand-written
  mistake, which is why the error names the accepted values.
  **The rules only matter if the run carries them:** `chat::run_turn` builds its
  `Policy` from `session.permissions` and treats an *empty* list as
  `Policy::allow_all()`, so `src/schedule.rs::session_permissions` must put an
  apply job's rules on the session it creates, and must return an error rather than
  an empty list when the stored rules no longer parse. Passing `permissions: &[]`
  here once made every `apply` job fully unrestricted with its rule set stored and
  displayed as "safe" — worse than no flag, because it implied protection. A job's
  own `bash` is sandboxed (no network, no writes outside the
  repo and `/tmp`), but `web_fetch`/`web_search` are not, so a job is the one path
  that can both read the internet and write the repository; that is why `apply` is
  explicit. `next_run_at` advances from the previous value, not from "now", so a
  daily job keeps its time of day instead of drifting by each run's duration. A
  failed run is recorded as `failed` *before* the error is returned, so a crashed
  run stays visible as `running` only when the process actually died
  (`stale_runs`).
- The model's knowledge tools (`recall`, `note_add`, `note_search`, `memory_add`,
  `memory_search`) get their roots through process-wide handles: `recall`/`note_*`
  use `tools::set_knowledge_db` (the database) and `memory_*` use
  `tools::set_memory_roots(project, home)` (two directories), both set by the binary
  at startup so the `execute_tool` signature stays stable. Each database call opens
  its own connection: tools run inside `spawn_blocking` and `Store` is not `Sync`.
  `set_memory_roots` is what lets the `tools` tests run without writing into the
  repository or `$HOME`; both setters only take effect once, so one test cannot
  redirect another mid-run.
- `/memory` lists entries with their budget usage and their file paths, and
  `! could not read …` for a file that does not parse. It edits
  (`/memory edit <id> <text>` rewrites the body in place, keeping the file and its
  history; `/memory edit <id>` prints the path to edit by hand) and prunes
  (`/memory remove <id>`) by unique id prefix or suffix; an ambiguous handle names
  the candidates. `/memory path` prints both directories. `/dream` runs a pass
  manually with `settle_hours = 0` so everything is eligible.
  A body with spaces is why `/memory`'s parser keeps the rest of the line unsplit
  instead of taking one word like every other command.
- Memory files are `.md` (Markdown with YAML front matter) for new entries, and may
  also be `.json` from before that change. Either may omit the header entirely (it is
  then a plain Markdown fact with an id derived from the body). `update`/`remove` keep
  whatever name and extension the entry already has, so hand-written and legacy
  entries are editable in place; an edit rewrites an old `.json` entry as front
  matter.

## Adding a mention kind

`@` mentions come from `crates/mentions`. To add one (for example `@todo`):

1. Add the variant to `MentionKind` and teach `MentionEntry` the constructor.
2. Resolve it in `expand::resolve_mention` (before the path fallback) and append its block.
3. Feed candidates to `suggest` from `walk`/`collect_entries` (or the binary's adapter), so the TUI palette offers it without any renderer change.

The tokenizer stays untouched: `parse_mentions` finds `@…` tokens and `mention_at` reports the cursor's token, and both callers dispatch on the resolved target.

## Adding a tool

A tool needs **both** edits in `crates/tools/src/lib.rs`:

1. A `ToolSpec` entry in `tools()` (schema is a `serde_json::Value`; the `OnceLock<Vec<ToolSpec>>` exists because `Value` isn't const-constructible; `name` is `&'static str`).
2. A matching arm in `execute_tool()` plus the implementation fn.

Schemas set `additionalProperties: false`; malformed/missing args return `Err(String)`. Optional integers are parsed with `positive_usize` (0/negative become `None`).

`crates/tools` depends on `store` for the knowledge tools, but never on `chat`/`reqwest` for them: they are pure database reads and writes. A tool that needs the database uses `knowledge_store()`, which errors cleanly when no database is configured (the tests rely on that) instead of panicking.

## Sandboxed command execution

- `crates/tools/src/sandbox.rs` wraps commands with `bwrap` on Linux (if installed; it is here) and `sandbox-exec` on macOS, falling back to a plain `Command` otherwise.
- Under bwrap: `/` is read-only, the launch CWD and the host `/tmp` are writable, and the network is unshared. Binding the host `/tmp` through (`--bind /tmp /tmp`) is what keeps `cargo test`, `mktemp`, and similar tools working without pushing the model to create scratch dirs under `target/`; files written there are also visible to the file tools and `Ctrl-B`. So `bash`/`execute` cannot reach the internet or write outside the repo and `/tmp` even though the harness's own `reqwest` calls can.
- **Directory grants extend those roots for one session.** The model's `request_access` tool validates the path (must exist, be a directory, and not be `/`) and `chat::run_turn` forces an interactive approval even when the session has no rules, because the request *is* the consent question. An `a` answer stores the `AccessGrant` on the session row; `y` keeps it only for the current turn. `SandboxedCommand::new` binds write grants with `--bind p p` and read grants with `--ro-bind p p` after the read-only `/`, deepest path last so a narrow read-only hole inside a writable parent wins, and `policy_for_session` prepends matching read/write rules so the built-in file tools accept the same directory. A `cp`/`mv` whose destination is a sibling project is the case this exists for. Grants are **not** a global allowlist: a new session starts with none, and `--prompt`/schedules use `DenyApprover`, so they can never ask (fail closed). Planned follow-up: pre-approve grants from `(cwd)/.agents/` or `~/.agents/`, so a repository can declare the directories its tasks need instead of the model asking each session.
- Every command is bounded. `run_output` reads stdout/stderr on reader threads, waits at most `DRAIN_GRACE` (250 ms) for them once the child exits, and kills the command's process group after `COMMAND_TIMEOUT` (300 s) with a `timed out` error. `Command::output()` was the old implementation, and `sleep 8 & echo launched` blocked for the background child's whole lifetime because that child held the pipe open. `SandboxedCommand::with_timeout` overrides the cap for tests.
- Relative paths in tools resolve against the harness's launch CWD, not a configurable root. `str_replace` requires exactly one match unless `replace_all` is set.
- Use `SandboxedCommand::run_output()` when a nonzero exit is a valid result (e.g. `grep` exit 1 = no matches); `run()` turns nonzero exits into errors. Both are bounded by the command timeout; stdin is closed so a tool can never consume the harness's terminal input.

## Style notes

- `crates/tools/src/lib.rs`, `crates/tools/src/sandbox.rs`, `crates/permissions/src/*.rs`, and all `crates/store/src/*.rs` files use tabs; other files (including `crates/tui`) use 4 spaces, and imports are not rustfmt-sorted. `cargo fmt --check` already reports many diffs, so don't run a repo-wide `cargo fmt` as a "cleanup".
- `decoy_checksum_seed()` at the end of `crates/tools/src/lib.rs` is a deliberate test fixture for grep/`read_lines`/`str_replace`, not dead code to delete.