# ISSUE.md — open items from the sub-agent UI work (steps 1–4)

Written by the leader at commit time. These are **known, deliberate limitations**
found while reviewing the change, not regressions from it. Each is either
out of scope for steps 1–4 or cheap to pick up later. Nothing here blocks the
commit; nothing here is claimed as working.

Steps 5–6 (concurrent children, turn-level background execution) were
deliberately not started. Several items below only become reachable once
children can run concurrently.

---

## 1. Cancellation cannot interrupt a tool that is already running (by design)

`crates/chat/src/turn/inner.rs` checks `CancelToken` only at tool boundaries. A
`bash`/`execute` call that has started runs to completion; its own command
timeout is the only bound. This is honest but coarse: `bash {command: "cargo
test"}` on a large workspace means Esc can take minutes to take effect.

- **Where:** `run_turn_inner`, the `spawn_blocking(execute_tool)` call.
- **Why not now:** `tools::sandbox` owns the child process and exposes no
  cancellation handle. Interrupting properly needs a kill signal threaded from
  the token into `SandboxedCommand`, plus a decision about what a half-run
  command reports.
- **Partial mitigation in place:** the tool result is annotated with
  `[cancelled: the user stopped the turn while this tool was already running,
  so it was allowed to finish]`, and the TUI tells the user
  `Esc: cancelling at the next tool boundary…` so the delay is not silent.
- **Suggested fix:** give `CancelToken` a second, "interrupt now" method and
  have the sandbox poll it from the existing reader threads, or pass a
  process-group id up so `kill_process_group` can be called early.

## 2. The TUI grace period drops the turn silently after 5 s

`src/chat_tui/observer.rs` (`GRACE_PERIOD`) gives a cancelled turn 5 seconds to reach a
boundary. If it does not, the future is dropped as before and the user is told
`A tool did not stop in time; the turn was dropped.`

- **Gap:** dropping the future mid-tool is exactly the half-written state step 4
  exists to prevent, so the fallback reintroduces it for slow tools. The
  transcript is still recoverable (`Store::repair_interrupted_tool_calls`
  synthesises the missing rows on load), but not clean at the moment it happens.
- **Suggested fix:** either lengthen the grace period for tool calls known to be
  long (`bash`/`execute`), or disable the drop entirely and rely on item 1.

## 3. `cancelled` and `stopped` overlap in `SubagentReport`

`SubagentReport` has both `cancelled: bool` and `stopped: Option<String>`, and
`to_tool_text` prefers `cancelled` over `stopped`.

- A run can in principle be *both* (cancelled, then `run_turn_with` returned an
  error): today the cancellation text wins and the error reason is lost. In
  practice `run_turn_with` reports provider failures through the observer and
  returns `Ok`, so this is hard to trigger, but the two fields encode
  overlapping information.
- **Suggested fix:** collapse to one enum, e.g.
  `StopReason { Cancelled, Failed(String) }`, when something next touches this
  type.

## 4. The sub-agent pane is append-only for the session

`crates/tui/src/app/panels.rs` keeps up to `MAX_SUBAGENT_ROWS` (16) `SubagentRow`s and
never prunes them: a session where the model delegates fifteen times shows
fifteen rows, most of them finished, and the oldest drops only when the cap is
reached. There is no way to clear or filter them short of `/new`.

- Also: `SubagentRow.task` is stored and never drawn. The row shows
  `agent`/`steps`/`last` only. Either draw it (it is the most useful thing to
  know about a finished delegation) or stop storing it.
- **Suggested fix:** draw `task` when the row is not running, and add a key to
  clear finished rows.

## 5. Attribution is per streamed block, so an interruption splits a run's header

`push_owner_header` (`crates/tui/src/render/transcript.rs`) draws a header
whenever the owner differs from the previous entry's owner. `DelegationObserver`
closes an attributed block at `assistant_end`/`thinking_end` and re-announces on
the next delta, so a child that thinks, answers, then calls a tool emits a new
header for each block.

- This is intended ("the block that follows is again the child's"), but it means
  one delegation can produce several `┆ [subagent:explorer]` headers, while a
  contiguous run of entries from *different* blocks of the same child shares one.
- **Suggested fix if it reads badly in practice:** group by child for the whole
  delegation lifetime instead of per block, i.e. keep the owner stamped until
  `subagent_finished` rather than until `attribution_end`.

## 6. No end-to-end test of the TUI grace-period dance

`crates/chat/test/cancel.rs` drives a real `run_turn` against a loopback HTTP
server and pins the property that matters (every tool call in a cancelled batch
gets a persisted result row, and the already-running one is annotated). What is
**not** covered end-to-end is the TUI half: Esc → token → 5 s grace → clean stop
versus drop. That path is only covered indirectly by the existing
`Action::Interrupt` / `Busy(false)` tests.

- **Suggested fix:** extract the grace-period state machine out of
  `run_ui_turn`'s `select!` into a small `struct` that takes a `now` argument,
  then unit-test expired/not-expired/second-Esc without a terminal or a server.

## 7. Minor: event text can still be long once, at `Message`

`SubagentEvent::Message` carries the child's whole trimmed assistant block (one
`assistant_end`), not one line. `SubagentRow.last` stores it and the pane clips
it at draw time, so nothing is corrupted, but a long answer is pinned in the
`App` for up to sixteen rows.

- **Suggested fix:** cap `Message.text` to the same 120-char single line that
  `tool_call_detail` uses, in `DelegationObserver::assistant_end`.

## 8. Minor: `⌁` and `┆` may not render on every terminal

The pane and status gauge use U+2301 (`⌁`), U+2506 (`┆`), and the row glyphs
`● ✓ ✗ ⊘`. These are consistent with the existing `│`/`▌`/`→`/`☐`/`☑` usage, so
this is a pre-existing property of the TUI rather than a new risk, but a
fallback (`~`, `|`, `x`) for a terminal that renders them as tofu was not added.