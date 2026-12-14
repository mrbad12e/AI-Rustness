# Swarm runtime architecture

**Status: technical proposal.** This doc specifies an intended runtime shape, not implemented behavior. It uses internal ACP as specified in [`mailbox-acp.md`](mailbox-acp.md). The human-facing entry point remains deliberately undecided.

## 1. System context

```text
User / chosen entry point (TBD)
          |
          v
   SwarmCoordinator  <----> SQLite event/task/mailbox store
      |       |                         |
      |       +----> monitor read model +----> optional crates/web (read-only)
      |
      +----> dedicated orchestrator turn (swarm-god procedure)
      |          | proposes plan / task assignments / next action
      |          +-- mailbox/status tools
      |
      +----> worker turn(s): explorer, builder, reviewer, ...
                 |-- transcript session in existing messages store
                 |-- typed mailbox tools via injected RunContext
                 |-- filesystem/process tools via policy + sandbox + workspace
                 +-- events at task, message, and tool boundaries
```

The coordinator is the trusted state-machine owner. The dedicated **orchestrator model role** makes planning and coordination decisions, but the model does not own state transitions or process lifecycle. It proposes a plan, tasks, messages, and next actions; the coordinator validates every proposal and commits accepted state changes.

The current `subagent` path remains a separate synchronous feature until there is an explicit migration plan. Swarm can reuse worker-turn machinery, prompt composition, provider selection, and permission-boundary helpers, but should not silently turn the existing `subagent` call into a durable background job.

## 2. Roles and authority

| Role | Model behavior | Code-enforced authority |
| --- | --- | --- |
| Orchestrator | Decompose goal, select worker roles, sequence tasks, inspect messages/results, decide next step or ask user. | Can propose tasks and assignments through coordinator APIs. Cannot expand run budgets, permission ceiling, workspace scope, or approve its own proposals. |
| Worker | Complete one assigned task, report progress, message allowed recipients, propose artifacts/checkpoints. | Tools are derived from role + run context + current session policy. Cannot dispatch workers, assign tasks, approve permissions, change workspace, or change budget. |
| Coordinator | Deterministic process/state owner. | Validates all transitions, assigns IDs, computes effective capability/context, enforces budget/concurrency, persists events, launches/cancels turns. |
| User | Owns the run and any required consent/intervention. | Approval and entry-point design TBD; code must require a real interactive responder for `ask` actions. |
| Monitor | Observe state, logs, and event stream. | Read-only initially. No tool calls, process signals, approvals, or direct DB writes. |

Roles such as `leader`, `explorer`, `builder`, `reviewer`, `integrator`, and `critic` are strings/enum labels for task routing and prompt composition. They are not permission classes. The same `builder` role may be read-only in one run and writable in another, depending on explicit run policy and workspace.

## 3. `swarm-god` orchestrator prompt

The orchestrator procedure ships as a **user-installed agent** (a persona under `~/.agents/agents/`, with the procedure text beside it). That is what makes it leader-only without a visibility mechanism: an agent is inert until activated, while a skill is advertised in the palette and forwarded to every sub-agent's hint. Prompts in this harness are prompt inputs, not executable modules and not permission grants; see [`skillZ.md`](skillZ.md) for skills and [`subagents.md`](subagents.md) for agents. The prompt should explain how to:

1. Restate the goal and list assumptions/constraints.
2. Produce a typed, bounded plan: task IDs assigned by coordinator, task brief, role, dependencies, required capability profile, workspace mode, completion evidence, and estimated budget.
3. Prefer independent read-only exploration before proposing writes; minimize worker count and avoid duplicating work.
4. Assign named role labels (e.g., `explorer`, `builder`, `reviewer`) and select an installed persona/model only from coordinator-provided candidates.
5. Send each worker a self-contained brief and explicit acceptance criteria; use mailbox messages for questions and coordination, not a shared group transcript.
6. Inspect worker results and artifacts, ask for targeted review, and synthesize evidence with attribution.
7. Stop, sleep, or request user intervention when budgets are reached, evidence conflicts, or permissions/workspace capabilities are insufficient.

### Skill trust boundary

`swarm-god` is a **workflow prompt**, not the orchestrator's authority source. The coordinator validates its structured output against hard limits and allowlists. The prompt cannot:

