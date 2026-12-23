# Swarm: implementation status

In the interactive TUI or REPL, enter `@swarm-god <goal>` from a root session. The
prefix activates the installed `swarm-god` orchestrator persona as the session's
main agent (so it keeps the `subagent` tool) and sends the goal as the turn. The
orchestrator delegates immediately: `explorer` children map the repository and
`builder` children implement and test, while the orchestrator verifies their
reports and answers the user. It does not explore or brainstorm on its own first.
Piped input, `--prompt` and scheduled tasks refuse the mention because they cannot
start an interactive delegation session.

The earlier code-coordinated read-only review path (`swarm::review`) remains as a
library API and its tests; it is no longer the `@swarm-god` entry point.

For the library review path, while a run executes each attempt announces itself in
the transcript as `task 2/5 · <title>`, and every line the worker produces — tool
calls, their results and its answer — stays attributed to that label until the task
stops, so the view says which task is running and how far the run has got. A woken
task keeps its position and adds why it resumed. The label is planned once, from the
whole plan, so it is a position the user can count against rather than a running
tally.
For ordinary delegation, see [Sub-agents](subagents.md).

## Decision model and review

The library review path (`swarm::review`) uses a host-selected decision model when one
is installed (the binary installs it at startup from `[swarm.decision]` in
`~/.agents/config.toml` or the project overlay). The default pair is NVIDIA Nemotron
3.5 Decision 8B:

```toml
[swarm.decision]
provider = "nvidia"
model = "nvidia/nemotron-3.5-decision-8b"
effort = "high"
max_rounds = 20
max_replans = 2
max_retries_per_task = 2
```

The provider name must match an entry in `~/.agents/credential/config.json`. A
missing provider or key refuses the decision run before any worker starts; there is
no silent fallback to another provider. Invalid settings disable the layer.

The decision endpoint plans, reviews worker results and synthesizes the final answer
in a separate orchestrator session, so the user's chat session is unchanged. A
successful worker attempt moves its task to `awaiting_review`, not `completed`.
Dependents start only after the decision model accepts the result, and they receive
the accepted dependency evidence in their task message. `request_revision` queues a
new attempt under the same task with bounded feedback; `fail` stops the run with an
explicit reason; `finish` is accepted only when every task is completed with accepted
evidence. Decisions, evidence, usage and rejections are stored in the ledger, and a
stale snapshot reply is rejected. This path is opt-in for API callers today; the
`@swarm-god` interactive entry point still activates the persona as an ordinary turn
until phase 7 of the plan.

## Choosing a provider and model

The planner may name a provider/model per task. To let it choose, write a roster at
`~/.agents/workers.json` and/or `<project>/.agents/workers.json` (the project file
overlays the user's, per use-case and per provider):

```json
{ "text": { "nvidia": ["nemotron-3.5"], "openai": ["gpt-4o", "gpt-4o-mini"] },
  "image": { "nvidia": ["flux-1"] } }
```

Only the `text` use case is offered to worker planning today, and a roster provider
with no saved credential is dropped. A provider whose list is empty or absent accepts
any model id, because "we did not ask" must not read as "it has none"; a provider with
a non-empty list is exact and a name outside it is refused with `unknown-model`. The
orchestrator's own provider is always offered even with no roster, so a missing file
costs the per-task model choice, not the run. A task that names no provider keeps the
orchestrator's endpoint.

Where the roster is read: [workers.rs](../crates/app/src/workers.rs). The plan's
per-task endpoint is stored on the task row (migration 021) and the scheduler builds
that role's worker on it.

## What runs today

| Stage | Behavior | Source |
| --- | --- | --- |
| Orchestrate | `@swarm-god` activates the installed `swarm-god` agent in the current session; the model calls `subagent` for `explorer`/`builder` tasks, which return reports to the orchestrator. | [TUI dispatch](../crates/chat-tui/src/dispatch.rs) · [REPL](../crates/repl/src/lib.rs) |
| Review (library) | `coordinator::start` can still create a run, request a structured read-only plan, validate it, and `drive` workers for API callers and tests. | [Coordinator](../crates/swarm/src/coordinator.rs) |
| Validate | The validator collects rejections for one correction round at a time. It checks budgets, dependencies, write scopes, and a named provider/model against the roster. The coordinator enables scoped `repo_write`; isolated worktrees are refused. | [Validator](../crates/swarm/src/validate.rs) |
| Queue | `spawn` goes through ordinary tool dispatch. It requests a worker by role and does not assign a task, create a session or start a turn. A run that has already ended refuses it. | [Run tools](../crates/tools/src/swarm.rs) |
| Schedule | `decide` examines dependencies, running attempts, provider load and wake conditions. A sleep is persisted state, not a waiting process. | [Scheduler](../crates/swarm/src/scheduler.rs) |
| Execute | `drive` runs attempts sequentially. Each attempt opens a `task N/M · title` attribution and closes it before returning, so streamed worker output arrives labelled. `run_attempt` resolves a host target, creates or reuses the role's session, sets the output limit and clips long reports. | [Driver](../crates/swarm/src/run.rs) · [Worker](../crates/swarm/src/worker.rs) |
| Recover | Interrupted running attempts fail rather than replaying possibly completed writes. | [Recovery](../crates/swarm/src/recover.rs) |

The [ledger](../crates/store/src/swarm_work.rs) stores workers, tasks and attempts.
Workers can send reports with `mailbox_send`: a worker's session names the orchestrator
as `parent_id`, which is what resolves its `SwarmSession` to the run. `mailbox_recv` is
for the orchestrator and advances its read cursor. The
[loopback fixture](../crates/swarm/test/hermetic.rs) exercises the driver without a
live provider.

Each attempt replaces the worker's rules and sandbox grants, without inheriting
project approvals. A task that names an installed agent takes that agent file's
`permissions` as its policy, composed with the orchestrator's denies by the same
`permissions::bounded_rules` a delegated sub-agent uses; a task that names none
keeps the capability rules alone. Those rules carry the default profile's read
shape — the project root, its absolute subtree and a relative `**` twin behind a
`/**` deny — and the same `permissions::basic_command_rules` the default profile
installs, so an unnamed read-only task can list the project and run the basic shell
commands instead of having every path and command refused. The tool list is narrowed by the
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
