# Swarm — technical design index

**Status: design in progress.** Nothing in this document implies that swarm execution exists. The current implementation is synchronous, one-level sub-agent delegation; see [`subagents.md`](subagents.md).

## Decisions captured so far

- **ACP means an internal Agent Communication Protocol.** It is not the editor-facing Agent Client Protocol and does not claim compatibility with an external protocol. Message types and semantics are described in [`mailbox-acp.md`](mailbox-acp.md).
- **The orchestrator is a dedicated model role.** It plans and coordinates a run, while code enforces task state transitions, resource limits, permissions, message routing, and workspace boundaries. It assigns worker roles such as `explorer`, `builder`, `reviewer`, or a user-defined role; role names do not grant capabilities.
- **`swarm-god` is the orchestrator's procedure prompt, shipped as a user-installed agent.** It contains planning and delegation procedure, not trusted policy; its recommendations are validated by the coordinator before execution. It is **not a skill**: a skill is ambient — offered by the `@skill:` palette and named in every sub-agent's hint — whereas an agent is inert until someone activates it, and activating a run coordinator should be a deliberate root action. The prompt lives with the agent definition under `~/.agents/agents/`, not under `.agents/skills/`.
- **Skill visibility is out of scope.** No leader-only skill mechanism (`visibility: root` in front matter, or a per-skill deny in `bounded_rules`) is planned: shipping the procedure as an agent already makes it leader-only, and no non-swarm need has appeared. Revisit only when one does, and then as its own design — a prompt-level warning is not a boundary, so it would need a deny rule, not just an omitted hint.
- **A monitor web crate is a proposed, separate consumer.** It observes run state and logs through read-only APIs; it is not the coordinator and cannot issue commands in the initial version.
- **The user-facing entry point is undecided.** It is intentionally not prescribed here. Whatever entry surface is chosen must call the same coordinator API and must not implement separate execution or permission logic.

## Architecture documents

- [`mailbox-acp.md`](mailbox-acp.md): protocol envelope, message kinds, delivery semantics, SQLite ledger proposal, mailbox API, worker identity, event/log/command separation, and a crate boundary that avoids a `store` dependency cycle.
- [`swarm-architecture.md`](swarm-architecture.md): end-to-end component architecture, dedicated `swarm-god` orchestrator behavior, task/worker lifecycle, workspace and sleep model, monitor API, security invariants, implementation slices, and unresolved choices.

## Baseline and constraints

Today, `subagent` runs one child turn inline and sequentially, writes a normal transcript session, bounds the child's permissions, filters recursion, and returns a report. It does not provide a durable task scheduler, resumable worker state, concurrent execution, or mailbox delivery. Details: [`subagents.md`](subagents.md).

Swarm must account for concrete runtime constraints before enabling concurrency:

- `Store` owns a SQLite connection and is not `Sync`; independent worker operations need independent handles or narrow store APIs.
- Tool and sandbox configuration includes process-wide state; notably, sandbox grants are reset around a turn. Concurrent workers need explicit per-run runtime context before parallel tool execution.
- `sessions.parent_id` and `sessions.agent` are transcript ancestry/display fields, not a task ledger.
- The filesystem sandbox and file tools must enforce workspace roots. Changing only a prompt or subprocess `cwd` does not isolate a worker.
- Existing approval tools require a human responder; worker-to-worker routing cannot turn a blocked approval into consent.

## Decisions still needed

1. **Entry point:** slash command, model tool, CLI subcommand, TUI action, or more than one. Keep undecided; all entry points must delegate to the same API.
2. **Initial run mode:** sequential worker execution or bounded concurrent read-only workers. Parallel writes should wait for isolated workspaces and per-run tool contexts.
3. **Process model:** in-process worker turns first, or separate OS processes. Do not overload a logical worker ID with an OS PID. The architecture doc describes both explicitly.
4. **Orchestrator selection:** fixed configured provider/model versus a separately selected model per run; define fallback behavior and cost attribution.
5. **Workspace policy:** read-only shared checkout, one designated writer, or managed worktree per worker. Git worktrees are a candidate implementation, not part of ACP.
6. **Human interaction:** which decisions require user review; how a blocked run is resumed; unattended behavior must fail closed.
7. **Run retention:** event/message/session/artifact retention, export, and cleanup of abandoned workspaces.
8. **Monitor deployment:** local-only HTTP server and authentication model, or a later remote deployment; no monitor server should bind broadly by default.

## Non-goals for the first protocol increment

- External ACP compatibility, remote agents, or a distributed broker.
- Exactly-once tool execution or exactly-once external side effects.
- An OS process manager, shell command execution from the event log, or a monitor that can mutate runs.
- Implicit capability escalation from an agent persona, an orchestrator prompt, or ACP payload.
- Concurrent writes into one shared working tree.