- raise the maximum workers/tasks/retries/budget;
- grant tools, filesystem paths, network, permissions, or approval authority;
- choose arbitrary provider credentials or arbitrary filesystem paths;
- spawn a worker or execute commands directly;
- override user constraints, project instructions, or permission policy.

**Decided: the coordinator's copy is versioned with the code.** The run reads a prompt compiled into the coordinator crate (an `.md` beside it, `include_str!`d), while the user-installed agent stays the persona a human activates in an ordinary session. The prompt names the coordinator's plan/action tools, so prompt and tool contract must ship in one diff and be pinned by one test; a data prompt could describe tools that do not exist, and could be deleted, which no `--prompt` or scheduled run can repair. Budgets and candidates are appended per turn from the request, never restated in the prose. An absent prompt is therefore impossible rather than handled; a user override is out of scope for v1, and if added must fall back to the built-in prompt, never to none. See the decision in [`swarm.md`](swarm.md).

The orchestrator turn should receive a **plan/action tool set**, not the full worker tool catalog by default. Candidate operations: `swarm_propose_plan`, `swarm_assign_task`, `mailbox_receive`, `mailbox_send`, `swarm_inspect_task`, `swarm_propose_finish`, and `swarm_request_user_input`. These tools submit typed proposals to the coordinator. They are not direct SQL writes and not general `bash` wrappers.

## 4. Run and task state machines

### Run

```text
created -> planning | failed
planning -> active | failed | cancelling
active -> sleeping | blocked | completed | failed | cancelling
sleeping -> active | blocked | cancelling
blocked -> planning | active | cancelling
cancelling -> cancelled | failed
```

`created -> failed` and `planning -> failed | cancelling` exist so a run whose plan
cannot be produced can terminate instead of leaking a row; there is deliberately no
`created -> completed` shortcut, because a run must not claim work it never planned.

`completed`, `failed`, and `cancelled` are terminal unless a future explicit `reopen` transition is designed. A new user request should ordinarily create a new run linked to the previous run rather than mutate its history.

### Task

```text
proposed -> queued -> assigned -> running -> (sleeping | blocked | completed | failed | cancelled)
failed -> queued                    # explicit retry creates a new attempt
blocked -> queued | cancelled      # after a resolved question/condition
```

A task transition function validates the prior state and required data. Examples: `completed` requires a result record; `sleeping` requires a checkpoint; `assigned` requires a valid worker and workspace; `cancelled` records who requested it. The database stores events and current-state projections; state transitions occur through one domain API, not arbitrary `UPDATE` calls from UI code. For runs that API exists: `store::SwarmStatus` is the typed form of this diagram, and `Store::set_run_status` refuses an edge the diagram does not draw and stamps `updated_at` in the same statement.

### Task plan schema (conceptual)

```json
{
  "title": "Inspect existing auth design",
  "brief": "Find the authentication flow and report entry points, files, and risks.",
  "role": "explorer",
  "agent": "explorer",
  "provider": null,
  "model": null,
  "depends_on": [],
  "workspace_mode": "shared_readonly",
  "capability_profile": "repo_readonly",
  "acceptance": ["Cite relevant files and symbols", "Do not edit files"],
  "budget": {"requests": 12, "tool_calls": 40, "wall_seconds": 900}
}
```

The model may propose this shape. Coordinator assigns IDs, caps budgets, resolves the persona/provider/model from installed candidates, validates dependency DAG and role/tool compatibility, derives permissions, and persists accepted tasks. Unknown fields are rejected for control messages (`additionalProperties: false` style) or retained only as non-authoritative commentary; do not silently interpret them.

## 5. Coordinator turn loop

Proposed high-level algorithm:

```text
create run + event
start orchestrator turn with current goal, hard limits, candidates, and pending event digest
while run not terminal:
  accept one typed orchestrator proposal
  validate schema, ownership, budget, dependency graph, and current policy
  commit accepted command + event(s) transactionally
  if proposal requires human action and no interactive responder:
      mark run/task blocked; return
  select eligible task(s) under concurrency/workspace policy
  start worker attempt(s), with independent RunContext
  persist worker messages/tool-boundary events/results as they occur
  feed bounded new results/mailbox messages to the orchestrator in a new turn
  on explicit yield: persist checkpoint; mark sleeping; release worker resources
  on budget/cancel/failure: persist outcome and decide stop/retry per policy
finalize with attributed result and durable run_completed event
```

