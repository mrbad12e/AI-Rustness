# Permissions

**Status: implemented.** How the harness decides whether the model may read a
file, write one, run a command, reach the network, or call a tool at all — and
what you can do when the answer is "no" or "ask first".

Companion document: [`tools.md`](tools.md) — what the tools *do*. This one is
about what they are *allowed* to do.

## At a glance

| You want to… | Look at |
| --- | --- |
| Know why a call was refused | [Verdicts](#verdicts) and the denial message |
| Approve a call once | answer `y` / `y` in the panel — [Approvals](#approvals) |
| Stop being asked about something | answer `a` — that persists for the session |
| Give `bash` access to another directory | the model's `request_access` tool — [Directory grants](#directory-grants) |
| Change what a new session may do | [`default_session_rules(cwd)`](#the-default-profile) |
| Restrict a persona | `/agents` permissions step — [Agents](#agents-and-their-rules) |

### Privacy and permissions, in one paragraph

**Every tool call is checked twice — may this tool run, and may it touch this
target? — first matching rule wins, and a session with no stored rules has no
restrictions at all.**

That last clause is the sharp edge. A session with an empty permissions list is
*unrestricted*, not deny-by-default. New interactive sessions get the default
profile (reads of the project and `/tmp`, asks before writes and edits, many
shell commands denied). Credentials live in `~/.agents/credential/config.json`
and are masked from sandboxed commands; directory grants via `request_access`
are stored on the session row (`a`) or in `<cwd>/.agents/settings.json` (`p`).
The sandbox confines what a running process may touch; the policy decides what
may run. See [The empty-policy trap](#the-empty-policy-trap).


## TL;DR

| You want… | Look at |
| --- | --- |
| To know why a call was refused | [Verdicts](#verdicts) and the denial message |
| To approve a call once | answer `y` / `y` in the panel — [Approvals](#approvals) |
| To stop being asked about something | answer `a` — that persists for the session |
| To give `bash` access to another directory | the model's `request_access` tool — [Directory grants](#directory-grants) |
| To change what a new session may do | [`default_session_rules(cwd)`](#the-default-profile) |
| To restrict a persona | `/agents` permissions step — [Agents](#agents-and-their-rules) |

The one-sentence version:

> **Every tool call is checked twice — may this tool run, and may it touch this
> target? — first matching rule wins, and a session with no stored rules has no
> restrictions at all.**

That last clause is the sharp edge. See [The empty-policy trap](#the-empty-policy-trap).

## The layers

Permissions are one of two independent boundaries. Do not confuse them:

| Boundary | Lives in | Answers | Cannot be changed by |
| --- | --- | --- | --- |
| **Policy** | `crates/permissions` | *May this call run?* | the sandbox |
| **Sandbox** | `crates/tools/src/sandbox.rs` | *What can it touch once running?* | the policy |

A `Rule` is the policy unit. An [`AccessGrant`](#directory-grants) is the
sandbox unit. A permissive policy does not widen the sandbox, and a narrow
sandbox does not make a permissive policy safe: `allow_command("bash")` plus
`allow_command("*")` still cannot write outside the launch directory and
`/tmp`.

```
 tool call from the model
        │
        ▼
 chat::run_turn ── Action::tool(name) ──┐
        │      └─ target action ────────┤──► Policy (first match wins)
        │                               │        │
        │                               │   Allowed / Denied / Ask
        │                               │        │
        │                               │   Ask ─► Approver ─► y / a / n
        │                               ▼
        └────────────────────────► execute_tool
                                         │
                                    sandbox confines the process
                                    (bwrap / sandbox-exec)
```

## The model

Five action kinds, three decisions.

### Action kinds

An `Action` is a kind plus a string target:

| `ActionKind` | Target is | JSON name |
| --- | --- | --- |
| `ReadFile` | a path, or the synthetic `todo:todos` | `"ReadFile"` |
| `WriteFile` | a path, or `todo:todos` | `"WriteFile"` |
| `RunCommand` | a full command line **or** a bare program name | `"RunCommand"` |
| `Network` | a URL, or a search query | `"Network"` |
| `Tool` | a built-in tool name | `"Tool"` |

Constructor helpers exist for each: `Action::read_file`, `write_file`,
`run_command`, `network`, `tool`.

### Decisions and verdicts

| `Decision` | `Verdict` | Serialized as |
| --- | --- | --- |
| `Allow` | `Allowed` | `"allow": true` |
| `Deny` | `Denied` | `"allow": false` |
| `Ask` | `Ask` | `"allow": "ask"` |

The JSON shape is historical: `{"kind": …, "pattern": …, "allow": …}`. The
third decision was added later reusing that key, which is why `allow` holds
either a boolean or the string `"ask"`. Anything else is an error:
`permission rule 'allow' must be true, false, or "ask", got "maybe"`.

### Rules

A `Rule` is `{kind, pattern, decision}`. The pattern is a glob matched against
the target:

| Pattern | Matches | Example |
| --- | --- | --- |
| `*` | any run of bytes **except** `/` | `docs/*.md` matches `docs/a.md`, not `docs/sub/a.md` |
| `**` | any run of bytes including `/` | `**/*.rs` matches `crates/tools/src/lib.rs` |
| `**/` | zero or more whole directory levels | `crates/**/lib.rs` matches `crates/lib.rs` too |

Everything else is literal. The matcher is **iterative and table-based**, not
recursive: a command or URL can be hundreds of kilobytes, and a recursive
matcher would overflow the stack while an unmemoized one could backtrack
exponentially. The test `matching_long_commands_is_iterative` pins this with a
100,000-byte command.

Rules are built with named constructors, one per kind and decision:
`allow_read`, `deny_read`, `ask_read`, `allow_write`, `deny_write`,
`ask_write`, `allow_command`, `deny_command`, `ask_command`, `allow_network`,
`deny_network`, `ask_network`, `allow_tool`, `deny_tool`, `ask_tool`, plus
`Rule::allow_action(&action)` which copies an action verbatim (used for
"allow for this session").

### Policy

`Policy` holds an ordered rule list and a default verdict.

- `Policy::new()` — denies by default.
- `Policy::allow_all()` — allows by default.

Evaluation is **first match wins**, then the default:

```
for rule in rules:
    if rule.matches(action): return rule.decision.verdict()
return policy.default
```

Order is therefore load-bearing in two ways:

1. `with_rule`/`with_rules` **append**, preserving the order you built.
2. A session grant must be inserted at the **front**, or an earlier `ask` keeps
   control. The test `session_grant_precedes_the_ask_it_overrides` exists
   precisely to catch a regression here.

### The tool axis is a hole — deliberately

A policy that never mentions a tool **allows** it:

```rust
// ActionKind::Tool is the exception, not a bug.
if action.kind == ActionKind::Tool {
    return Ok(Verdict::Allowed);
}
```

Without this, adding the tool axis would have stripped every tool from every
agent file written before the axis existed (their `permissions` array contains
only path rules). The default profile closes the hole with an explicit
`ask_tool("*")` catch-all, so a *future* tool has to be named to run
unattended. If you write a custom policy and care about which tools may run,
add your own `Tool` rules — an omission is a permission, not a denial.

## Command evaluation

`RunCommand` rules come in two shapes, distinguished by whether the pattern
names a program or a whole command line:

- **program rules** — a bare name with no whitespace or shell syntax, e.g.
  `sed`, `cargo`, `*`. Matched against *each program the command invokes*. An
  executable path such as `.venv/bin/python` is also a program rule: it matches
  that exact path, while a bare rule such as `python` matches the basename of
  an executable path. This lets a project approve `.venv/bin/python` without
  approving every `python` on `PATH`.
- **command rules** — anything containing whitespace or shell metacharacters,
  e.g. `cargo test`. Matched against *the whole line*.

`Policy::allows_bash` evaluates both and combines the results: **deny beats ask,
ask beats allow**. The `BashVerdict` it returns also carries `denied`: the
programs inside the line that were refused outright. The refusal message needs
that, because a denied `ls` and a session with no `bash` tool at all both look
like "permission denied: command ls" otherwise — and the model was told "shell
commands are denied in this session" while `cd`, `echo` and `pwd` worked.

This is what makes the profile usable. A single rule `deny_command("sed")`
catches all of these:

```
sed -i s/a/b/ x
cd crates/tools && sed -i s/a/b/ x
sh -c 'sed -i s/a/b/ x'
xargs -n 1 sed -i
```

because `parse_programs` splits the line into programs and unwraps `sudo`,
`env`, `command`, `exec`, `time`, `nohup`, `nice`, `stdbuf`, `timeout`,
`builtin`, then recurses into `sh -c`/`bash -c` and looks past `xargs`
options. It preserves executable paths, so `.venv/bin/python` stays distinct
from `python` while bare rules still match the basename.

Meanwhile `allow_command("cargo test")` still matches the whole line.

`allows_bash` returns a `BashVerdict { verdict, asks }`, where `asks` lists the
*individual programs* that asked. That matters for the prompt: the user is
shown the command line but `a` grants the programs. `grant_summary()` renders
exactly what `a` will store.

### Pipelines: a downstream filter does not veto the line

Combining verdicts naively made `echo diff 2>&1 | tail -5` a denial, because
`tail` was denied even though `echo` was allowed and the model only wanted to
trim the output. A filter at the end of a pipe is not a file read, so its
read-replacement rule is skipped when:

- the program is downstream of a `|`, and
- some program that is **not** itself a filter is allowed outright.

The filter set is `head`, `tail`, `wc`, `sort`, `uniq`, `cut`, `tr`, `nl`,
`grep`. This keeps the deny meaningful where it matters: `cat x | grep y`,
`ls | head`, and `grep -n x file` are still denied, because their producer is
denied or there is no allowed producer at all.

### Heredocs are data, not commands

`parse_programs` strips `<<'EOF' … EOF` bodies before splitting. Without that,
every line of a Python script was parsed as a program, so a script containing
`tail = """` made `tail` look invoked and vetoed `python3 - <<'PY'` even though
the only real program on the line was `python3`. The line that opens the heredoc
is still checked, so `cat <<'EOF' > x` stays denied.

### What `parse_programs` is and is not

It is a **heuristic that backs a nudge, not a shell parser.** It handles the
common forms and skips shell keywords (`for`, `if`, `then`, `do`, `done`, `fi`,
`esac`, `{`, `}`, `!`) and bare-number redirect targets so one loop does not
raise three prompts.

Obfuscation — `eval`, base64, aliases, a script file — can still bypass it.
**The sandbox is the real boundary.** Do not treat a shell rule as a security
control.

## The default profile

`permissions::default_session_rules(cwd)` is the "builder" profile installed on
every new interactive session: startup, `/new`, and the TUI's `/new`. It is not
a seeded agent file — there is no default persona. When you read "the default
agent", this function is what is meant.

Read it as five groups, in evaluation order.

### 1. Tools allowed

`read_file`, `read_lines`, `read_image`, `list_dir`, `find_files`, `grep`, `bash`,
`background_exec`, `background_poll`, `background_kill`, every `todo_*`,
`recall`, `note_add`, `note_search`, `memory_add`, `memory_search`, `web_fetch`,
`web_search`. `read_image` is a read on the same path axis as `read_file`, and
`generate_image` is **asked** because it writes a file at a path the model chose.

The web tools are allowed so the session can be the leader of a research
delegation. They use the harness's own HTTP client. Shell commands also have
network access, while command policy asks before tools such as `curl` and `wget` run.

The `background_*` family is allowed because it is `bash` with a longer clock,
not a wider view: `background_exec`'s command line goes through the same
`Action::run_command` check (so `deny_command("sed")` still applies), the child is
spawned by the same `SandboxedCommand` (same bwrap argv, env allowlist, home mask,
network decision), and `background_poll`/`background_kill` only read or reap a job
this session already started. They were initially left to the `ask_tool("*")`
catch-all, which made them unusable from `--prompt` (no approver, so it fails
closed) — an integration run, not the unit tests, is what surfaced that. They are
leader-only regardless of the rules: they sit in `SUBAGENT_EXCLUDED_TOOLS`.

### 2. Tools that ask

`str_replace`, `write_file` — every edit and every whole-file write prompts —
then `ask_tool("*")` as the catch-all for tools that do not exist yet.

### 3. Network targets

`allow_network("**")` matches the URL or query the web tools carry. A
sub-agent must repeat this rule in its own file: allow rules are not inherited
from the parent, only denies are.

### 4. Read and write targets

`default_session_rules(cwd)` takes the launch directory. Its absolute form and
`/tmp` are the two places the sandbox already lets a command write, so they are
in the grant too:

```
deny_read("**/..")              ← traversals first; first match wins
deny_read("**/../**")
allow_read("<cwd>")
allow_read("<cwd>/**")
allow_read("/tmp")
allow_read("/tmp/**")
allow_read("<home>/.agents/skills")     ← installed skills (see below)
allow_read("<home>/.agents/skills/**")
deny_read("/**")                ← every other absolute path
allow_read("**")                ← relative paths (the project)
allow_read("todo:todos")

deny_write(...)                 ← the same shape
```

`<home>/.agents/skills` and its subtree are the one read grant outside the
repository and `/tmp`. A skill is an *instruction* a session may be told to
follow, but `SKILL.md` lives under `$HOME`, so before this rule every read fell
through to the blanket `deny_read("/**")`: a model could run `/skill list`, see a
skill named, and still be unable to read it. The directory itself is granted as
well as its subtree, mirroring the `<cwd>` pair, because enumerating the skills
directory is how a session discovers what is installed. `/skill:<name> <task>`
also names the file's absolute path in the prompt, so the model can read the
skill *and* the sibling files it ships with.

**It stops at `skills/` deliberately.** The same directory holds
`~/.agents/credential/config.json` — the provider API keys — and
`~/.agents/memory/*.md`, which already reaches a session through
`PromptParts.memory`. A blanket `~/.agents/**` grant would put a working
credential one prompt-injected sentence away, so `credential/` and `harness.db`
stay denied, and the grant is read-only: a skill is an input, and only the user's
editor writes one (`commands::edit_skill_command`).

The traversal denies run first, so `<cwd>/../etc` and `/tmp/../etc` stay out.

**The pattern is matched against the resolved path, not the string the model
typed.** `chat::run_turn` maps a path argument through
`permissions::resolve_path` before the check, and hands the *same* string to the
tool, so the file the policy judged and the file `std::fs` opens cannot differ.
Resolution does two things:

- **A leading `~`, `$HOME` or `${HOME}`** expands to the user's home directory
  only as a complete first path component. Other variables stay literal.
  For example, `list_dir("$HOME/path/to/binary-folder/")` requests the same
  read-only access as listing the absolute directory. Choose **Allow for this
  project** to reuse the grant without editing `.agents/settings.json`.
  This does not authorize commands. `RunCommand` still matches the command
  spelling; use the listed absolute executable path for an absolute path rule.
- **The path is canonicalized**, so a symlink is judged as the file it points
  at. Rules are text; `fs` follows links. `read_file("/tmp/link")` matched the
  `/tmp/**` allow while the kernel opened a file outside every root, which is
  how a `/tmp` symlink reached the credentials. A path that does not exist yet is
  resolved through its longest *existing* ancestor, so `write_file` through a
  symlinked directory is still judged inside the link's real target.

Resolution narrows and never widens: when the resolved form and the raw string
differ, **both** are checked and a denial from either is final. Honouring the
resolved allow alone would let `/tmp/link` — allowed where it points — stand in
for any absolute path the rules refuse.

The denies do not rely on spelling alone. `vault_rules` denies
`**/.agents/credential` (the directory and its subtree) as the *first* rule of the
default profile and again ahead of every `request_access` grant, so the
credentials stay closed even for a session that approved the whole home directory.

**But a path rule cannot reach inside a shell command.** `allows_bash` sees
program names, and `python3 -c 'open(...).read()'` names only `python3`. The
default profile now asks before `python3` (it is not a basic command), but an
approval — or any other allowed interpreter — would still let the command read
whatever the path rules protect. Before the mask existed, that read the API keys
and the transcript database with no prompt. The sandbox closes it by removing the
directory from the command's namespace:

```
--tmpfs <home>/.agents                        # credential/, harness.db, memory/ all gone
--ro-bind <home>/.agents/skills <home>/.agents/skills   # skills stay readable
```

Read-only for the skills re-bind, and that is not a capability loss: skills and
agents are created, edited, and removed by the harness in-process
(`commands::edit_skill` runs a plain `std::process::Command`), never by a
sandboxed shell. So a shell that cannot write to `~/.agents` loses nothing it was
ever able to do, while the files worth stealing stop existing in its view.

The same pair is re-added when a session delegates: a sub-agent inherits the
parent's denies but not its allows, so `bounded_rules` probes the parent for
`<cwd>/probe` and `/tmp/probe` and re-inserts `scoped_path_rules` before the
inherited blanket deny — see [`subagents.md`](subagents.md). The skills grant
rides the same channel, filtered by the same probe: a child learns where the
skills are, and the read rule that makes them reachable, but a parent that
denies `~/.agents/skills/**` itself keeps that denial on the child.

Note that write *targets* are broadly allowed. Writes are gated on the tool
axis (`ask_tool`) instead, which is why `write_file` prompts but `read_file`
does not.

`todo:todos` is a synthetic target: TODO items live in session memory, not on
disk, so they reuse the read/write kinds with a name that cannot collide with a
real path.

### 5. Shell programs

Denied, because a built-in does it better and safer:

`sed`, `awk`, `cat`, `grep`, `find`, `ls`, `touch`, `more`, `less`, `nl`

Allowed as basic shell tooling, including the `basic-cmd` pack conveniences:

`cd`, `pwd`, `echo`, `printf`, `test`, `true`, `false`, `[`, `head`,
`tail`, `wc`, `sort`, `uniq`, `cut`, `tr`.

The reviewed `system-cmd` pack adds `uname` and `df` for read-only system
inspection. These program-level allows are convenience defaults, not a shell-level
security boundary. Other commands—including mixed-purpose programs such as `ip`,
and version control (`git`), which can write to the working tree and to history—
continue to ask. See [`tool-packs.md`](tool-packs.md) for the rationale and
catalog policy.

Finally `ask_command("*")`: anything else asks, and the user can approve it for
the session or for the project.

Network has `allow_network("**")` for the web tools; the shell is still isolated.

## The empty-policy trap

This is the single most surprising behavior in the crate.

```rust
pub(crate) fn policy_for_session(session: &Session) -> Policy {
    if session.permissions.is_empty() {
        return Policy::allow_all();
    }
    …
}
```

**A session with no stored rules is unrestricted.** Not deny-by-default —
*anything*-by-default. This exists so sessions created before
`004_permissions.sql` and sessions with no agent keep working, but it means:

> Anything that intends to restrict a run must put rules **on the session row**,
> not merely hold them in memory.

`Store::update_permissions` is how activation writes them. An agent with an
empty `permissions` array therefore restricts nothing at all — activating it is
a no-op for permissions. The `/agents add` form warns about this: with no rules
selected it draws `(no rules: every tool action is allowed)`.

If you are debugging "why was the model allowed to do that?", check
`sessions.permissions` first. An empty array explains a great deal.

### What `policy_for_session` adds first

Before the session's own rules, it prepends read/write rules derived from the
**directory grants** in the sandbox registry — the session's `a` grants plus the
user's project-level `access` entries, merged at the start of the turn:

```
allow_read(<path>),  allow_read(<path>/**)
allow_write(<path>), allow_write(<path>/**)     ← only when the grant is write
```

Without this, a directory the user approved for `bash` would still be rejected
by `write_file`, because the default profile denies every absolute write before
reaching the generic allow rules. The policy and the sandbox have to agree
about the same directory, and this is where they are made to.

## Agents and their rules

An `Agent` carries `permissions: Vec<Rule>` and is stored as
`~/.agents/agents/<name>.json`. The field is `#[serde(default)]`, so agent files
written before it existed load with an empty list — which, per the trap above,
means "no restrictions".

Activating an agent (`/agents activate`) copies its rules onto the session row
via `update_permissions`. Two consequences:

- The rules are a **snapshot**. Editing the agent file afterwards does not
  change a session that is already running that agent.
- An agent with an empty list does not restrict anything; it does not fall back
  to the default profile either.

Activation bounds the agent's rules by the session's current rules through
`bounded_rules`, the same way a delegated child is bounded: existing session
denies stay in front, and the launch-directory, `/tmp` and installed-skills
scope is placed before a blanket `/**` deny so relative patterns in the agent
file still match the resolved absolute paths `run_turn` checks. Without that
scope an installed persona with `deny_read("/**")`/`allow_read("**")` — or a
relative-only rule such as `read src/**` — would refuse to read the project and
the children it delegates to would inherit that refusal. A session saved by an
older activation that has the blanket deny but no workspace grant is repaired
from the default profile's scoped rules when the next agent is activated.

Creating an agent through the TUI's `/agents add` form seeds a small allowlist,
each rule toggleable between allow and deny:

| Rule | Decision |
| --- | --- |
| read `src/**` | allow |
| read `*.md` | allow |
| read `*.toml` | allow |
| write `src/**` | allow |
| command `*` | ask |
| read `todo:todos` | allow |
| write `todo:todos` | allow |

Pressing `A` at that step stores no rules at all (allow-all). The REPL's
`/agents add` uses the same duplicate-name rule: it refuses an existing name
rather than overwriting it.

## Approvals

An `Ask` verdict has to be resolved by an `Approver`. The trait is poll-based so
a UI can answer without blocking its own event loop:

```rust
pub trait Approver: Send {
    fn poll(&mut self, request: &ApprovalRequest<'_>) -> Option<Approval>;
}
```

`None` means "not answered yet" — the turn yields and polls again.

### The three answers

| `Approval` | Key | Effect |
| --- | --- | --- |
| `Once` | `y` | this call only, nothing stored |
| `Session` | `a` | allow rule prepended to the session's rules **and persisted** |
| `Deny` | `n` / Esc | the call fails with a denial message and the current turn stops |

### What "session" actually grants

Because a shell ask is per program, `a` can grant more — or differently — than
the line shown. `ApprovalRequest::grant_summary()` reports exactly what will be
stored, and both front ends display it when it differs from the summary:

```
Permission required: command mkdir -p /tmp/x; sleep 1
  allow for this session grants: command mkdir, command sleep
  [y] allow once   [a] allow for this session   [n] deny:
```

The REPL's spelling is shown above; the TUI draws the same three facts as a
docked band — see [The built-in approvers](#the-built-in-approvers).

The grant is inserted at index 0, which is why it overrides the `ask` that
produced it. It lives on that session's row, so it does not leak into other
sessions, and it is gone when you `/new`.

### The built-in approvers

| Where | Approver | Behavior |
| --- | --- | --- |
| REPL (interactive) | `StdinApprover` | prompts on stdin, `y`/`a`/anything-else |
| TUI | permission band | `y` / `a` / `n`/Esc, keeps the UI responsive |
| `--prompt` (one-shot) | `DenyApprover` | every `ask` becomes a denial |
| scheduled runs | `DenyApprover` | every `ask` becomes a denial |

In the TUI the prompt is a band **docked above the input line**, like the
`decision_ask` prompt, so it shares the screen with the transcript instead of
covering it. A tool call with a long command, a session grant and a warning
draws as:

```
Permission required · bash: command cargo test --workspace --all-features
--no-fail-fast
  allow for this session: command cargo
  warning: the command invokes an interpreter
[y] allow once   [a] allow for this session   [p] allow for this project   [n] deny
```

The command wraps rather than clipping, because the tail of a long command is
the part being approved. On a terminal too short for the whole band, two rows are
never given up — the first line, which names the call, and the keys, since a
prompt that cannot say what it asks about or show `[n]` is worse than no prompt.
The grant detail goes first, then the command tail; the **interpreter warning
outranks both**, because hiding the line that says the grant reaches further than
the command being read would invert the point of asking.

The command wraps rather than clipping, because the tail of a long command is
the part being approved. On a terminal too short for the whole band, two rows are
never given up — the first line, which names the call, and the keys, since a
prompt that cannot say what it asks about or show `[n]` is worse than no prompt.
The grant detail goes first, then the command tail; the **interpreter warning
outranks both**, because hiding the line that says the grant reaches further than
the command being read would invert the point of asking.

`DenyApprover` is the fail-closed default: a non-interactive run cannot answer a
question, so it must not get the permissive outcome.

### Timeout

The turn waits `APPROVAL_TIMEOUT` (300 s) for an answer, then warns and fails
closed:

```
permission request not answered within 300s; denying …
permission denied: no answer within 300s
```

It does not poll forever, and it does not silently allow.

## Directory grants

A grant is the sandbox counterpart of a rule: a directory plus a `write` flag.
`write` implies read. Legacy network entries remain deserializable for compatibility,
but are ignored because shell networking is enabled by default.

```rust
pub struct AccessGrant {
    pub path: String,
    pub write: bool,
}
```

### Requesting one

The model calls `request_access` with `path` and `access` (`"read"` default, or
`"write"`).
Validation, in `sandbox::grant_directory`:

| Condition | Result |
| --- | --- |
| empty path | refused |
| path cannot be canonicalized, missing | `'{path}' cannot be granted: … Name an existing directory.` |
| path cannot be canonicalized, `EACCES` | `'{path}' cannot be granted: … the path exists but this session cannot read it, so another argument will not help` |
| canonical path is `/` | `refusing to grant the whole filesystem` |
| not a directory | `'{path}' is not a directory; grant the directory that contains it` |

Canonicalization is required because bubblewrap cannot bind a path that does not
exist, and because silently granting an ancestor would hand out more than the
user approved. The two `canonicalize` failures are reported differently on
purpose: `EACCES` means the directory may well exist, so telling the model to
"name an existing directory" would send it retrying the same path forever.

`list_dir` on a directory the session's rules do **not** allow is how a model asks
for a read grant: the turn loop shows the resolved directory and, on `a`/`p`,
records a read-only [`AccessGrant`](#directory-grants) for it. The question is
only asked when the answer could change something — a directory the rules
already allow (the launch directory, `/tmp`, an existing grant) is listed
without a pane, because otherwise the first `list_dir` of a fresh session asked
the user to approve reading the project they had just launched the harness in.

A path already covered by an existing grant is not asked again; malformed
arguments fall through to the tool's own error instead of prompting.

### Where grants live

A grant has two possible durable homes:

- `sessions.sandbox_grants` for `a` (allow for this session);
- `<cwd>/.agents/settings.json` → `access` for `p` (allow for this project).

At runtime both are merged into a process-wide registry in
`crates/tools/src/sandbox.rs`. `chat::run_turn` resets that registry from
`turn_grants(session)` at the start of **every turn**, so:

- `a` (session approval) persists and survives a resume of that session;
- `p` (project approval) survives a resume *and* applies to every new session in
  the same directory, because `turn_grants` reads project `access` entries;
- `y` (one-turn approval) does not survive the turn, let alone a resume;
- one project's grants cannot leak into another (the file is keyed by the
  resolved working directory).

The registry is process-wide because tools run inside `spawn_blocking`, where
the session value is not shared. A sub-agent running in the same project gets
the same project grants; its own session grants remain separate.

Project `access` entries in `<cwd>/.agents/settings.json` are applied as
sandbox grants.

### What a grant does

Two things, and both are needed:

1. **Sandbox** — `SandboxedCommand::new` binds write grants with `--bind p p`
   and read grants with `--ro-bind p p`, applied after the read-only `/` and
   after the project bind. Grants are ordered **widest-first** (fewest `/`),
   so a narrow read-only hole inside a writable parent is bound last and wins.
   Paths that no longer exist are skipped rather than failing the whole command.
2. **Policy** — `policy_for_session` prepends matching read/write rules, so the
   built-in file tools accept the same directory. Network access is controlled by
   the sandbox default, not by directory grants.

### `covers()`

`AccessGrant::covers(other)` decides whether an existing grant already
satisfies a new request: the same directory **or a parent of it**, with at least
as much access. It is what suppresses a redundant prompt.

```
write("/var/tmp/work")  covers  read("/var/tmp/work/sub/deep")   → true
read("/var/tmp/work")   covers  write("/var/tmp/work/sub")       → false
write("/var/tmp/work")  covers  write("/var/tmp/workshop")       → false  (sibling)
write("/var/tmp/work")  covers  write("/var/tmp")                → false  (parent)
```

The sibling case is the subtle one: `/var/tmp/workshop` starts with
`/var/tmp/work` as a string, so the check requires the next byte to be `/`.

Legacy stored network entries are ignored; shell networking is enabled by default.

### Grants are not an allowlist

A new session starts with **none**, except project-level `access` entries in
`<cwd>/.agents/settings.json`. They are not global, and are not inherited from
a parent session's `y`/`a` answers. `--prompt` and schedules use `DenyApprover`, so they
can never acquire one by asking.

## Project settings

Rules and project-scoped approvals are stored together in `<cwd>/.agents/settings.json`.
Interactive project approvals are appended to this file, alongside hand-written `deny` and
`ask` rules. Since grants are loaded from the project file, treat committed settings as
trusted policy: a project may share `allow` and `access` entries with its collaborators.

```json
{
  "deny": [ { "kind": "run_command", "pattern": "gradle" } ],
  "ask":  [ { "kind": "run_command", "pattern": "bun" } ]
}
```

```json
{
  "allow":  [ { "kind": "run_command", "pattern": "bun" } ],
  "access": [ { "path": "/abs/external", "write": true } ]
}
```

`kind` is `read_file`, `write_file`, `run_command`, `network`, or `tool` (the
stored-rule spelling `RunCommand` is also accepted). `access` is a directory
grant, the same shape as `sessions.sandbox_grants`, because a sandbox bind has no
`Rule` representation. An `allow` or `access` entry in a **repository** file is
parsed and **ignored with a warning** — silently dropping it would leave the user
believing a setting took effect. A malformed file contributes nothing and warns
once, the same as `mcp.json`.

### Why order decides whether a project rule works at all

The default profile ends in `allow_read("**")` and `ask_command("*")`. Anything
placed after those is unreachable. So `policy_for_session` builds:

1. the vault denies, then the session's directory grants plus the user's
   project-level `access` grants (merged into the sandbox registry at the start
   of every turn),
2. **the project's narrowing rules** — after the vault (cannot re-grant) but
   before the profile (must beat its catch-all),
3. **the user's `allow` rules** — granting, behind the vault, ahead of the
   profile,
4. the session's stored rules (the profile itself).

A project `deny` for `gradle` in position 4 would never fire; that bug existed
briefly and is pinned by `a_project_settings_file_can_deny_and_ask_but_never_grant`.

### The four answers

`Once`, `Session`, `Project`, `Deny` (`permissions::Approval`). For a tool or
command, `Project` inserts a live `allow` rule for the rest of the turn *and*
appends it to the user's file, so the next session starts already approved. For
`request_access`, it appends an `access` entry instead and installs the
corresponding sandbox bind; the grant is therefore project-scoped too, not only
session-scoped.

`MY_RUST_HARNESS_APPROVALS` overrides the approvals directory, which is what lets
a test keep its approvals out of the real `$HOME` (and lets the harness's own
tests write at all — a sandboxed command cannot write there).

## Worked examples

### "Why was `sed` refused?"

`default_session_rules(cwd)` contains `deny_command("sed")`, and command rules are
evaluated per program, so `cd x && sed -i …` is denied too. The denial message
names the target:

```
permission denied: command sed -i s/a/b/ x
```

The intended fix is not to approve it but to use `str_replace`, `read_lines`, or
`grep`. The rules encode that preference; approving `sed` for the session works
but goes against the grain of the profile.

### "Why was an outside path refused when the user named it?"

The default profile's `deny_read("/**")`/`deny_write("/**")` rejects every
absolute path outside the launch directory, `/tmp`, and the skills directory;
`request_access` is how the model turns that into an approval. A path denial
therefore names the path the model wrote (plus its resolved target when `~` or a
symlink changed it) and tells the model to call `request_access` — except for
`~/.agents/credential`, which stays denied even after a grant. A repeated
refusal carries the original reason forward, and the repeat cache is cleared
whenever a user approval or a successful `request_access` grows the rules: a
path refused earlier in the same turn can become allowed afterwards.

### "Why did it ask before writing, when reads are fine?"

Reads and writes are gated on different axes. Write *targets* are broadly
allowed (`allow_write("**")`), but `write_file` and `str_replace` are
`ask_tool`. So the prompt comes from the tool axis, not the path.

### "Why could it write anywhere in the repo?"

Route the question through the trap: is `sessions.permissions` empty? If yes,
the session is unrestricted and the default profile never applied. Check whether
the session came from an agent with no rules.

### "Why did my resumed session forget the approved directory?"

`y` is one turn only. Answer `a` for anything that must survive a resume; that
writes an `AccessGrant` to `sessions.sandbox_grants`.

### "Why is a tool I just added allowed?"

An unmentioned tool is allowed (the tool-axis exception). Add an explicit
`ask_tool`/`deny_tool` rule, or extend the default profile's catch-all region.

## Adding or changing rules — checklist

1. **Put the rule in the right place.** `default_session_rules(cwd)` for
   everything every session gets; an agent's `permissions` for a persona;
   `sessions.permissions` for a specific run.
2. **Mind the order.** First match wins. Denies usually go before allows; a
   session grant goes at the front.
3. **Match the resolved path.** The path tools are checked against
   `resolve_path`'s canonical, `~`-expanded form — the one `std::fs` will open —
   and the raw string as well when the two differ. A rule you add is matched
   against that form, not against the literal argument.
4. **Use a program rule for "never run X"**, a command rule for "this exact
   line is fine". The distinction is whitespace and shell syntax in the pattern.
5. **Remember the tool axis.** A path rule does not restrict a tool, and an
   unmentioned tool is allowed.
6. **Do not treat it as security.** Enforce hostility in the sandbox; use rules
   to nudge toward the built-in tools.
7. **Add a test.** `crates/permissions/test/permissions.rs` is wired with
   `#[cfg(test)] #[path = "../test/permissions.rs"] mod tests;`, which keeps
   access to private items.

## Where the code lives

- `crates/permissions/src/lib.rs` — `Verdict`, the iterative glob matcher.
- `crates/permissions/src/rules/` — `Action`/`ActionKind` (`action.rs`),
  `Rule`/`Decision` (`rule.rs`), `Policy`/`BashVerdict`/`allows_bash` (`policy.rs`),
  `parse_programs`/`parse_program_sites` (`command.rs`),
  `scoped_path_rules`/`default_session_rules(cwd)`/`vault_rules` (`defaults.rs`),
  `expand_tilde`/`resolve_path` (`paths.rs`),
  `load_settings`/`load_user_approvals`/`record_allowance`/`record_access_grant`
  (`settings.rs`), `AccessGrant`/`Approval`/`Approver`/`DenyApprover` (`grant.rs`).
- `crates/permissions/test/permissions.rs` — the rule and matcher tests.
- `crates/permissions/test/paths.rs` — tilde expansion and canonicalization.
- `crates/permissions/test/settings.rs` — the two settings files and the writer.
- `crates/chat/src/turn/policy.rs` — enforcement: `policy_for_session`,
  `turn_grants` (session + project grants), `action_for_tool` (with `resolve`),
  `with_resolved_paths`, `command_for_tool`, `access_grant_for_args`,
  `APPROVAL_TIMEOUT`.
- `crates/tools/src/sandbox.rs` — the grant registry and the bwrap/seatbelt
  confinement that makes grants real.
- `crates/store/src/sessions.rs` — `update_permissions`.
- `src/repl/turn.rs` — `StdinApprover`. `crates/tui/src/render/permission.rs` — the
  TUI panel. `src/schedule.rs` — `DenyApprover` for scheduled runs.
- `crates/agents/src/lib.rs` — the agent's `permissions` field.
- `crates/tui/src/app/util.rs` — `default_permissions()` for the `/agents add` form.