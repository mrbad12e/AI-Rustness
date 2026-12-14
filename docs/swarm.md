# Swarm — technical design index

**Status: design in progress.** Nothing in this document implies that swarm execution exists. The current implementation is synchronous, one-level sub-agent delegation; see [`subagents.md`](subagents.md).

## Decisions captured so far

- **ACP means an internal Agent Communication Protocol.** It is not the editor-facing Agent Client Protocol and does not claim compatibility with an external protocol. Message types and semantics are described in [`mailbox-acp.md`](mailbox-acp.md).
- **The orchestrator is a dedicated model role.** It plans and coordinates a run, while code enforces task state transitions, resource limits, permissions, message routing, and workspace boundaries. It assigns worker roles such as `explorer`, `builder`, `reviewer`, or a user-defined role; role names do not grant capabilities.
- **`swarm-god` is the orchestrator's procedure prompt, shipped as a user-installed agent.** It contains planning and delegation procedure, not trusted policy; its recommendations are validated by the coordinator before execution. It is **not a skill**: a skill is ambient — offered by the `@skill:` palette and named in every sub-agent's hint — whereas an agent is inert until someone activates it, and activating a run coordinator should be a deliberate root action. The prompt lives with the agent definition under `~/.agents/agents/` for interactive use; a started run does not read that file — see "the orchestrator prompt is code-owned" below.
- **Skill visibility is out of scope.** No leader-only skill mechanism (`visibility: root` in front matter, or a per-skill deny in `bounded_rules`) is planned: shipping the procedure as an agent already makes it leader-only, and no non-swarm need has appeared. Revisit only when one does, and then as its own design — a prompt-level warning is not a boundary, so it would need a deny rule, not just an omitted hint.
- **A monitor web crate is a proposed, separate consumer.** It observes run state and logs through read-only APIs; it is not the coordinator and cannot issue commands in the initial version.
- **The entry point is `@swarm-god <goal>` — a mention, not a slash command.** There is no `/swarm`: the mention names the agent, and naming it *is* the deliberate root act. Rationale:
  - **A mention is user input, and only user input is mention-expanded.** `repl::run_once` expands `@` tokens on the human's message; a sub-agent's task is model-authored text and is never expanded. So "only the main agent may start a run" needs no new check — a child cannot spell the mention in a way that reaches the expander, and the `spawn` tool a worker does not have is the second lock.
  - **The agent is inert until it is mentioned**, which was the reason the procedure ships as an agent rather than a skill: `@swarm-god` is offered in the palette like any other agent, but nothing about it is ambient in a child's prompt.
  - **What the mention resolves to differs from a normal agent.** `@explorer` attaches a persona and asks the model to delegate; `@swarm-god` hands the rest of the line to `coordinator::start` as a *goal*. The coordinator builds the orchestrator session with the **code-owned** prompt — the agent file's prose is what a human reads, never what a run executes — and takes the agent's **rules** as the orchestrator session's policy, since the rules are the boundary and the prompt is not.
  - **A bare `/swarm` report is gone with the command.** Asking what a run did is `Store::latest_run_for_session` (already implemented and tested); it belongs in a monitor read (Slice D) and in `/doctor`-style reporting, not in an entry point that also starts runs.
  - Not reachable from `--prompt`, `/schedule` or a sub-agent: the first two have no mention expansion, and the third is inert by construction. That is the correct failure mode — a run that cannot get consent must not start unattended.
- **The orchestrator's only side effect is `spawn`, and it is a tool.** A run spends real budget, so the *consent* is the mention; once a human has asked, spawning a named task from an accepted plan is exactly the kind of decision the orchestrator should make mid-turn, and `spawn` existing as a tool is what lets the orchestrator act on its plan. It is intercepted by the turn loop the way `subagent` and `request_admin` are — a worker is a nested async turn and `execute_tool` is synchronous — and the intercept resolves the run from the *orchestrator's own session*, so no run identifier is threaded through a prompt or a tool argument.
- **Workers get `mailbox_send`, and nothing else from the mailbox.** A worker is one attempt: it is given a task, it runs one turn, it returns. It never needs to *receive* — the task is its prompt — so `mailbox_recv` is the orchestrator's tool, and a worker holding it could read messages addressed to its peers. **There is no `ack` in v1**: `mailbox_recv` advances the reader's cursor as it returns, because the orchestrator is the single reader of its own mailbox and a two-phase read would only add a way to lose a message. `DeliveryState::Acknowledged` stays unused, like `delivery_state` itself, until a worker needs to acknowledge a mid-run assignment.
  - Worker-to-worker messages are allowed by addressing (`to` names a peer role in the same run) but not by capability: a worker can *send* to a peer, and a peer that receives it must be told to poll, which v1 workers never do. So the notes bus stays the measured channel and the mailbox is what the orchestrator reads.
