# Documentation index

Start with the [project README](../README.md) for setup and first-run examples,
then use the guides below for features and behavior.

Guides marked **proposal** describe planned or partially implemented work and
are labelled on the page itself; nothing in them is a shipping guarantee.

## Configure the client

- [Configuration and cost](cost-config.md) — `.agents/config.toml`, prices,
  `/cost`, and precedence (`CLI > project config > global config > built-in`)
- [Providers](providers.md) — wire dialects, streaming, retries, structured
  output, thinking effort
- [Response cache](cache.md) — opt-in reuse of one-shot completions
- [Images](images.md) — attachments, generation, asset storage (proposal:
  `feat/images`)
- [Web dashboard](web.md) — local page to manage agents, workflows and MCP
  manifests

## Work with a session

- `/init` (terminal UI or line REPL) runs the installed `explorer` sub-agent
  with read-only repository tools, then asks the current model to turn its
  findings into a short, project-specific `AGENTS.md`. Launch from the project
  root. It uses normal providers and tool permissions, and never overwrites an
  existing `AGENTS.md`.

- [Skills](skills.md) and [workflows](workflows.md) — invoke instructions or
  reuse a reviewed command recipe (workflows: phases 1-2 implemented, runner
  pending)
- [Goal router](router.md) — run independent read-only worker processes with
  `/goal`
- [Sub-agents](subagents.md) — delegate a task and bound its permissions
- [Loops](loop.md) and [schedules](schedule.md) — repeat a task now or run it
  later
- [Notes, memory and `/dream`](notes-memory-dream.md) — capture and curate
  knowledge
- [Semantic search](semantic.md) — configure embeddings and index stored
  knowledge
- [`/clear` and `/memorize`](clear-memorize.md) — hand off a session or revise
  memory

## Understand tool access

- [Tools](tools.md) — registry, arguments, results and background jobs
- [Permissions](permissions.md) — rule order, approvals and grants
- [Shell sandbox](sandbox.md) — platform backends, limits and filesystem access
- [Administration](administration.md) — user-only settings, approvals and audit
  history
- [MCP](mcp.md) — configure and activate external tool servers

## Implementation status and design notes

The following documents explain design choices; they are not command references:

- [Command packs](tool-packs.md) — rationale and proposed groupings for shell
  commands (proposal)
- [Runtime and extension points](runtime.md) — the path from input to replay
  (design notes, current code-path mappings)

## Contributing

See [AGENTS.md](../AGENTS.md) for build, test, code-location, and invariant
guidance. Label proposals explicitly and link new guides from this index.
