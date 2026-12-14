# Internal ACP and mailbox design

**Status: technical proposal.** ACP here means the swarm's **internal Agent Communication Protocol**, not the editor-facing Agent Client Protocol. It is a typed application protocol, persisted in this harness's SQLite database and exposed to agents as mailbox tools. It is not a network wire protocol in v1.

## 1. Responsibility split

Keep these three concepts separate:

1. **Events** are the append-only audit and lifecycle history: run created, task assigned, worker started, message delivered, worker slept, command requested, approval blocked, etc. Events record facts and decisions. They are not executable commands.
2. **Mailbox messages** are durable agent-to-agent or agent-to-orchestrator payloads. They may request a state transition, but only the coordinator validates and performs it.
3. **Commands** are validated coordinator requests (dispatch, cancel, wake, approve, reject, close). Commands are not arbitrary shell strings. A command is only actionable when its actor is authorized, preconditions hold, and the run's policy allows it.

A future monitor reads event and message projections. It must not receive an unrestricted write channel. A shell/process supervisor is also separate: it may manage OS processes if a later execution mode needs that, but no process is launched because a row contains a `command` string.

## 2. IDs and identity model

Use opaque UUIDv7 text identifiers unless a later storage benchmark justifies integer keys:

- `run_id`: one user-requested swarm operation.
- `task_id`: one planned unit of work.
- `worker_id`: logical worker identity within a run. Example: the worker assigned role `explorer` for task 1.
- `attempt_id`: one execution attempt for a task. Retries get a new attempt ID; do not reuse an attempt's mailbox cursor or session.
- `session_id`: existing chat transcript session for a worker/orchestrator turn.
- `message_id` / `event_id`: immutable record identifiers.
- `process_id`: optional OS process identity, **not** the worker ID. Store PID plus process start time and host/process-run nonce if a spawned-process mode is implemented; PIDs are reused and are not durable identities.

Role labels (`leader`, `explorer`, `builder`, `reviewer`) are descriptive routing metadata, not authority. Actor identity comes from the coordinator/runtime context, never from a string the model writes in its payload. The orchestrator itself is a run-owned actor, not necessarily an ordinary worker task.

## 3. ACP envelope

Represent ACP as versioned Rust enums/structs with explicit serde tags. Persist a validated envelope and typed payload, rather than accepting arbitrary JSON as a command.

Conceptual envelope:

```json
{
  "protocol": "internal-acp",
  "version": 1,
  "message_id": "uuidv7",
  "run_id": "uuidv7",
  "task_id": "uuidv7-or-null",
  "worker_id": "uuidv7-or-null",
  "attempt_id": "uuidv7-or-null",
  "sender": {"kind": "worker", "id": "uuidv7", "session_id": "uuidv7"},
  "recipient": {"kind": "worker", "id": "uuidv7"},
  "kind": "question",
  "correlation_id": "uuidv7-or-null",
  "created_at": "UTC timestamp",
  "payload": {"text": "..."}
}
```

Treat this as the logical shape, not a commitment to JSON column layout. IDs, sender/recipient, timestamps, and sequence are indexed columns; payload is a small validated JSON object. Large content is an artifact reference, not an inline blob.

Required envelope invariants:

- `run_id` is mandatory and all referenced task/worker/attempt rows must belong to it.
- Sender identity is injected by the runtime; agents cannot choose or impersonate it.
- Recipient is a specific worker, orchestrator, or user-facing coordinator. No broadcast in v1. A later task-group recipient must expand to a bounded, explicit recipient set and be auditable.
- `message_id` is unique. Re-submission with the same ID returns the original receipt/result; it must not enqueue a second message.
- `correlation_id` links a reply to a question/request. It is not an authorization token.
- `version` is checked before dispatch. Unknown payload versions are rejected or retained as inert opaque data; unknown control semantics are never guessed.
- Payloads have per-kind schemas, maximum encoded size, string/array limits, and validation. Never parse a free-form payload into shell syntax or policy rules.

### Initial message kinds

Keep the first protocol intentionally small:

| Kind | Sender → recipient | Purpose |
| --- | --- | --- |
| `task_assignment` | orchestrator → worker | Immutable task brief, constraints, workspace reference, and declared budget. |
| `status` | worker/orchestrator → orchestrator/monitor | Structured progress (`started`, `progress`, `sleeping`, `completed`, `failed`, `blocked`) and a bounded note. |
| `message` | worker ↔ worker/orchestrator | Context or findings; not a lifecycle transition by itself. |
| `question` | worker → orchestrator | Ask for clarification. Orchestrator may answer from task context or create a user-visible blocked question. |
| `artifact_proposal` | worker → orchestrator | Reference to a file/diff/report with workspace ID and digest. It proposes; it does not merge or accept. |
| `checkpoint` | worker → coordinator | Bounded continuation summary plus durable cursor and workspace revision. |
| `result` | worker → orchestrator | Structured outcome, evidence references, and caveats. |
| `cancel_request` | coordinator → worker | Cooperative cancellation request at a safe boundary. |
| `receipt` | mailbox/coordinator → sender | Accepted, rejected, or deduplicated delivery outcome. |

