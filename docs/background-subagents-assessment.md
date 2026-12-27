# Background sub-agents — P6 assessment (proposal)

[Roadmap](../plans/README.md) · [Delivery checklist](../plans/02-delivery.md) · [Sub-agents](subagents.md) · [Swarm status](swarm.md)

**Status: provisional assessment.** The P0–P5 implementation is behind the off-by-default
`background_subagents` gate. This note records what the controlled tests show, what
they do not show, and why `swarm` stays in place. It is not a command reference or a
deprecation decision.

## What was observed

All checks below used a loopback fake provider or fake workers, disposable scratch
databases and no provider credentials.

| Workflow | Observation | What it does not establish |
| --- | --- | --- |
| Two independent investigations | `two_background_children_overlap_with_distinct_sessions_and_read_only_tools` passed: both child requests reached the fake provider at once, the parent completed a separate action before either child was released, the children had different sessions and job IDs, and neither transcript contained the other child's answer. | Real model timing, token usage, task quality or latency on a real provider. |
| Dependent review workflow | `/init` and any flow that requires inline findings reject `background: true` (`unsupported_mode_scope_and_findings_flow_reject_background_without_reserving` passed). Foreground delegation remains the default path; existing foreground chat tests passed apart from the two pre-existing `policy.rs`/`settings.rs` failures recorded in the delivery ledger. | A live dependent-review comparison between foreground and background. |
| Cancellation during an active run | `cancelling_one_background_child_leaves_the_other_completed` passed: killing one child during a delayed provider request left the sibling running to completion; the killed job reported `cancelling` until cleanup and then a cancelled terminal result. `a_background_child_failure_is_classified_as_failed` and `dropping_the_start_gate_aborts_the_worker_and_frees_the_slot` also passed. | How quickly a real remote provider's stream unwinds in production; in-flight HTTP requests and running read-only tools are intentionally cooperative and not interrupted. |
| Visibility and cleanup | TUI unit tests (260 passed) cover while-running rows and kind/label rendering; line REPL and chat-TUI tests (19 passed combined) cover lifecycle wiring. Session clearing/caps/terminal retention are covered by 156 tools tests. | Manual TUI or line-REPL visual inspection. No live UI session was run in this assessment. |
| Branch/worktree conflicts | None expected or observed: the v1 background allowlist is read-only repository inspection plus knowledge tools and background controls; it excludes shell, writes, edits, web and `subagent`, and workers do not create branches, worktrees or commits. | Parallel writer workflows, which are explicitly out of v1 scope. |

## Split conclusions

- **Persona preference:** the persona may prefer background sub-agents for **independent,
  read-only repository exploration** when the feature is explicitly enabled and the
  parent has useful work to do while children run. It must keep using foreground
  delegation when the next step depends on the report inline, when the task needs
  writes, shell, web or another unsupported capability, or when the flow (such as
  `/init`) requires findings before continuing.
- **Swarm is still required:** `swarm::review` remains the tool for structured plans,
  budgeting, retries, recovery and dependent orchestration. Background sub-agents do
  not replace its scheduler, recovery state or review library. No swarm tools, APIs,
  config or migrations were removed, and any future deprecation needs a separate design
  and release decision.
- **Remaining assessment work:** a maintainer-led live-provider pilot needs real
  timings, usage, task quality and manual UI exercise (see
  [verification](../plans/04-verification.md)). Until that pilot is recorded, P6.1 stays
  open in the delivery checklist.
