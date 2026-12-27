# Runtime and extension points

[Documentation index](README.md) · [Workspace map](../AGENTS.md)

## From startup to replay

1. **Select a session.** `src/main.rs` opens the store and handles management actions.
   New sessions resolve the provider and model from CLI choices, [project defaults](cost-config.md),
   saved selection and interactive menus. `--choose` requests the menus. `--resume`
   loads the stored endpoint, model and dialect, then looks up the key by provider name.
   `--continue` (`-c`) selects the latest nonempty root session in this directory.
   The TUI `/sessions` picker likewise shows only sessions created in the current
   launch directory. `--list` and `--resume` still work across directories.
2. **Build history.** `create_session` stores the system message at sequence zero.
   `chat::initial_history` and `history_from_session` add the live launch directory,
   machine-wide instructions from `/etc/my-harness/AGENTS.md` (or
   `HARNESS_SYSTEM_INSTRUCTIONS`), [curated memory](notes-memory-dream.md), and
   `HANDOFF.md` when building the request. Don't persist the augmented prompt: a
   resumed session may be running elsewhere. Memory and instructions live in
   Markdown files, not in the transcript database.
3. **Resolve input.** Interactive terminals use `chat-tui`; pipes use `repl`.
   Slash commands are parsed locally. For a model turn, the app adapter resolves
   mentions before persistence. A replay uses the original attachments rather than
   rereading files. A named agent takes precedence over a path; `@./name` forces a path.
4. **Run a turn.** `chat` sends the history and available tools through the session's
   [wire dialect](providers.md). The turn loop checks permissions and dispatches calls.
   A denial is a tool result, not a missing message. Cancellation at a tool boundary
   produces a result for each skipped call so the next request can replay the turn.
5. **Persist and compact.** The store appends messages immediately. Usage is recorded
   per request in `usage_events`, not per turn. Compaction retains raw rows and records
   a summary and cutoff. Use `context::thresholds()` for both the UI gauge and the
   compaction decision. The TUI's expanded compacted-context block shows only the
   saved summary, not raw message previews, both after compaction and on resume
   (`-c` / `--resume`). Original messages remain stored.
   `/export` renders live history; `/import` creates a new session.

## Shared runtime operations

The TUI colors bash requests and output yellow while running, green on success,
and red on failure. Preview expansion/collapse notes keep the surrounding tool
background. Bash failure reports (nonzero exit status or signal termination) are
shown in red even when the tool result's error flag is unset, including on replay.

The main execution paths already converge on `chat::run_turn` rather than owning
separate tool loops. Keep the frontend adapters thin and preserve these intentional
differences when changing the use-case seams:

| Entry point | Current shared operation | Intentional difference |
| --- | --- | --- |
| Interactive line REPL | `repl::run_chat` → `ReplContext::submit` → `submit_turn` → `chat::run_turn` | Stdin approver, stdout observer, interactive decision responder and line-command loop. |
| One-shot `--prompt` | `repl::run_once` → `run_once_report` / `submit_turn` → `chat::run_turn` | `DenyApprover`, no decision responder/listener, plain-output observer; refuses `@swarm-god`. Only the documented one-line `/skill:<name> <task>` spelling is interpreted as a skill. |
| TUI typed turns | `chat-tui` turn adapter → `repl::run_once_with` → `run_once_report` / `submit_turn` → `chat::run_turn` | UI observer and interactive TUI approver/responder; steering, cancellation, screen updates and auto-compaction belong to the TUI loop. |
| Scheduled apply job | `repl::schedule::ScheduleRun::apply` → `repl::submit_turn` → `chat::run_turn` | Silent observer and deny-on-ask approver; the job's explicit stored permissions are attached to its session. Propose jobs instead use a tool-less completion request and cannot apply changes. |
| Child turn | `chat::subagent`/turn delegation path → shared chat turn machinery | Child permissions are bounded by parent authority and child tool availability; child reporting is adapted to its parent tool result. |
| Swarm worker | `swarm` worker host invokes its configured turn runner | Worker-specific budgets, ledger and host policy remain separate; audit the installed host before changing its runtime contract. |