Do not include `approve` as an agent-sendable kind. Approval is a coordinator/user command with an authenticated interactive responder and an explicit audit event. Similarly, `task_assignment` is coordinator-authored; workers cannot assign arbitrary work to peers in v1.

## 4. Delivery and ordering

Use **durable at-least-once delivery with idempotent consumers**:

1. Insert the message and its `message_accepted` event in one SQLite transaction.
2. Return success only after commit.
3. Mark it delivered/consumed in a separate transaction when the recipient runtime accepts it; record the recipient's durable cursor.
4. If the coordinator crashes after receipt but before handling, the message remains pending and is retried. Handler effects must be idempotent using `message_id` or a dedupe key.
5. Do not claim exactly-once behavior for tools, process launches, HTTP requests, or filesystem effects. For operations whose completion cannot be proven after a crash, record `outcome_unknown` and require reconciliation.

Ordering guarantee in v1: monotonic sequence per `(run_id, recipient)` mailbox. Use a transaction to allocate sequence and insert. Do not require a global order across all workers. The coordinator serializes state transitions per run (single logical writer); workers may append messages concurrently after runtime isolation is implemented.

A message is not silently deleted on read. Readers request messages after a cursor; acknowledgement advances recipient state, while the original event/message remains available for audit according to retention policy. Retention/compaction is a later policy, never an implicit delete-on-read.

## 5. Proposed SQLite schema

The current `store` crate owns SQLite and append-only numbered migrations. Add a new migration (next version at implementation time; check `migrate.rs` then) rather than editing an applied migration. Proposed normalized tables:

### `swarm_runs`

```sql
CREATE TABLE swarm_runs (
  id TEXT PRIMARY KEY,
  owner_session_id TEXT NOT NULL DEFAULT '',
  project_root TEXT NOT NULL,
  orchestrator_session_id TEXT NOT NULL DEFAULT '',
  status TEXT NOT NULL,             -- planning|active|sleeping|blocked|completed|failed|cancelled
  protocol_version INTEGER NOT NULL,
  plan_json TEXT NOT NULL DEFAULT '{}',
  policy_snapshot_json TEXT NOT NULL,
  budgets_json TEXT NOT NULL DEFAULT '{}',
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);
CREATE INDEX idx_swarm_runs_status_updated ON swarm_runs(status, updated_at);
```

`policy_snapshot_json` is an auditable description/hash and is **not** automatically re-applied as authorization on resume. Resume revalidates current policy; if the effective policy changed, report it and require the chosen reauthorization/replanning behavior. This avoids a stale snapshot becoming a durable permission grant.

### `swarm_tasks`

```sql
CREATE TABLE swarm_tasks (
  id TEXT PRIMARY KEY,
  run_id TEXT NOT NULL REFERENCES swarm_runs(id) ON DELETE CASCADE,
  parent_task_id TEXT NOT NULL DEFAULT '',
  title TEXT NOT NULL,
  brief TEXT NOT NULL,
  role TEXT NOT NULL,                 -- explorer, builder, reviewer, etc.; descriptive only
  status TEXT NOT NULL,               -- queued|assigned|running|sleeping|blocked|completed|failed|cancelled
  depends_on_json TEXT NOT NULL DEFAULT '[]',
  workspace_id TEXT NOT NULL DEFAULT '',
  retry_limit INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);
CREATE INDEX idx_swarm_tasks_run_status ON swarm_tasks(run_id, status);
```

Validate dependency references and cycles in the domain layer before insert. Avoid using SQL JSON operations as the only enforcement of task structure.

### `swarm_workers` and `swarm_attempts`

`swarm_workers` stores logical identity (`id`, `run_id`, `role`, `agent_name`, `created_at`). `swarm_attempts` stores each execution attempt (`id`, `run_id`, `task_id`, `worker_id`, `session_id`, `status`, `process_id nullable`, `process_started_at nullable`, `heartbeat_at nullable`, `started_at`, `ended_at`, `failure_json`, `checkpoint_json`). Add uniqueness/foreign-key constraints for run/task consistency where SQLite can express them; validate composite ownership in APIs as well.

Do not store a PID as the durable handle for a worker. In-process async tasks have no meaningful OS PID of their own; a process-mode worker can store PID plus start-time/nonce only for monitoring/recovery hints. After restart, verify that identity before signalling anything. Never kill a process based on a stale PID alone.

