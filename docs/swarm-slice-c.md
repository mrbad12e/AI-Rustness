# Swarm — Slice C plan: persistent workers, write scopes, scheduler

**Design record.** For current behavior and limitations, see [Swarm status](swarm.md).
Section 14 compares the implementation with this original plan, which addresses four questions:

| Question | Decision |
| --- | --- |
| Do builders run against one checkout? | **One checkout, per-task write scopes**, compiled into policy rules *and* sandbox mounts. Worktrees stay deferred (Slice F). |
| When may a build/test run? | **Plan-level exclusive marker**: an exclusive task runs only with nothing else running. |
| Four workers on one provider account? | **Queued and visible**: a per-provider in-flight cap, and a `queued` state that names the provider and the cap. |
| Worker lifetime? | **One session per worker role**, reused across that role's tasks, with a *sleep* that is a database row and not a live process. |
| Doc-writer ordering | **`depends_on` on the code tasks**, so it documents what exists. |

The four decisions and the reasoning behind them are in the commit that lands this file.
What follows is what they imply, in the order it has to be built.

---

## 1. Scope

**In:** worker sessions per role, task/attempt rows, a single scheduler loop, write scopes,
sleep/wake, the provider queue, the exclusive marker, the `spawn` tool, the worker turn
with its output cap and report clip, and the `/tmp` isolation each attempt needs. Restart
recovery is in, because Slice C's "done when" is surviving one.

**Out:** worktrees and overlays (Slice F), the monitor web service (Slice D), parallel
*writes* to one subtree (structurally refused, §7), and any second executor — `spawn`,
the scheduler and the CLI all reach the same `start_attempt` function.

---

## 2. What a worker is

A worker is **a session plus a row**, per (run, role):

- `swarm_workers.session_id` names a real `sessions` row: its own system prompt, its own
  history, its own context window. It is the thing that saves re-reading the repository
  when a role takes a second task.
- The worker's **rules** come from the plan's `capability_profile` and the task's write
  scopes, compiled at each attempt (§5, §7) — not copied once at creation. A worker that
  finishes a components task and is then given a docs task must not keep the components
  write scope. The compile also carries the default profile's read shape (bare root,
  absolute subtree, relative `**` behind a `/**` deny) and its
  `permissions::basic_command_rules`, so a task with no named agent is not left unable
  to list the project or run the basic shell commands. When the task names an installed
  agent, that agent file's `permissions` are composed with the orchestrator's denies by
  `permissions::bounded_rules` and become the read/command surface; the capability
  still bounds the offered tools.
- One worker holds at most one task at a time. Two parallel tasks for one role means two
  workers; the coordinator says so rather than interleaving two briefs in one context.

A worker's identity in the mailbox stays `worker:<role>`, which is what
`crates/tools/src/swarm.rs::sender` already derives from `sessions.agent`.

---

## 3. Schema (migration `019_swarm_workers.sql`)

Four new tables. Nothing existing is rewritten — migrations are append-only.