- **The shared API is `coordinator::start(RunRequest) -> Result<RunId>`.** `RunRequest` carries the goal, project root, hard limits, execution mode, and an approval responder; every surface constructs it and nothing else. Resolving the orchestrator persona, compiling the plan, assigning tasks, and enforcing the state machine live behind that call, so an entry point cannot carry its own execution or permission logic.
- **The orchestrator prompt is code-owned; the agent file is the interactive persona.** The run reads a prompt versioned with the coordinator crate (an `.md` beside the coordinator, `include_str!`d — prose stays editable, and nothing at runtime can delete it); the user-installed `swarm-god` agent stays what a human activates in an ordinary session. Three reasons this is not one file:
  - **The prompt and the tool contract must ship together.** The prompt names `swarm_propose_plan`, `swarm_assign_task` and the rest, and the coordinator registers exactly those. If the prompt were data, a user edit could describe tools that do not exist (or omit tools that do) and every run would silently disagree with itself. One diff, one test — "every offered coordinator tool is named in the prompt" — keeps them aligned.
  - **Absence must be impossible, not merely handled.** §3 already says a missing or malformed prompt is a configuration error, never a fallback. A compile-time constant cannot go missing; a file a user deleted can, and a `--prompt` or scheduled run has no `/agents` UI to repair it.
  - **The prompt carries environment facts.** The current agent text hardcodes a home-directory procedure path. A run has to work on another machine, and the coordinator cannot patch prose it does not own; it can interpolate the launch directory and the procedure path into its own prompt, the way `chat::with_launch_dir` already appends the directory at history-build time.

  Consequences, all accepted: the procedure text exists twice (code copy authoritative for runs, agent copy for humans), and the two will drift — that is the cheaper failure, because a drifting agent copy changes how a *person* talks to the orchestrator and cannot change what a run offers. Budgets, limits and candidates are never restated in the prompt; the coordinator appends them per turn from `RunRequest`. There is no user override in v1; if one is added it must be validated, and its absence must fall back to the built-in prompt, never to none.

## Slice C (implemented)

The design for turning an accepted plan into work — persistent workers per role, write
scopes, the scheduler, sleep/wake, the provider queue and the exclusive marker — is
[`swarm-slice-c.md`](swarm-slice-c.md). It settles the four questions this design left
open, numbers the commits that landed it, and §14 lists the places the code took a
smaller or differently placed decision.

One of those matters here: **`spawn` is an ordinary tool, not an intercepted one.** It
runs through `execute_tool` and can only write a `queued` worker row — it assigns no
task and changes no status, and the worker's session (with its prompt and credentials)
is created later by the scheduler's attempt through the installed `WorkerHost`. The
"one scheduler" property is kept, without threading credentials into a tool.

## Multi-provider evidence (measured)

The `subagent` tool already takes `provider` and `model` per call, so a leader can put each child on a different saved provider today. That was measured, not assumed, on 2026-12-14:

| Run | Leader | Children | Result |
| --- | --- | --- | --- |
| fixture (`fake-model/run_swarm_providers.py`) | `prov-a` (scripted) | three scripted providers, one server and log each | 21/21 checks: every child's request reached **its own** endpoint with its own model id, four session rows carried the right `provider`/`model`/`dialect`, every request wrote a `usage_events` row naming its model |
| real, three distinct providers | `qwen-token-plan` / `deepseek-v4.1-flash-1017` | `nvidia`, `nvidia-2` (both `nemotron-3.5-super-vl`), `100millionseek` (`deepseek-v4.1-flash-free`) | the two nvidia children answered in ~1 s; the third looped |
| real, two providers, three children | same | `nvidia` twice + `nvidia-2` | 3/3 correct in ~1 s each — **reusing one provider for two children is not a problem** |