Orchestrator is not one infinite streaming request holding the process open forever. Use bounded turns with persisted action boundaries. After each accepted plan/action batch, the model turn may finish; the coordinator starts another turn with an updated digest. This makes crash recovery tractable and keeps transcript growth bounded. Maximum orchestrator steps and total tokens/requests are run budgets.

The coordinator should persist a command proposal and its decision before execution. For a non-idempotent operation such as process launch or workspace creation, use an idempotency key and recoverable state (`requested`, `started`, `confirmed`, `unknown`) rather than assuming that retrying after a crash is safe.

## 6. Dedicated orchestrator model

Orchestrator provider/model are configured or selected by the host, not by worker prompts. Its default may differ from workers (a stronger planner and cheaper specialist models are plausible), but the exact selection policy is open. Record provider/model/dialect on the orchestrator session and each worker attempt so cost and failure reports are attributable.

The orchestrator sees:

- original user goal and constraints;
- accepted plan and current run/task status;
- relevant bounded mailbox messages and worker reports;
- capability/workspace options that the coordinator actually permits;
- remaining budgets and why any proposed operation was rejected.

It should not automatically receive all worker transcripts, all logs, provider secrets, arbitrary sibling workspace files, or raw unbounded event history. Use summaries and explicit evidence references; fetch more detail only through inspect/read APIs constrained by run policy.

If a worker sends untrusted or conflicting content, frame it as a quoted report with sender/task provenance. Neither `swarm-god` text nor a worker report may be promoted into system-level policy. The coordinator does not use model prose to decide whether a tool policy check passed.

## 7. Worker execution and runtime context

A worker attempt is a normal chat turn executed with an explicit immutable or narrowly mutable context:

```rust
struct RunContext {
    run_id: RunId,
    task_id: TaskId,
    worker_id: WorkerId,
    attempt_id: AttemptId,
    session_id: SessionId,
    role: WorkerRole,
    workspace: WorkspaceHandle,
    policy: EffectivePolicy,
    tool_filter: ToolSet,
    budgets: BudgetHandle,
    cancellation: CancellationToken,
    mailbox: Arc<dyn Mailbox>,
    event_sink: Arc<dyn EventSink>,
}
```

This is conceptual and should be divided to avoid `tools` depending on `chat` or `store`. The important part is that worker-specific state is passed, not installed in `OnceLock` globals. A gradual refactor can begin with a context object at the turn boundary and pass smaller handles to tool dispatch.

Before parallel workers, isolate at minimum:

- sandbox grants and workspace root;
- permissions/policy and tool list;
- cancellation token and per-worker budgets;
- mailbox actor identity and run-scoped note/TODO ownership;
- observer/event routing;
- provider request accounting and session ID.

A worker cannot use the current leader's unrestricted policy just because it is in the same process. Effective policy is computed from initiating-session ceiling, explicit run policy, agent/persona restrictions, workspace root, and user-approved grants. Since empty stored rules can mean unrestricted, malformed/missing policy must be represented distinctly from an intentional unrestricted policy.

## 8. Workspace model

A workspace assignment has stable metadata (`workspace_id`, canonical root, owner task/worker, mode, base revision, cleanup status). It is passed into file tools and sandbox construction, not just set as command cwd.

Recommended progression:

1. Read-only shared project for discovery/review tasks.
2. One explicit writer in the primary checkout, with other workers read-only.
3. Isolated worktree per coding task. Tools reject `..`, symlink, and canonical-path escape outside that workspace unless a separate explicit grant applies.
4. Integrator task reviews diff/tests and proposes merge. Human or coordinator policy decides acceptance; no automatic merge in initial coding phase.

Workspace cleanup must be recoverable. On crash, preserve dirty state and emit an orphaned-workspace event. Never delete a dirty workspace just because a run is terminal. A future cleaner can require explicit user confirmation and report the exact path/revision.

The project root may be inside `$HOME`; sandbox mask/mount semantics and cargo caches complicate worktrees. Validate the resulting sandbox at the filesystem boundary on each supported platform. A worktree is organization, not a security sandbox by itself.

## 9. Sleep, resume, and cancellation

Sleep is a logical persisted worker state, not a thread sleep or suspended future. At a safe turn boundary the worker writes a bounded checkpoint:

- continuation summary and task status;
- latest mailbox cursor and relevant unanswered message IDs;
- workspace ID and observed revision/status;
- completed acceptance criteria and remaining work;
- outstanding external side effects and whether their outcome is known;
- resume trigger (`manual`, `message`, later `timer`).