```sql
CREATE TABLE swarm_workers (
    id                 TEXT PRIMARY KEY,
    run_id             TEXT NOT NULL REFERENCES swarm_runs(id) ON DELETE CASCADE,
    role               TEXT NOT NULL,          -- 'builder', 'docs-writer'
    agent              TEXT NOT NULL DEFAULT '',
    provider           TEXT NOT NULL,
    model              TEXT NOT NULL DEFAULT '',
    session_id         TEXT NOT NULL,          -- the durable session
    status             TEXT NOT NULL,          -- queued|idle|running|sleeping|done|failed
    queued_for         TEXT NOT NULL DEFAULT '',  -- provider name while queued
    last_cursor        INTEGER NOT NULL DEFAULT 0,
    created_at, updated_at TEXT NOT NULL,
    UNIQUE (run_id, role, id)                  -- a role may have several workers
);

CREATE TABLE swarm_tasks (
    id                 TEXT PRIMARY KEY,       -- t1, t2 (assigned by the coordinator)
    run_id             TEXT NOT NULL REFERENCES swarm_runs(id) ON DELETE CASCADE,
    plan_index         INTEGER NOT NULL,       -- position in the accepted plan
    title              TEXT NOT NULL,
    brief              TEXT NOT NULL,
    acceptance_json    TEXT NOT NULL,
    role               TEXT NOT NULL DEFAULT '',
    capability         TEXT NOT NULL,
    write_scopes_json  TEXT NOT NULL DEFAULT '[]',
    depends_on_json    TEXT NOT NULL DEFAULT '[]',
    exclusive          INTEGER NOT NULL DEFAULT 0,
    status             TEXT NOT NULL,          -- pending|ready|running|completed|failed|cancelled
    worker_id          TEXT NOT NULL DEFAULT '',
    created_at, updated_at TEXT NOT NULL
);

CREATE TABLE swarm_attempts (
    id                 TEXT PRIMARY KEY,
    run_id             TEXT NOT NULL REFERENCES swarm_runs(id) ON DELETE CASCADE,
    task_id            TEXT NOT NULL REFERENCES swarm_tasks(id) ON DELETE CASCADE,
    worker_id          TEXT NOT NULL,
    session_id         TEXT NOT NULL,
    status             TEXT NOT NULL,          -- running|sleeping|completed|failed|cancelled
    wake_on_json       TEXT NOT NULL DEFAULT '[]', -- task ids, or ['mailbox']
    reason             TEXT NOT NULL DEFAULT '',
    output_chars       INTEGER NOT NULL DEFAULT 0,
    started_at, ended_at TEXT NOT NULL DEFAULT ''
);

CREATE TABLE swarm_provider_slots (            -- the per-provider in-flight cap
    run_id             TEXT NOT NULL REFERENCES swarm_runs(id) ON DELETE CASCADE,
    provider           TEXT NOT NULL,
    in_flight          INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (run_id, provider)
);
```

Why a table and not a counter in memory: the cap must survive a restart, and `in_flight`
must be recoverable from the ledger. On open, the coordinator **recomputes** it
(`COUNT(*) FROM swarm_attempts WHERE status = 'running'`) rather than trusting the column —
the column exists so a queued worker can be reasoned about without a scan.

`swarm_runs` gains `plan_json` is **not** needed: the accepted plan is already in the
`plan_accepted` event, and tasks are rows now.

---

## 4. Lifecycle

### Task

```
pending --(deps satisfied, exclusive slot free, provider slot free)--> ready
ready   --(a worker is bound)--> running
running --(attempt completed)--> completed | failed
any     --(run cancelled)--> cancelled
```

`ready` exists so "the plan allows it" and "the runtime started it" are different facts:
a task waiting on the exclusive marker sits in `ready`, visibly, instead of looking stuck.

### Worker

```
queued --(provider slot)--> idle --(task bound)--> running
running --(attempt completed, role has more work)--> sleeping
running --(attempt completed, role has none)--> idle
sleeping --(wake condition)--> idle
any --(run cancelled | task failed terminally)--> done | failed
```

### Sleep is a row, never a process

This is the rule that makes the rest work: **a sleeping worker holds no process, no
suspended future, no goroutine, no VM.** The durable objects are the row, the attempt's
`wake_on` and the session's stored transcript. Concretely:

- the attempt that finished is `status = 'sleeping'` with `wake_on_json` naming what it
  waits for — a task id (a dependency it must re-read), or `["mailbox"]` (the orchestrator
  sent it something);
- the worker row is `sleeping` with `last_cursor`;
- the turn that resumes it is reconstructed from the stored history plus one new user
  message; nothing about the sleep is carried in memory.

Anything that put a worker to sleep by keeping a task alive in the runtime would fail the
restart test, which is the one test Slice C is defined by.

**Why a worker sleeps at all**, given one attempt per task would never need it: a role that
takes a second task keeps its repository reading. `sleeping` is the state that says "this
context is worth resuming" without pretending it is running. A worker whose role has no
further planned task goes `idle` and, at the run's end, `done` — it is not kept for a
hypothetical future.

### Wake conditions (the coordinator's job, not the model's)

| `wake_on` | Woken when |
| --- | --- |
| `["mailbox"]` | the orchestrator sends a message addressed to `worker:<role>` |
| a task id | that task reaches `completed` |
| a task id | that task reaches `failed` — with the failure, because "wait for it" must not mean "wait forever" |

