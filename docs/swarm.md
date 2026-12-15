# Swarm: implementation status

In the TUI, enter `@swarm-god <goal>` from a root session. The coordinator requests
one read-only plan (with bounded retries). Select **Run review** to start workers;
**Cancel** is the default. Esc interrupts a running turn. The report lists each task's
status and output. Piped input, `--prompt` and scheduled tasks cannot launch reviews.
For ordinary delegation, see [Sub-agents](subagents.md).

## What runs today

| Stage | Behavior | Source |
| --- | --- | --- |
| Plan | `coordinator::start` creates a run, requests structured output with a compiled-in prompt and records validation results. Acceptance stores tasks in dependency order; it does not execute them. | [Coordinator](../crates/swarm/src/coordinator.rs) |
| Validate | The validator collects rejections for one correction round at a time. It checks budgets, dependencies and write scopes. The coordinator enables scoped `repo_write`; isolated worktrees are refused. | [Validator](../crates/swarm/src/validate.rs) |
| Queue | `spawn` goes through ordinary tool dispatch. It requests a worker by role and does not assign a task, create a session or start a turn. A run that has already ended refuses it. | [Run tools](../crates/tools/src/swarm.rs) |
| Schedule | `decide` examines dependencies, running attempts, provider load and wake conditions. A sleep is persisted state, not a waiting process. | [Scheduler](../crates/swarm/src/scheduler.rs) |
| Execute | `drive` runs attempts sequentially. `run_attempt` resolves a host target, creates or reuses the role's session, sets the output limit and clips long reports. | [Driver](../crates/swarm/src/run.rs) · [Worker](../crates/swarm/src/worker.rs) |
| Recover | Interrupted running attempts fail rather than replaying possibly completed writes. | [Recovery](../crates/swarm/src/recover.rs) |

The [ledger](../crates/store/src/swarm_work.rs) stores workers, tasks and attempts.
Workers can send reports with `mailbox_send`; `mailbox_recv` is for the orchestrator
and advances its read cursor. The [loopback fixture](../crates/swarm/test/hermetic.rs)
exercises the driver without a live provider.

Each attempt replaces the worker's rules and sandbox grants, without inheriting
project approvals. A task that names an installed agent takes that agent file's
`permissions` as its policy, composed with the orchestrator's denies by the same
`permissions::bounded_rules` a delegated sub-agent uses; a task that names none
keeps the capability rules alone. Those rules carry the default profile's read
shape — the project root, its absolute subtree and a relative `**` twin behind a
`/**` deny — and the same `permissions::basic_command_rules` the default profile
installs, so an unnamed read-only task can `git diff` and list the project instead
of having every path and command refused. The tool list is narrowed by the
capability, the orchestrator's *denies*, a named agent's rules, worker exclusions
and disabled tools; an orchestrator `ask` is not a refusal, because a worker has no
approver, and `mailbox_send` is re-added behind a named profile so every worker keeps
its report channel without every persona repeating it. `NoTools`, and `repo_write`
(which cannot also honour a named profile yet), keep the capability rules and ignore
the profile. `NoTools` offers nothing and denies unexpected calls on both fresh and
reused sessions.

## Remaining work

- Verify writable scope isolation separately before enabling writable workers for users.
- Keep execution sequential until parallel scheduling and exclusivity are verified.

## Design references

These describe intentions, not additional commands or guarantees:

- [Architecture](swarm-architecture.md) — roles, monitor, workspace model and open decisions.
- [Internal ACP](mailbox-acp.md) — Agent Communication Protocol and mailbox design.
- [Slice C](swarm-slice-c.md) — worker design; section 14 compares the plan with the code.

Earlier multi-provider experiments used ordinary sub-agents, not concurrent swarm
workers. They showed why models should be probed under the child prompt: a short
direct reply did not predict a short delegated reply. They also motivated separate
output and report limits, and retrying transient stream errors only before any delta.
