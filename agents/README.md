# Agent personas

Canonical definitions for the agent personas this project uses. The harness reads
them from **`~/.agents/agents/`**, not from this directory, so these files are the
source of truth to review and copy rather than a live load path.

Install or refresh them with:

```bash
mkdir -p ~/.agents/agents
cp agents/*.json ~/.agents/agents/
```

Each file is an `agents::Agent`: a name, a system prompt, optional preferred
model/provider, a description, and a permission rule list. The rule order is
first-match-wins and a deny in the parent session is inherited by a sub-agent, so
these lists express a *lane* (what the persona may do) rather than a guarantee
that overrides the leader.

## Lanes

| Agent | Lane | May | May not |
| --- | --- | --- | --- |
| `explorer` | repo, read-only | read, search, recall, note, todo | write, shell, web |
| `planner` | repo, read-only | read, search, recall, note, todo | write, shell, web |
| `builder` | repo, read/write | file tools, build/test/git, note, todo | web |
| `doc-writer` | repo, write docs | file tools, note, todo | shell, web |
| `code-reviewer` | repo, read-only | read, `git`/`cargo` checks, note, todo | write, web |
| `test-runner` | repo, run checks | read, `cargo`/`git`, note, todo | write, web |
| `external-scouter` | web | `web_fetch`/`web_search`, note, todo | local files, shell |
| `web-scraper` | web | `web_fetch`/`web_search`, note, todo | local files, shell |

Knowledge tools (`recall`, `note_*`, `memory_*`) and the TODO tools are allowed in
every lane. Notes written inside a delegation are tagged with its run, so the
leader and sibling sub-agents can read them with `note_search` scope `"run"`.