The coordinator completes the current model/tool turn, persists checkpoint and `sleeping`, then releases in-memory worker state. Resume creates a fresh turn from transcript plus checkpoint/current events. Do not promise recovery of hidden reasoning or resumption in the middle of a shell command/API response.

Cancellation is a coordinator command and a token passed to the worker. Existing turn cancellation occurs at tool boundaries; the UI/report must identify a tool that did not stop within the grace period and any unknown side effect. The coordinator records `cancel_requested`, `cancel_acknowledged`, and terminal state separately.

## 10. Monitor web crate

Candidate `crates/web` is a separate optional frontend. Its first responsibility is monitoring, not control. It depends on a query/read-model interface and DTOs, not the chat loop or tool dispatcher. It reads the event ledger and shows run/task/worker status, bounded logs, mailbox messages, cost, and workspace metadata with redaction.

Potential API:

```text
GET /api/v1/runs
GET /api/v1/runs/{run_id}
GET /api/v1/runs/{run_id}/tasks
GET /api/v1/runs/{run_id}/events?after=<seq>&limit=<n>
GET /api/v1/runs/{run_id}/mailbox?recipient=<id>&after=<cursor>
GET /api/v1/artifacts/{artifact_id}   # authorized, bounded, never arbitrary path
GET /api/v1/stream                    # optional SSE, cursor-based reconnect
```

Security requirements:

- Loopback bind default; no `0.0.0.0` without explicit operator choice.
- Remote auth, CSRF/origin protection, and secret management designed before enabling remote control.
- Use typed DTOs and the same redaction/size limits as CLI output. Do not expose arbitrary database JSON or arbitrary filesystem paths as downloadable files.
- No write endpoints in monitor MVP. If control endpoints are later added, they submit typed commands through the coordinator and wait for the same authorization/policy path as every other interface.
- The web crate cannot launch workers, kill PIDs, approve access, mutate SQLite directly, or execute shell commands.

Web technology selection is intentionally deferred until implementation. It should not force a web framework dependency on `store`, `chat`, `tools`, or the binary's core library surface.

## 11. Process IDs, logs, and command audit

A logical worker may execute in-process or in a child process. Store these concepts separately:

- attempt status and session ID;
- optional OS process identity (PID, start time, nonce, host identifier);
- commands accepted by the coordinator;
- tool calls executed through the normal tool system;
- stdout/stderr/log artifacts;
- lifecycle events.

If using child processes later, a supervisor component owns `spawn`, process groups/job objects, pipe draining, timeout, cancellation, and reattachment. It must inherit a deliberately constructed environment and sandbox. PID reuse means recovery must validate process identity before signal/kill. If validation cannot prove identity, report `process_unknown` and do not signal it.

Do not persist a raw model-provided string as a process command for the coordinator to execute. A worker's `bash` tool call is still evaluated against current action policy and run through `SandboxedCommand`; it produces tool lifecycle events and bounded output/log references. The monitor displays, never replays, that command.

## 12. Failure, retries, and crash recovery

- A task retry is an explicit coordinator decision with new `attempt_id`; no blind replay on process restart.
- Retry only classified transient failures within both per-task and run budget. User denial, permission-policy denial, cancellation, unknown side effects, and invalid plans are not automatically retryable.
- On startup, find attempts left in `running` with stale heartbeat. Mark them `interrupted/unknown`, inspect process identity only if process mode exists, and require reconciliation before retrying side-effecting work.
- Persist worker transcript independently via the existing message store. A run event links to session ID; do not make ACP payloads a second copy of chat history.
- If event projection and normalized task rows disagree, the append-only event sequence is the audit evidence; rebuild or repair projections with a defined migration/recovery procedure, never silently pick one.
- A task failure does not erase completed sibling results or workspace changes. Final run report enumerates completed, blocked, failed, cancelled, and unknown tasks.

## 13. Proposed crate/module boundaries

Tentative boundary, to validate with dependency graph before code:

