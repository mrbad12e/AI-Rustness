# my-rust-harness

A local-first Rust chat client and agent harness. It runs model conversations
against providers you configure, offers the model a sandboxed set of built-in
tools, and persists every turn to a SQLite database you control.

## What it is

`my-rust-harness` is one Rust workspace that builds a single chat client. It
speaks four provider wire dialects natively (OpenAI chat/completions, OpenAI
Responses, Anthropic Messages, Gemini generateContent), runs every tool call
through a permission policy and a platform sandbox, and stores transcripts,
notes, memory, and cost events in a SQLite database.

It is a command-line application with a full-screen TUI, a line REPL, and a
one-shot `--prompt` mode. There is no hosted service, no vendor lock-in, and no
hidden provider: you bring the API keys and choose the models.

## Quick start

### 1. Build

From the repository root:

```sh
cargo build
cargo test                 # workspace; no provider credentials needed
cargo test -p store        # one crate
```

### 2. First run — disposable database (recommended)

The default database is your real `~/.agents/harness.db`, and the client writes
messages immediately. For a first run, point it at a throwaway database so
nothing lands in your home directory:

```sh
scratch=$(mktemp -d) || exit 1
MY_RUST_HARNESS_DB="$scratch/harness.db" cargo run -- --prompt 'Describe the workspace'
rm -rf -- "$scratch"
```

`--prompt` sends one turn without reading stdin and exits. A terminal selects
the full-screen TUI; piped stdin selects the line REPL.

### 3. Configure a provider

API keys live in `~/.agents/credential/config.json`, separate from settings:

```json
{
  "anthropic": {
    "type": "anthropic",
    "key": "sk-ant-…",
    "base_url": "https://api.anthropic.com/v1"
  }
}
```

Then start a session:

```sh
cargo run -- --provider anthropic --model claude-sonnet-4 --prompt 'Summarize this repo'
```

No provider credentials are needed to build or run the test suite.

## Privacy and permissions

- **Database.** The default is `~/.agents/harness.db`. Override with
  `MY_RUST_HARNESS_DB` or `--db`. Use a scratch path for trials (above).
- **Credentials.** API keys are never committed to the repository. They live in
  `~/.agents/credential/config.json`, which the sandbox masks so a `bash` or
  `python3` command cannot read it.
- **Sandbox.** Built-in commands run confined (bwrap on Linux, seatbelt on
  macOS, AppContainer on Windows). The policy decides what may run; the sandbox
  decides what a running process may touch.
- **Permissions are first-match-wins, and a session with no stored rules is
  unrestricted.** New interactive sessions get the default profile: reads of the
  project and `/tmp`, asks before writes and edits, and many shell commands
  denied by default. See [`docs/permissions.md`](docs/permissions.md).
- **Directory grants.** A model can ask to read or write another directory via
  `request_access`; `y` is this turn only, `a` is this session, `p` is every
  session in this project. Grants are stored on the session row or in
  `<cwd>/.agents/settings.json`.

## Find the docs

| You want to… | Start here |
| --- | --- |
| Set up, configure, run | [`docs/README.md`](docs/README.md) |
| Providers, models, thinking | [`docs/providers.md`](docs/providers.md) |
| Tools and what they do | [`docs/tools.md`](docs/tools.md) |
| Permissions, grants, rules | [`docs/permissions.md`](docs/permissions.md) |
| Sandbox and confinement | [`docs/sandbox.md`](docs/sandbox.md) |
| Sub-agents, `@agent`, delegation | [`docs/subagents.md`](docs/subagents.md) |
| MCP servers | [`docs/mcp.md`](docs/mcp.md) |
| Cost, `.agents/config.toml` | [`docs/cost-config.md`](docs/cost-config.md) |
| Notes, memory, `/dream` | [`docs/notes-memory-dream.md`](docs/notes-memory-dream.md) |
| Web dashboard | [`docs/web.md`](docs/web.md) |
| All remaining guides | [`docs/README.md`](docs/README.md) |

## Contributing

See [`AGENTS.md`](AGENTS.md) for build, test, code-location, and invariant
guidance, and for the contributor workflow. Keep implementation details in the
relevant guide, not in `AGENTS.md`.

## Public-release notes

This documentation is being rewritten ahead of a public release. Nothing here
is a licensing decision, a publishing step, or a real provider run. Proposals
and in-progress features are marked in the individual guides (for example, the
image and workflow pages carry a "Status" note), so you can tell what ships and
what is still being designed.
