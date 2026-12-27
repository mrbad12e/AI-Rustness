# Harness documentation

[Build and contributor instructions](../AGENTS.md) · [Runtime and extension points](runtime.md)

## Configure the client

- [Configuration and cost](cost-config.md) — project defaults, precedence, prices and `/cost`
- [Providers](providers.md) — wire dialects, streaming, structured output and retries
- [Response cache](cache.md) — opt-in reuse of one-shot completions
- [Images](images.md) — attachments, generation and asset storage

## Work with a session

- `/init` (terminal UI or line REPL) runs the installed `explorer` sub-agent with read-only repository tools, then asks the current model to turn its findings into a short, project-specific `AGENTS.md`. Launch from the project root. The command uses normal providers and tool permissions, and never overwrites an existing `AGENTS.md`.

- [Skills](skills.md) and [workflows](workflows.md) — invoke instructions or reuse a reviewed command recipe
- [Goal router](router.md) — run independent read-only worker processes with `/goal`
- [Sub-agents](subagents.md) — delegate a task and bound its permissions
- [Loops](loop.md) and [schedules](schedule.md) — repeat a task now or run it later
- [Notes, memory and `/dream`](notes-memory-dream.md) — capture and curate knowledge
- [Semantic search](semantic.md) — configure embeddings and index stored knowledge
- [`/clear` and `/memorize`](clear-memorize.md) — hand off a session or revise memory

## Understand tool access

- [Tools](tools.md) — registry, arguments, results and background jobs
- [Permissions](permissions.md) — rule order, approvals and grants
- [Shell sandbox](sandbox.md) — platform backends, limits and filesystem access
- [Administration](administration.md) — user-only settings, approvals and audit history
- [MCP](mcp.md) — configure and activate external tool servers
- [Web dashboard](web.md) — local page to manage agents, workflows and MCP manifests

## Implementation status and design notes

See [Swarm status](swarm.md) for what runs today and the [swarm roadmap](../plans/README.md)
for upcoming work. The following documents
explain design choices; they are not command references:

- [Swarm decision engine](../plans/04-swarm-decision-engine.md) — proposed review loop, evidence handoff and rollout
- [Swarm architecture](swarm-architecture.md) — proposed coordinator, monitor and lifecycle
- [Internal ACP and mailbox](mailbox-acp.md) — protocol design and delivery model
- [Swarm workers (Slice C)](swarm-slice-c.md) — original plan and implementation differences
- [Command packs](tool-packs.md) — rationale and proposed groupings for shell commands