### `swarm_events`

```sql
CREATE TABLE swarm_events (
  id TEXT PRIMARY KEY,
  run_id TEXT NOT NULL REFERENCES swarm_runs(id) ON DELETE CASCADE,
  seq INTEGER NOT NULL,
  task_id TEXT NOT NULL DEFAULT '',
  worker_id TEXT NOT NULL DEFAULT '',
  attempt_id TEXT NOT NULL DEFAULT '',
  actor_kind TEXT NOT NULL,           -- user|orchestrator|worker|coordinator|system
  actor_id TEXT NOT NULL DEFAULT '',
  event_type TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  UNIQUE(run_id, seq)
);
CREATE INDEX idx_swarm_events_run_seq ON swarm_events(run_id, seq);
CREATE INDEX idx_swarm_events_task_seq ON swarm_events(task_id, seq);
```

Events describe facts (`run_created`, `plan_proposed`, `task_assigned`, `worker_started`, `message_accepted`, `tool_started`, `tool_finished`, `worker_sleeping`, `approval_blocked`, `worker_resumed`, `task_completed`, `run_cancelled`). They are append-only through the store API. Do not put every token delta in this table: streaming belongs to ephemeral monitor delivery and/or bounded logs, while durable events capture meaningful lifecycle and tool boundaries.

### `swarm_messages` and `swarm_mailbox_cursors`

`swarm_messages` stores envelope columns plus `payload_json`, `recipient_seq`, `delivery_state`, and optional `correlation_id`. Unique `(run_id, message_id)` enforces producer idempotency; unique `(run_id, recipient_kind, recipient_id, recipient_seq)` enforces mailbox order. Index `(run_id, recipient_kind, recipient_id, delivery_state, recipient_seq)` for pending reads. `swarm_mailbox_cursors` stores each recipient's acknowledged cursor and update time. Messages also produce event rows in the same transaction so the monitor's event timeline includes communication.

**`delivery_state` is reserved, not live.** Implemented delivery is cursor-based: a reader asks for `recipient_seq > cursor` and `acknowledge` advances `swarm_mailbox_cursors`, so `send` does not write the column and nothing transitions it — it holds the schema default `pending` for every row. It is kept because the column, its index, and the `DeliveryState` type already exist and a transition pass (`delivered`/`consumed`/`failed` per attempt) would otherwise need a migration. Until that pass lands, do not read it as truth: a `pending` message may have been received and acknowledged many times.

Do not duplicate provider transcripts in ACP. The message points to `session_id` and optional `message_seq` when evidence is a transcript message; task results carry a compact summary plus artifact references.

### `swarm_workspaces` (metadata only)

Record workspace ID, run/task/worker owner, canonical path, kind (`shared_readonly`, `checkout`, `git_worktree`), base revision, current revision if known, lifecycle state, and dirty/cleanup status. Database metadata does not implement filesystem isolation: sandbox/file-tool roots must enforce the canonical path.

### Logs and artifacts

Do not use one huge `events` table as an unbounded stdout/stderr store. Tool output already has bounded model-facing output, but complete process logs may be larger. Use an artifact/log file store with size caps, digest, workspace/run ownership, and a database reference; protect it with the same path policy and cleanup rules. Persist structured `tool_started`/`tool_finished` events with tool name, redacted/bounded arguments summary, exit status, timestamps, and log artifact reference. Never record secrets or full environment dumps.

## 6. Mailbox crate API and dependency boundary

A candidate crate `crates/mailbox` owns ACP types, validation, recipient routing abstractions, and the agent-facing mailbox tool contract. It should not own SQLite connections or provider requests.

Suggested boundary:

```rust
pub trait Mailbox: Send + Sync {
    fn send(&self, actor: &Actor, message: NewMessage) -> Result<MessageReceipt>;
    fn receive(&self, recipient: &Recipient, after: Cursor, limit: usize)
        -> Result<Vec<Envelope>>;
    fn acknowledge(&self, recipient: &Recipient, through: Cursor) -> Result<()>;
}
```

The exact sync/async boundary should match the current chat turn/tool execution model; do not introduce async into the `tools` crate solely for the design. A store-backed implementation can live in an adapter crate/module that depends on both `mailbox` and `store`, or be provided behind a trait in the coordinator. Avoid a cycle such as `store -> mailbox -> tools -> store`.

An agent-facing tool family could be:

- `mailbox_send`: recipient ID, message kind, bounded body or typed payload, optional `reply_to`.
- `mailbox_receive`: cursor and limit; returns messages addressed to this actor only.
- `mailbox_ack`: acknowledge through a cursor after the runtime has persisted/handled messages.
- `swarm_status`: read current task/run status; no writes.
- optionally `swarm_yield`: submit checkpoint and yield at the next safe turn boundary.