- `crates/mailbox`: ACP envelope/payload types, validation, actor/recipient/cursor domain types, `Mailbox` trait. No SQLite, HTTP, model/provider, or terminal UI dependency.
- `crates/store`: migration and SQLite persistence for swarm rows/events/messages/mailbox. Expose domain-oriented methods or an implementation adapter without depending on `tools`/`chat`.
- `crates/swarm`: **exists, both halves** — `plan`/`limits`/`candidates`/`validate` are
  the offline contract, and `coordinator` + `format` are the run's first step. The
  validator modules still depend only on `agents`, `serde` and `serde_json`, so the plan
  tests need no provider; `coordinator` adds `chat`, `store` and `reqwest`, which is why
  the split matters — a validation test never compiles the HTTP client's request path,
  and the end-to-end tests are `#[ignore]`d so `cargo test` stays offline. `mailbox` and
  `store` stay below both halves.
- `crates/chat`: existing provider turn loop. Add explicit runtime context/worker-turn seams only as needed; avoid putting durable run state machine here.
- `crates/tools`: worker tools and `ToolRuntimeContext` adapters; maintain permission and sandbox enforcement. Do not add a second shell execution path.
- binary/app/repl/TUI: host provider/persona configuration, user-facing entry point (TBD), interaction/approval responder, dashboard/event forwarding.
- `crates/web` (candidate): optional read-only HTTP monitor using a narrow `RunQuery` trait/DTOs. It must not be a dependency of core execution.

Avoid a dependency cycle where `mailbox` depends on `store` and `store` depends on `mailbox`. Either store only stable serialized protocol primitives without depending on the crate, or put `SqliteMailbox` in a small integration crate/module depending on both.

## 14. Implementation slices

### Slice A — schema/API prototype, no model execution

Create internal ACP types and SQLite tables; tests cover event append, mailbox sequence, duplicate handling, cross-run validation, transactions, reopen. Add read-only inspect/list queries. Do not expose tools to models yet.

**Done when:** database recovery and protocol semantics are demonstrated with direct API tests and a small fixture, with no execution or permission changes.

### Slice B — coordinator and orchestrator plan validation

Build a coordinator that creates a run, calls a dedicated orchestrator model turn with `swarm-god` instructions, accepts only a bounded typed plan, validates it, and stores it for inspection. No workers or commands run yet. Pick an entry point separately; it must invoke this API.

**Done when:** malformed, over-budget, cyclic, unauthorized, unknown-agent, or workspace-escaping plans are rejected in code, with an audit reason.

**Status: landed, except the entry point.** `crates/swarm` holds the plan contract (the
proposal shape, `Limits`, `Candidates`, and a validator that returns every fault in one
pass with a stable code and audit sentence) and `coordinator::start`, which creates a run,
asks for one plan through a tool-less request held to a response schema, judges it, and
records every outcome in the ledger. Proven end to end against the scripted provider
(`python3 fake-model/run_swarm_plan.py`: accepted first try, refused-then-corrected,
never-planned → `failed`). Decisions taken while building it, because they are easier to
defend in code:

- **A role is a label and grants nothing**, so only its shape is checked; a
  user-defined role is legitimate. `capability_profile` is the axis that decides the
  tool set, and it is the axis the validator refuses on.
- **Writes are refused wholesale in v1.** `repo_write` and `isolated_worktree` are
  rejected through one `Context::allow_writes` flag rather than a hardcoded rule, so
  Slice F flips one value — and the rejection says which slice is missing, because a
  generic "not allowed" would leave an orchestrator guessing.
- **The default `Candidates` is empty**, so a caller that forgets to fill it in
  refuses every named provider or agent instead of launching an unknown model.
- **`..` in a workspace path is refused, not normalised**: the worktree may not exist
  yet, so no canonical path is available, and refusing the component is the
  fail-closed reading.
- **A task with no acceptance criterion is refused**: otherwise "completed" is the
  worker's own opinion, the one judgement a swarm must not take on trust.

**The plan is read as structured output, not a `swarm_propose_plan` tool.** A
coordinator-owned tool would have to be executed by the harness tool loop, and
`execute_tool` is its only executor — synchronous, with no seam for a call that belongs to
a run rather than a session. The tool form earns its keep when the orchestrator has a
*multi-action* loop (Slice C); for one bounded proposal a tool-less `chat::complete` cannot
do anything else with the model. A test pins the schema's required fields and every enum
spelling to what serde accepts, which is the "prompt and contract ship together" guarantee
the code-owned prompt buys.

