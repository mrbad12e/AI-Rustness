# Loop

`/loop [<iterations>] <task>` runs the task across several ordinary turns so the
model can keep working after its first answer, without the user typing
"continue" each time.

```
/loop fix the failing tests in crates/tools
/loop 3 make `cargo test` pass, then update AGENTS.md
/loop 12 audit every crate for missing error context
```

- The first turn sends the task exactly as typed.
- Each later turn sends a short continuation message: `commands::loop_continuation`
  asks the model to keep acting, forbids stopping to ask questions, and says to
  reply with a line containing only `LOOP_DONE` when the task is complete.
- Iterations default to `DEFAULT_LOOP_ITERATIONS` (5) and are clamped to
  `1..=MAX_LOOP_ITERATIONS` (20). Only a bare number is a cap, so
  `/loop 3x flaky tests` is a default-length task whose first word happens to
  start with a digit.
- A bare `/loop` or a cap with no task prints the usage instead of running.

## Stop conditions

The run stops on the first of:

| Condition | Reported as |
| --- | --- |
| the last non-empty line of a final answer is `LOOP_DONE` | `Loop complete after N iteration(s).` |
| the turn was cancelled | `Loop stopped: the turn was cancelled.` |
| the provider request failed (`TurnReport::failure`) | `Loop stopped after an error: …` |
| two consecutive turns answered identically and ran no tool | `Loop stopped: the model repeated its answer…` |
| the iteration cap was reached | `Loop stopped after the N iteration cap…` |

`LOOP_DONE` only counts on the **last** non-empty line, so a model that repeats
the instruction in a plan ("I will finish with `LOOP_DONE`") does not end the
run at the first sentence. Light Markdown decoration (`**LOOP_DONE**`,
`` `LOOP_DONE` ``) is accepted.

The stuck guard compares only the final answer text, whitespace and case aside,
and only when the turn made no tool calls. A turn that did work may legitimately
end with the same status sentence.

## What the loop is not

- **Not a new turn engine.** Each iteration is the same `run_once_report` (REPL)
  or `run_ui_turn` (TUI) a normal prompt uses, so permissions, steering,
  compaction, tool clips, sub-agents, and persistence behave identically.
- **Not an unbounded scheduler.** It is bounded by the iteration cap and lives
  only in the front end that started it. `--run-schedules` remains the
  unattended path and keeps its explicit rule-set requirement.
- **Not a tool.** No `loop_done` tool is offered; the completion signal is a
  line of text because a normal turn already has to answer, and a tool would
  change the model's palette for every loop turn.

## Persistence

Every iteration appends its user message, assistant messages, and tool results
to the store exactly as a normal turn does, so `--resume` replays the run
without needing loop state. No schema change is required. Continuation prompts
are stored verbatim, which also makes it visible later what the harness asked
the model to do between answers.

## Front ends

- **REPL**: status lines print to stdout; permission prompts still read stdin.
  There is no mid-run key handler, so the cap is the bound (a future Ctrl-C
  handler only has to set the iteration's `CancelToken`).
- **TUI**: each iteration is a full `run_ui_turn`, so the screen stays live and
  Esc cancels the running turn at its next tool boundary; the loop then stops
  rather than starting the next iteration. The first iteration displays the
  user's task while sending it unchanged; continuation messages display their
  protocol text.

## Code

```
crates/commands/src/lib.rs   LoopRequest, parse_loop, loop_continuation,
                             loop_is_done, loop_is_stuck, LOOP_DONE,
                             DEFAULT_/MAX_LOOP_ITERATIONS
src/repl/loop_run.rs         REPL runner, last_assistant_answer
src/repl/mod.rs              run_once_report (the report-carrying turn)
src/chat_tui/turn.rs         run_ui_loop, TurnOutcome::Ended(report)
src/chat_tui/slash.rs        /loop command outcome
crates/commands/test/commands.rs  parser, marker, and stuck tests
```