Tools must derive sender and `run_id` from injected runtime context; never accept those as model-controlled arguments. The runtime validates the recipient against the same run and allowed routing policy. `mailbox_send` cannot send `task_assignment`, `approve`, `cancel`, or other coordinator-only control messages. Tool availability is filtered by role and current lifecycle; a prompt-only prohibition is insufficient.

## 7. Agent messaging behavior

Messages are notifications, not direct nested model calls. A worker sends a message, the mailbox persists it, and the coordinator decides whether/when the recipient wakes. This prevents a worker from recursively causing unbounded model calls by messaging another worker.

Initial routing rules:

- Worker can message the orchestrator and named workers in the same run, subject to task/run policy.
- No cross-run addressing; a foreign run ID is rejected.
- No group broadcast; use explicit recipients.
- The coordinator can send assignments, cancellation requests, and wake notifications.
- The coordinator remains the only component that can create tasks, launch attempts, accept artifacts, or finalize the run.
- A worker question may move its task to `blocked` or `sleeping`; the orchestrator prompt decides whether it can answer from available context, while code decides whether a human response is required.
- Messages are untrusted model output. The recipient prompt frames them as quoted data, not system instructions. A message cannot modify permissions, tool lists, model identity, workspace root, or budgets.

## 8. Commands and process supervision

The `events`/`commands` distinction matters for observability and crash recovery:

- **Command proposal**: typed request with `command_id`, actor, target task/worker, command kind and validated arguments. Examples: `dispatch_task`, `wake_worker`, `cancel_worker`, `accept_artifact`, `close_run`.
- **Command decision**: accepted/rejected with reason and state preconditions.
- **Command execution**: coordinator action, with started/completed/failed events. Dispatch should be idempotent on command ID and attempt ID.
- **OS process**: optional execution detail. A process command is never the same thing as a model-proposed shell string. Shell work remains a sandboxed `bash` tool call under current permission checks.

In-process mode: persist attempt started, run a worker turn, persist each completed tool boundary and final result. If the harness exits mid-call, recovery marks the attempt `interrupted/unknown` and requires a fresh attempt after reconciliation. Process mode: a supervisor owns child process creation, pipes, timeouts, signal handling, and process identity validation; the monitor only reads it.

## 9. Monitor (`crates/web`) proposal

A future `crates/web` crate could expose read-only run monitoring:

- `GET /runs`, `GET /runs/{id}`, `GET /runs/{id}/events?after=...`, `GET /runs/{id}/tasks`, and optionally SSE for live updates.
- All queries go through a read-only projection/query API; the web crate does not write SQLite directly, execute shell commands, dispatch workers, or approve requests.
- Bind to loopback only by default. Require explicit configuration for other interfaces and a real authentication/CSRF/origin model before remote access. Redact secrets and cap event/log response sizes.
- Stream durable event cursors plus transient progress notifications. Clients reconnect with `after=seq`; server does not promise delivery of every ephemeral token delta.
- Later, a separate authenticated control API can request coordinator commands. It must pass through the exact same command validation and audit path as CLI/TUI; do not implement privileged side effects in HTTP handlers.

The web monitor is a read model and optional deployment, not a dependency of the protocol, store, or coordinator. No axum/warp/etc dependency should be selected until the monitor is an approved implementation slice.

## 10. Tests and acceptance conditions

Protocol/unit tests:

- version decoding, unknown versions, enum validation, payload caps, malformed IDs, cross-run recipient rejection;
- actor identity cannot be forged from tool arguments;
- duplicate `message_id` returns one receipt and does not allocate a second recipient sequence;
- mailbox ordering/cursor/ack behavior across reopen and retry;
- unauthorized worker cannot send coordinator-only kinds or address another run;
- message payload cannot mutate policy/workspace/budget.

Store tests:

- atomic message plus event insertion; rollback leaves neither;
- per-run event sequence and per-recipient mailbox sequence under concurrent connections;
- idempotent command handling; foreign-key cleanup policy; migrations upgrade a pre-swarm database;
- bounded pagination and no hidden N+1 reads for monitor projections.

Integration tests:

- worker A sends question/message to B; coordinator persists and later wakes B; duplicate delivery does not duplicate handling;
- coordinator restart replays pending mailbox messages without rerunning completed side effects;
- worker output containing prompt injection remains quoted data to recipient and orchestrator;
- monitor can observe but cannot write/dispatch/approve, and loopback/auth configuration is enforced;
- process identity recovery refuses to signal a reused/stale PID.

Acceptance: ACP is auditable, idempotent, bounded, and incapable of granting authority by message. Every delivered message is persisted before acknowledged; every coordinator transition is backed by a validated command and an event.