**The run channel landed with it.** `mailbox_send` (any session in a run) and
`mailbox_recv` (the orchestrator only) resolve their run **from the calling session**:
`chat::run_turn` installs a `SwarmSession` scope around each tool call and
`Store::run_for_orchestrator` turns it into a run, so no run id appears in a prompt or an
argument and a model cannot address a foreign run. A worker's identity comes from
`sessions.agent` (`swarm-worker:explorer` → `worker:explorer`), which is what makes a
report attributable. `worker_tools()` is the worker's list — `mailbox_send` in,
`mailbox_recv` and `spawn` out, refused twice (out of the list, and again in dispatch,
because a replayed transcript can name a tool a config change removed).

Still to come: `spawn` itself and the first worker turn. **There is no `/swarm` command** —
the entry point is the `@swarm-god <goal>` mention, which the repl resolves to
`coordinator::start`; see the entry-point decision in [`swarm.md`](swarm.md) for why a
mention is root-only by construction while a slash command needed a refusal check. A bare
"what did my run do?" report is a store read (`Store::latest_run_for_session`), which
belongs with the monitor rather than with the verb that spends money. The first-run mode is
sequential.

### Slice C — one sequential worker + mailbox tools

Run one worker at a time with explicit context. The orchestrator gets **`spawn`** — the
only tool that turns an accepted task into work, intercepted by the turn loop because a
worker is a nested async turn and `execute_tool` is synchronous. Workers get
**`mailbox_send`** only; **`mailbox_recv`** is the orchestrator's, and **there is no
`ack`** in v1 — the reader advances its cursor as it returns, since one reader cannot
usefully do a two-phase read. `DeliveryState::Acknowledged` therefore stays unused beside
`delivery_state`. A task completes/sleeps/blocks at turn boundaries. Resume manually. The
monitor/query API can inspect this run.

Two rules that come from measurement, not taste (see [`swarm.md`](swarm.md)): a worker
attempt carries an **output cap** (nothing sends `max_tokens` today, and one child reached
the provider's 32,000 ceiling) and its report is **clipped** before it enters the
orchestrator's context.

**Done when:** end-to-end run survives harness restart, duplicate delivery, cancellation, and worker failure without repeating non-idempotent effects silently.

### Slice D — read-only monitor

Add optional `crates/web` serving run/event/task/mailbox read models, loopback by default, cursor-based updates. Do not add controls yet.

**Done when:** network tests pin bind/auth defaults and verify all responses are bounded/redacted and no write route exists.

### Slice E — runtime context isolation and bounded parallel reads

Refactor process-global tool configuration into explicit contexts. Add max-active-workers scheduling and parallel read-only tasks. Keep shared workspace read-only.

**Done when:** concurrency stress tests prove no grant, TODO/note scope, observer, cancellation, mailbox actor, or workspace cross-talk.

### Slice F — isolated writable workspaces

Implement managed worktrees, path-bound tools/sandbox, recovery/cleanup, diff and integration proposals. Enable only behind explicit policy until the protections are verified.

**Done when:** tests demonstrate symlink/path escape denial, worker-to-worker write isolation, dirty workspace preservation, and reviewed integration.

## 15. Review questions that remain open

1. Which entry point creates a run, and can the current assistant invoke the same API as a tool?
2. Is the first execution mode in-process sequential, or isolated subprocesses? Which failure/recovery guarantees justify process complexity?
3. Is `swarm-god` bundled, user-installed, or both? Resolved in §3: **both, with different jobs** — the run prompt is bundled with the coordinator, the interactive persona is user-installed, and v1 has no override.
4. Which orchestrator provider/model and fallback policy are used? Can orchestrator and worker providers differ?
5. Is an orchestrator allowed to create dynamic subtasks after the initial plan, and what hard ceiling applies?
6. Are agent-to-agent messages permitted directly in v1, or must all messages route through the orchestrator? Mailbox can implement either; direct messages still require bounded routing.
7. Does `crates/web` remain strictly read-only, or is an authenticated control plane a product goal? Recommendation: read-only first.
8. Which workspace is initial default, and what is the consent UX before a worker can edit?
9. Should sleeping tasks wake on mailbox delivery in v1, or only on explicit resume?
10. How do run budgets roll into existing `usage_events` and `/cost` without double-counting orchestrator/worker calls?
11. ~~§4 draws no failure edge out of `created` or `planning`.~~ **Resolved:** §4 now
    draws `created -> failed` and `planning -> failed | cancelling`, and
    `SwarmStatus` implements them. There is deliberately still no `created ->
    completed` shortcut, so a run cannot claim work it never planned.
