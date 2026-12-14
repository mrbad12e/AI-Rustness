# Swarm: implementation status

**Library only.** The binary does not install a `WorkerHost` or start a swarm from
user input. Neither `/swarm` nor `@swarm-god` currently launches a run. For delegation
in a normal session, see [Sub-agents](subagents.md).

## What runs today

| Stage | Behavior | Source |
| --- | --- | --- |
| Plan | `coordinator::start` creates a run, requests structured output with a compiled-in prompt and records validation results. Acceptance stores tasks in dependency order; it does not execute them. | [Coordinator](../crates/swarm/src/coordinator.rs) |
| Validate | The validator collects rejections for one correction round at a time. It checks budgets, dependencies and write scopes. The coordinator enables scoped `repo_write`; isolated worktrees are refused. | [Validator](../crates/swarm/src/validate.rs) |
| Queue | `spawn` goes through ordinary tool dispatch. It requests a worker by role and does not assign a task, create a session or start a turn. | [Run tools](../crates/tools/src/swarm.rs) |
| Schedule | `decide` examines dependencies, running attempts, provider load and wake conditions. A sleep is persisted state, not a waiting process. | [Scheduler](../crates/swarm/src/scheduler.rs) |
| Execute | `drive` runs attempts sequentially. `run_attempt` resolves a host target, creates or reuses the role's session, sets the output limit and clips long reports. | [Driver](../crates/swarm/src/run.rs) · [Worker](../crates/swarm/src/worker.rs) |
| Recover | Interrupted running attempts fail rather than replaying possibly completed writes. | [Recovery](../crates/swarm/src/recover.rs) |

The [ledger](../crates/store/src/swarm_work.rs) stores workers, tasks and attempts.
Workers can send reports with `mailbox_send`; `mailbox_recv` is for the orchestrator
and advances its read cursor. The [loopback fixture](../crates/swarm/test/hermetic.rs)
exercises the driver without a live provider.

Each attempt replaces the worker's rules and sandbox grants, without inheriting
project approvals. The task's tool list is narrowed by the orchestrator's tool
rules, worker exclusions and disabled tools. `NoTools` offers nothing and denies
unexpected calls on both fresh and reused sessions.

## Before exposing the runtime

- Verify writable scope isolation separately before enabling writable workers for users.
- Do not assume parallel execution is safe. In particular, check exclusive tasks
  against earlier starts in the same scheduler pass, not just prior running attempts.
- The proposed entry point is an interactive root user's `@swarm-god <goal>` mention.
  The installed agent would supply the interactive persona, not the trusted run prompt.
  Unattended callers and child sessions must not start runs through that path.

## Design references

These describe intentions, not additional commands or guarantees:

- [Architecture](swarm-architecture.md) — roles, monitor, workspace model and open decisions.
- [Internal ACP](mailbox-acp.md) — Agent Communication Protocol and mailbox design.
- [Slice C](swarm-slice-c.md) — worker design; section 14 compares the plan with the code.

Earlier multi-provider experiments used ordinary sub-agents, not concurrent swarm
workers. They showed why models should be probed under the child prompt: a short
direct reply did not predict a short delegated reply. They also motivated separate
output and report limits, and retrying transient stream errors only before any delta.