A wake with a failed dependency resumes the worker with that failure in the prompt and
lets it decide (rework, report, abandon). Silence would be the one outcome that makes a
sleeper look healthy.

**No timeout on sleep.** A run has a wall-clock `Limits` budget; a sleeper is woken by the
budget expiring into a `cancelled` attempt with a reason, not by a per-sleep timeout, which
would multiply by N workers and fire in the wrong order.

---

## 5. The scheduler

**One loop, one writer.** `crates/swarm/src/scheduler.rs` owns every task and worker
transition. `spawn` (the orchestrator's tool) and the run's start-up path call the same
`ensure_worker(run, role)`; neither assigns a task or changes a status. That is the
property that keeps a model's tool call from becoming a second scheduler. A run that has
already ended refuses `spawn`: no scheduler is left to bind the worker, and the model
would otherwise be told a `queued` row will run. Both paths read the orchestrator session
with `Store::load_session_row`, not `load_session`: a `spawn` happens inside the
orchestrator's own turn, and repairing that live transcript would invent results at the
`seq`s the turn is about to write.

Each pass, in this order, so the result is deterministic for the same ledger:

1. recompute `in_flight` per provider;
2. advance tasks whose dependencies are satisfied to `ready`;
3. start `ready` tasks in plan order, subject to:
   - **exclusive**: if the task is exclusive, no other attempt may be `running`; if it is
     not exclusive, no exclusive attempt may be `running`. A blocked task records an event
     naming which attempt holds the slot, so "why is nothing moving" has one answer.
   - **provider cap** `Limits::max_concurrent_per_provider` (default 1: a worker's report
     is worth less than a 429 storm, and a provider account is shared by the whole run);
   - a worker for the role, created if absent (`spawn`);
4. run each started attempt (they may overlap — the loop does not await a turn);
5. handle completions: record events, satisfy dependants, wake sleepers;
6. if nothing is running and nothing can start and nothing is sleeping → finish the run.

Steps 1–3 and 5–6 are synchronous and testable without a provider; only step 4 needs `chat`.
That split is why the scheduler is not part of the turn loop.

**Provider queue is visible.** A worker that cannot start because its provider is at the cap
is `queued` with `queued_for = provider`, and the run records `worker_queued` once (not per
pass). The TUI status line reads `⌁ 2 running · 1 queued (nvidia) · 1 asleep`, because a
hidden queue is indistinguishable from a hang — the same reason the approval band docks
rather than floats.

---

## 6. The worker turn

`crates/swarm/src/worker.rs`. One attempt is one `chat::run_turn` on the worker's session,
with:

- **tool list** `tools::worker_tools(...)` — `mailbox_send` in, `mailbox_recv`/`spawn`/
  `subagent` out. Already implemented and tested. The run channel is kept even when a
  named agent's profile does not mention it: an orchestrator `ask` is not a refusal for a
  worker with no approver, and the profile's explicit denies still win.
- **rules** compiled per attempt from the task's capability and write scopes (§7), written
  onto the attempt's session for the duration and restored after, so a worker cannot keep a
  scope it no longer holds.
- **an output cap** `Limits::max_output_tokens_per_attempt`, sent as `max_tokens` on the
  request. Measured missing: one child reached a provider's 32,000-token ceiling over four
  minutes. A cap turns that into a truncated answer the coordinator can see.
- **a report clip** `Limits::max_report_chars` (default 8,000) applied to the answer before
  it enters the orchestrator's context, with the clip announced in the text. Measured
  missing: a looping child's 16,061-character answer became the leader's input.
- **the attempt's own `/tmp`** (a tmpfs mount per attempt) so two builders writing
  `/tmp/out.json` cannot collide.

A provider that omits `usage` gets no `usage_events` row, unchanged; the attempt row records
`output_chars` either way, so "the cap never fired" and "the provider reported nothing" stay
distinguishable.

---

## 7. Workspace and environment

### Write scopes are one value compiled twice

`CapabilityProfile` becomes `{ capability, write_scopes: Vec<String> }` where
`RepoWrite` with an empty list is a **refusal**, not "all paths" (the fail-closed reading
v1 already takes with `Candidates`).

The value compiles to both surfaces, and the compile is a single function
(`crates/swarm/src/scope.rs::compile`) so the two cannot drift:

| Surface | What it becomes | Why it must be here |
| --- | --- | --- |
| file tools | `Rule` allows for `write_file`/`str_replace` on the scopes, prepended, plus the existing deny-by-default tail | a tool the model calls |
| sandbox | project `--ro-bind`, each scope `--bind`, `/tmp` a private tmpfs | the *shell* bypasses the policy (`allows_bash` reads the command string only) |

```rust
// one compile, two consumers
let plan = scope::compile(task.capability, &task.write_scopes, &run.project_root)?;
let rules = plan.rules();          // -> sessions.permissions for this attempt
let mounts = plan.mounts();        // -> SandboxedCommand's extra binds
```

This is the reason `capability_profile` is typed data and not prose: `src/components/**`
must mean the same thing to `write_file` and to `bash`. A scope that escapes the project
root (`..`, an absolute path outside it, a symlink out) is refused at validation, not
normalised — the worktree may not exist yet, so no canonical path is available.

### The four-worker scenario, concretely

```
t1 builder   write src/components/**   nvidia       (parallel)
t2 builder   write src/routes/**       nvidia-2     (parallel)
t3 builder   write src/services/**     nvidia-3     (parallel)
t4 docs      write docs/**             nvidia-4      depends_on [t1,t2,t3]
t5 verify    exclusive, repo_readonly  nvidia        depends_on [t1,t2,t3,t4]
```

- t1–t3 are disjoint, so they may overlap; the mounts make the disjointness real rather
  than promised.
- t4 starts only when its dependencies complete, so it documents what exists.
- t5 is exclusive: no builder is running when it runs, which is what makes `cargo test`
  meaningful and keeps two builds off one `target/`.
- Provider caps mean three nvidia builders do not all fire at once on one account unless
  the cap is raised; the fourth waits visibly.

### Environment, per attempt

- **env allowlist unchanged**: cleared, then `SANDBOX_ENV` + `LC_*`. A builder never sees a
  provider key; the coordinator makes every request.
- **no network** unless the run is web-capable: `cargo` fetches need network, so a build in
  a sandbox uses a vendored/offline `target` or the task declares `web` — a decision per
  plan, not per command.
- **`CARGO_TARGET_DIR`** per attempt is *not* set. One `target/` plus the exclusive marker
  is the cheaper answer for the same reason worktrees are deferred: duplication costs disk
  and hides the serialization that is real anyway.

---

## 8. Failure, cancellation, restart

- **Attempt failure** → `failed` with a reason; the worker goes `idle` (it may retry on a
  new attempt) and dependants are woken with the failure. A retry is a new attempt row, so
  "this worker failed twice" is readable.
- **Retryable provider failures** are classified by `chat::retry`, not by the scheduler: a
  `429`/`503`/`504` before the first delta is transient (§ the misclassification recorded in
  [`swarm.md`](swarm.md) — fixing it is a prerequisite, not part of this slice) and is
  retried inside the attempt. Only an exhausted retry becomes an attempt failure.
- **Run cancel** → every `running` attempt is cancelled at its next tool boundary (existing
  semantics), every `sleeping` row becomes `cancelled` with a reason, and no wake fires.
- **Restart** → `crates/swarm/src/recover.rs` on coordinator start:
  - `running` attempts with no live process → `failed` (`interrupted before this attempt
    finished`), not retried automatically: a retry can repeat a non-idempotent write, and
    Slice C's "done when" says "without repeating non-idempotent effects silently" — so it
    is a *decision*, surfaced to the orchestrator, not a default.
  - `queued`/`ready` rows recompute their slots from the ledger, so a restart never leaves a
    phantom in-flight count.
  - `sleeping` rows stay sleeping; their wake conditions are rows too.

---

## 9. Observability

New events, all with the payload fields the monitor will need later:

`worker_created`, `worker_queued`, `task_ready`, `attempt_started`, `attempt_completed`,
`attempt_failed`, `attempt_cancelled`, `attempt_sleeping`, `attempt_woken`, `run_finished`.

The TUI status line gains `⌁ running / queued / asleep`, and the TODO pane keeps its
per-owner grouping. `/doctor` gains a swarm line only if a check can fail for a reason a
user can act on — not for information.

---

## 10. Validation added (`crates/swarm/src/validate.rs`)

Static, in the one pass that already collects every fault:

- `write-scope-escape` — a scope that is absolute, contains `..`, or resolves outside the
  project root.
- `conflicting-write-scope` — two tasks whose scopes **overlap** with no transitive
  `depends_on` edge between them. Overlap is a glob-prefix test, and the audit names both
  tasks and the shared path.
- `write-without-scope` — `repo_write` with no scopes, or `repo_readonly` that declares
  scopes.
- `exclusive-with-dependency-order` is **not** a refusal: an exclusive task may depend on
  others and others may depend on it; only concurrency is constrained, at runtime.
- What the validator deliberately does **not** do: check that a docs task names files that
  another task writes. It cannot tell "documents intent" from "documents fiction", and a
  refusal it cannot prove is a rule an orchestrator works around. The coordinator prompt
  says it instead.

---

## 11. Tests

**Offline (no provider):**

- scheduler transitions: dependency ordering, the exclusive marker (both directions), the
  provider cap with a `queued` worker, and "nothing runnable → run finished";
- sleep/wake: a sleeping attempt wakes on the dependency's completion, on its failure, and
  on a mailbox message; a cancelled run wakes nobody;
- recovery: `running` → `failed` with the interruption reason; slots recomputed;
- scope compile: one value → the expected `Rule`s *and* the expected mounts, including the
  escape refusals;
- validation: the three new codes above, in the same one-pass style.

**Hermetic (fake-model):** the whole scenario — three builders on three scripted providers,
one docs worker, one exclusive verify task — asserting the wall-clock overlap of t1–t3,
that t4 started after all three, that no two attempts overlapped t5, and that a worker's
second task reused its session (one session id, two attempts). This is the test that says
the slice works, and it runs with no network.

**Ignored/live:** the same scenario against real providers, keeping the model-admission
rule from [`swarm.md`](swarm.md): a worker model is admitted only after a one-line probe
survives the child framing.

---

## 12. Work breakdown

Each step is one commit, build-clean and test-green on its own.

| # | Commit | Done when |
| --- | --- | --- |
| 1 | `fix(chat)`: a 5xx in-stream before any delta is retryable | the misclassified `504` test exists and passes |
| 2 | `feat(store)`: workers/tasks/attempts/slots + transitions | schema at v19, typed status enums, transition tests |
| 3 | `feat(swarm)`: `scope::compile` + the three validation codes | one value yields rules *and* mounts; escapes refused |
| 4 | `feat(tools)`: write scopes reach the sandbox; `spawn` tool | a `repo_write` task's `bash` can write its scope and nothing else |
| 5 | `feat(swarm)`: the scheduler loop (no provider) | offline transition tests, including exclusive + queue |
| 6 | `feat(swarm)`: the worker turn (cap, clip, per-attempt `/tmp`) | one attempt against the fixture |
| 7 | `feat(swarm)`: sleep/wake + `recover` | restart tests; the hermetic scenario passes |
| 8 | `docs`: this plan's status flipped, `AGENTS.md` crate map | — |

Steps 1–4 are useful without the rest (the retry fix and the write scope are independent
bugs), which is the point of the order: nothing later is a prerequisite for them.

---

## 13. Open questions

1. **`Limits::max_concurrent_per_provider` default**: 1 is the safe reading (one account,
   one queue). Raise per run when the account is known to allow it — or make the plan name
   it, so the number is visible where it is decided.
2. **A worker's second task and stale context**: the session keeps its reading of the
   repository, which is the payoff and the risk (it may hold a file it edited). Does the
   wake prompt restate the task and require re-reading, or trust the context? Lean:
   restate the task, let the policy bounds decide what may be touched.
3. **Exclusive + `depends_on` on a *running* task** (a verify that starts while a later
   builder is still queued): the marker only guards what is running. A run-level "no new
   non-exclusive starts while an exclusive task waits" rule would starve the queue; the
   current plan allows it and the scheduler starts the verify when the queue drains.
4. **Session count**: 4 roles = 4 sessions + 1 orchestrator + 1 owner. `/cost` already
   attributes per session; should `/cost <run>` aggregate a run? That is a `store` query
   (`usage_events` has `session_id`, and workers belong to a run by their row), and it
   belongs with the monitor read model, not the scheduler.

---

## 14. What landed, and where it differs from the plan above

The table compares the original design with the library implementation. See
[Swarm status](swarm.md) for current limitations before relying on these features.

| Plan | Landed | Why |
| --- | --- | --- |
| §1 commit 1: a `5xx` in-stream before any delta is retryable | `chat::stream::PayloadError` keeps a provider error event distinct from an unreadable payload; `payload_failure(err, started)` classifies a `429`/`5xx` as transient **only before the first delta**, and `send_request` now retries a failed *read* through the same `back_off`. `crates/chat/test/payload.rs` pins the misclassified `504`. | The `String` payload error could not say "the provider refused with a status", which is how a streamed `504` became permanent. |
| §2 commit 2: schema at v19, typed status enums | `019_swarm_workers.sql`; `store::swarm_work` with `WorkerStatus`/`TaskStatus`/`AttemptStatus`, transition-checked setters, and `provider_in_flight` recomputed from attempts. `swarm_tasks` is keyed `(run_id, id)`. | A run-local `t1` must not collide across runs, and a status change that skips an edge is a bug the code can catch. |
| §3 commit 3: `scope::compile` + three validation codes | `swarm::scope::compile` returns one `Compiled` with `rules()` and `mounts()`; `write-scope-escape`, `write-without-scope` and `conflicting-write-scope` are in the one-pass validator (`src/components/buttons/**` conflicts with `src/components/**` unless a dependency orders them). `repo_write` is now advertised in the plan schema and `coordinator::start` sets `allow_writes: true`. Worktrees stay refused. | One value compiled twice is the only way `write_file` and `bash` cannot disagree. |
| §7 `CapabilityProfile { capability, write_scopes }` | Two fields on the task (`capability_profile` + `write_scopes`), not one nested object. | The wire shape already had `capability_profile`; a nested object would have invalidated every plan an orchestrator learned to write, for no gain in meaning. |
| §4/§5 `spawn` calls `ensure_worker`, which creates the session | `spawn` writes a **`queued` worker row with no session**; the scheduler's `decide` starts the attempt and `worker::run_attempt` creates the session through the host. | A tool has no credentials and no prompt; the host owns both. `spawn` still cannot assign a task or change a status, which is the property that matters. |
| §4 sleep between a role's tasks | A sleeping attempt is a row with `wake_on`, and `decide` wakes it on a completed or failed dependency, or on a mailbox message. Between two of its own tasks the driver leaves the worker `idle`. | Idle holds no process either, and the attempt-based wake is the one a restart test can prove. |
| §5 step 4: started attempts "may overlap" | `run::drive` executes attempts **one at a time**, in plan order. `decide` still returns the whole batch, and the exclusive marker and provider cap are enforced. | There is no `futures` crate in the offline registry and `Store` is `!Sync`, so a concurrent executor needs its own connection and observer per attempt. It is the next slice's work, not a scheduler change. |
| §6 per-attempt `/tmp` tmpfs | Not added. Every sandboxed command already runs in its own mount namespace with a private `/tmp`. | A per-attempt tmpfs is a `tools::sandbox` change; the collision it prevents needs two attempts running at once, which the driver does not do yet. |
| §9 TUI status line `⌁ running / queued / asleep` | Not added: there is no `/swarm` surface yet (the entry point is `@swarm-god`, which lands with the mention). The events the line will read (`worker_queued`, `attempt_started`, …) are recorded. | A status line with no screen to draw on is not testable. |

New files: `crates/swarm/src/{scope,scheduler,worker,recover,run}.rs`,
`crates/store/src/{swarm_work.rs,migrations/019_swarm_workers.sql}`,
`crates/chat/test/payload.rs`, and `crates/swarm/test/{scope,scheduler,hermetic}.rs`.

The hermetic test (`crates/swarm/test/hermetic.rs`) drives a four-task plan against a
loopback HTTP provider: it asserts dependency ordering from the `attempt_started`
events, that the builder role's two tasks **reused one session**, that a clipped report
says so, and that the run finishes `completed`. It cannot assert wall-clock overlap: the
driver is sequential (see the table).