These are current code-path mappings, not a claim that all setup is already a single
application use case. In particular, session/provider resolution and construction
still live in the binary or frontend adapters, while scheduled-job session creation
has its own explicit policy. Do not unify them by introducing an all-purpose runtime
context or by making unattended execution interactive.

Existing invariant coverage to preserve and extend includes `crates/chat/test/cancel/`
(policy checks, denials, cancellation and persisted tool results), including
`an_unoffered_tool_call_is_rejected_and_persisted` for a provider returning a call
outside the explicit offered set; `crates/chat/test/subagent/` (delegation bounds),
`crates/tools/test/tools/` (disabled tools and background grant lifetime), and
`crates/repl/test/schedule.rs` (scheduled permission rules and fail-closed behavior).
The entry-point parity matrix is not yet fully evidenced: most tests exercise the
shared loop or policy builders directly, not equivalent REPL/TUI/one-shot/schedule
execution. New parity tests should compare entry points only where their contracts
match; an `ask` must remain interactive in the REPL/TUI and fail closed in
one-shot/scheduled paths.

## Add a slash command

1. In `crates/commands`, register a `CommandSpec` for `/help` and the TUI palette.
2. Add parsing and handling. Return a `Handled` variant for work that needs input,
   HTTP or a model turn; keep those dependencies out of the parser.
3. Wire both front ends to the same operation. Check the one-shot path if supported.
   For example, `/schedule run` and `--run-schedules` share `repl::schedule`.
4. Test parsing, invalid arguments and the handler. A typo should not send a model request.

## Add a mention

- In `crates/mentions`, add the `MentionKind`, `MentionEntry` constructor and resolver.
  Resolve namespaced tokens before paths. Escape block closers with `defuse_block_close`.
- Supply completion candidates through the walker or app adapter. Keep installed-agent,
  skill and workflow lookup outside the tokenizer. The `mentions` crate doesn't depend
  on `commands`.
- Keep session changes in the app adapter. For example, [MCP](mcp.md) activation
  prepends grant rules as an ordered block; repeated insertion at index zero reverses them.
- Compose [skills](skills.md) and [workflows](workflows.md) once in the turn path.
  Never recursively expand mentions in the loaded instructions.

## Add a tool

Register a `ToolSpec` in `crates/tools/src/spec.rs`, implement it in the family module
and dispatch it in `dispatch.rs`. Reject unknown properties in the schema and return
argument errors rather than panicking. Check target permissions, disabled tools and
child availability separately. See the [tool catalog](tools.md) and [sub-agent rules](subagents.md).

## Change the TUI

`chat-tui` translates observer updates; `tui` owns input and drawing. `Screen` reserves
rows for the transcript, prompts, palettes and status bar. Keep the approval keys and
command visible on short screens. Reuse `Panel` for pickers and the shared palette for
commands and mentions. Parse tool arguments once per update, not per frame.

`Entry::layout` caches wrapped text by width and output visibility. Changes to content
or collapse state must call `invalidate_layout()`; compare cached and uncached rendering
in tests. A thinking-section collapse/expand choice is carried forward to later reasoning
blocks in the same conversation, including blocks created after steering. Avoid enabling
any-motion mouse tracking. Ctrl-] toggles the most recent collapsible transcript entry;
Ctrl-O shows or hides tool output. Esc requests cancellation and Ctrl-B manages user background shells.
A plain drag over the main transcript selects and copies on release through OSC 52
(`app::selection`, `terminal::write_clipboard`); the TUI snapshots the drawn rows while
the drag is active so streaming does not move the selection. Shift-drag stays the
terminal's native selection path, and Ctrl+Shift+C is never treated as Ctrl-C quit.

Esc cancellation is cooperative while a model request or tool is running: the UI gives the
turn a bounded grace period to finish at a safe boundary before dropping it. It is not a
hard abort of an in-flight provider request or tool.

`Terminal` buffers each repaint and brackets it with synchronized-update commands so
supporting terminals present the finished frame, not the intermediate screen clear.
Terminals that ignore the commands still receive the buffered repaint. Only poll for
repaints when visible content can change without an input event or update, such as
output from a running job in the open shells panel.