What the real runs exposed, all of it design-relevant rather than cosmetic:

- **Nothing caps a worker's output.** The OpenAI dialect sends no `max_tokens`, so a degenerate child is bounded only by the provider's default: one produced **3,781** output tokens and 16,061 characters to answer a one-line question, and another hit the provider's **32,000** ceiling over four minutes. Its report then entered the leader's context, growing that request from ~8.7k to 12.6k tokens (40.8k in the worst run). A swarm with N workers multiplies this, so `Limits` needs a per-attempt output cap **and** a report-length cap, and they must be enforced by the coordinator, not requested in the prompt.
- **A looping worker is a model-selection failure, not a plumbing failure.** The same `deepseek-v4.1-flash-free` answered the same prompt directly in 6 output tokens; the loop appeared only under the sub-agent system prompt. Admit a worker model only after a one-line probe task survives the child framing, and record the probe result with the model's allowance.
- **An in-stream `5xx` is misclassified as unretryable.** OpenRouter's free tier failed intermittently with `{"error":{"code":504}}` **before any delta**; `OpenAiStream::payload` (`crates/chat/src/dialect/openai.rs`) reduces that to a string, `retry::Failure` classifies it `Malformed`, and the parent is told it is "a harness/provider mismatch rather than a transient fault". It is transient, and nothing was streamed, so the turn should be retried. This is the same class of bug the retry module exists to prevent, and a swarm makes it worse: one flaky provider ends a delegation that a retry would have completed.

Also measured: children are **sequential** — three 0.6 s children cost 2.07 s of wall clock, because the turn loop awaits each tool call. Concurrency is Slice E work, and the blockers are the ones already listed under baseline constraints (process-wide sandbox grants, `Store: !Sync`).

### Can workers talk to each other?

Yes, but only through the run's **shared note bus** — there is no addressed message, no reply, and no worker-to-worker tool. Measured with three real providers (child A on `nvidia`, children B and C on `nvidia-2` and `100millionseek`):

| Channel | How | Verified |
| --- | --- | --- |
| push | the handoff digest ("Already established this run: …") built into a child's **system prompt** when it starts | A, the first child, had **no** digest; B and C had A's note in theirs |
| pull | `note_search` with `scope: "run"` | B's transcript holds a real `[tool result: note_search]` row naming A's note id |
| neither | `recall` | it queries the whole `messages_fts` with **no session or run filter**, so it is an unscoped channel, not a run channel — a worker can read any transcript in the database |

What that topology cannot do, and what the coordinator must therefore supply:

- **It only travels backwards in time.** The digest is frozen when a child starts, so a note written later is invisible to an earlier worker. A worker can never ask a sibling a question and wait for the answer — with sequential children, the leader is the only party positioned to relay.
- **A worker has to know to look.** C (`100millionseek`) had the digest and still made no tool call, spending 32k tokens deliberating about `note_search` instead of running it. Passive injection is the reliable half; the model choosing to search is not.
- **The digest is clipped** to the 8 newest notes (subject ≤40 chars, first line ≤90), and the newest are rarely the foundational ones. So the coordinator must restate a load-bearing fact inline in the task rather than tell a worker to search for it.
- **`recall` needs run scoping** before a swarm uses it as a channel at all: today one run's worker can read another run's transcript, which is not a boundary a ledger-and-mailbox design can rely on.

A directed channel (assign, ask, reply, timeout) is what the `mailbox` crate exists for; until it is wired, "workers communicating" means findings broadcast, not negotiation.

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

1. **Entry point:** decided — the `@swarm-god <goal>` mention, which the repl resolves to `coordinator::start`. (Was: the `/swarm` slash command; dropped, because a command that both starts a run and reports one is two features behind one verb, and because a mention is already root-only by construction.)
2. **Initial run mode:** sequential worker execution or bounded concurrent read-only workers. Parallel writes should wait for isolated workspaces and per-run tool contexts. (Measured: today is sequential — three 0.6 s children cost 2.07 s.)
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
