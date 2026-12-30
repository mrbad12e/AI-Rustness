# Tools

**Status: implemented.** What the model can actually *do*: the tool registry,
the built-in tools, the sandbox that confines them, and the process-wide knobs
they read.

Companion document: [`permissions.md`](permissions.md) — what the tools are
*allowed* to do. This one is about the tools themselves.

## At a glance

| You want to… | Look at |
| --- | --- |
| See every tool the model may call | [The catalog](#the-catalog) |
| Add a new tool | [Adding a tool](#adding-a-tool) |
| Understand `bash` confinement | [The sandbox](#the-sandbox) |
| Give a command access to another directory | [`request_access`](#request_access-and-directory-grants) |
| Know why output was cut off | [Output clipping](#output-clipping) |
| Know why a tool said "no database configured" | [The three process-wide knobs](#the-three-process-wide-knobs) |

### Privacy and permissions, in one paragraph

`crates/tools` enforces no permissions — it is told to run something and runs it.
The gate is upstream in `chat::run_turn` (see [`permissions.md`](permissions.md)).
A tool is only callable if it is in `tools()`, because that slice is copied
verbatim into the model's API request. Directory grants (`request_access`) and
permission rules are separate from what the tools themselves do.


## Tool selection and diagnostics

`chat::tool_guidance` adds a short selection guide to the outgoing system message
for each tool turn, including resumed sessions, custom personas and children. It
uses the final offered list, not the entire registry. It does not replace the
persona, change permissions, or persist another copy of the guide on resume.

An empty keyword search can suggest `semantic_search` once per corpus per turn,
only if a current vector from the configured source exists. Run-scoped note
searches never suggest a broader search. A grep miss can suggest `find_files`;
a shell timeout can suggest smaller steps, never an automatic retry. Hints
are part of the ordinary tool result, visible on replay. No extra model or
embedding call is made to choose them.

Two additional hints watch for repetition within one leader or child turn:
three consecutive identical literal misses suggest changing the query within
its scope; two identical successful `read_file` or `read_lines` results of at
least 16 KiB suggest a narrower range if `read_lines` is offered. Changed
arguments (including page boundaries), changed read contents, errors and
intervening results break the streak. Each hint fires at most once per turn.
The tracker keeps a fingerprint and a saturating counter, not the file text.

`/doctor` samples the latest 500 stored tool results across the database, not
500 user turns. Per tool it shows leader/child counts (including errors), total
errors and recognized empty searches (`grep`, `recall`, `note_search`,
`memory_search`, `semantic_search`). Empties are inferred from successful
result prefixes, not relevance judgments. Compare similar workloads before and
after a change; these counts alone cannot establish task success.

## TL;DR

| You want… | Look at |
| --- | --- |
| To know which tools exist | [The catalog](#the-catalog) |
| To add a tool | [Adding a tool](#adding-a-tool) |
| To understand `bash` safety | [The sandbox](#the-sandbox) |
| To give a command access to another directory | [`request_access`](#request_access-and-directory-grants) |
| To find a row by meaning instead of by words | [`semantic_search`](semantic.md) |
| To know why an output was cut off | [Output clipping](#output-clipping) |
| To know why a tool said "no database configured" | [The three knobs](#the-three-process-wide-knobs) |

The one-sentence version:

> **`tools()` describes them, `execute_tool()` runs them, and `sandbox.rs`
> confines the ones that leave the process.**

Two facts worth holding onto from the start:

1. **`crates/tools` enforces no permissions.** It is told to run something; it
   runs it. The gate is upstream in `chat::run_turn` (see `permissions.md`).
2. **A tool is only callable if it is in `tools()`**, because that slice is
   copied verbatim into the model's API request.

## Shape of the crate

```
crates/tools/
├── Cargo.toml
├── src/
│   ├── lib.rs        ToolSpec registry, execute_tool dispatch, implementations
│   └── sandbox.rs    SandboxedCommand, grant registry, bwrap/seatbelt profiles
├── test/
│   └── tools.rs      unit tests, wired via #[path] (private items visible)
└── tests/
    └── web_fetch.rs  integration test against a local TCP server
```

Dependencies: `glob`, `permissions` (for `AccessGrant`), `reqwest` (blocking),
`serde`, `serde_json`, `store` (knowledge tools), `todo`.

Notably **not** dependencies: `chat`, `tokio`. The knowledge tools are pure
database reads and writes, and the sandbox's async-free design keeps the crate
usable from `spawn_blocking`.

Style note: `crates/tools/src/*.rs` uses **tabs**, unlike most of the repo
(which uses 4 spaces). `cargo fmt --check` already reports many diffs here, so
do not run a repo-wide `cargo fmt` as a cleanup.

## The registry

```rust
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub parameters: Value,   // JSON Schema
}

pub fn tools() -> &'static [ToolSpec]
```

`tools()` returns a `&'static [ToolSpec]` backed by
`OnceLock<Vec<ToolSpec>>`. The `OnceLock` exists because `serde_json::Value` is
not const-constructible; `name` and `description` are `&'static str`.

Every schema sets `"additionalProperties": false`. Optional integers are parsed
with `positive_usize`, so `0` and negatives become `None` and the default
applies — `max_results: 0` does not mean "zero results".

`chat::run_turn` maps the slice into the API's `tools` array on every request:

```rust
let api_tools: Vec<ApiTool> = tools().iter().map(|t| ApiTool {
    r#type: "function".to_string(),
    function: t.clone(),
}).collect();
```

So **listing a spec is what makes a tool callable**. A `match` arm alone is
unreachable by the model.

## The dispatcher

```rust
pub fn execute_tool(name: &str, args: &Value) -> Result<String, String>
```

A flat `match` on `name`. Conventions that hold across every arm:

- **Missing or wrong-typed arguments** return `Err(String)` naming the tool:
  `"read_lines: missing 'path' argument"`. No panics — the model's JSON is
  untrusted input.
- **Unknown tool** returns `"unknown tool: <name>"`.
- **Defaults** are supplied in the arm, not the schema, so an omitted optional
  argument behaves the same as a wrong-typed one.
- **The result is always clipped**, on both the `Ok` and the `Err` side:

  ```rust
  result.map(clip_tool_output).map_err(clip_tool_output)
  ```

Errors are user-facing text, not error enums. That is deliberate: the string
goes back to the model as tool output, so it should read as an explanation.

## The catalog

### Reading

| Tool | Arguments | Notes |
| --- | --- | --- |
| `read_file` | `path`, `start`, `end` | UTF-8 only; the whole file, paged only above ~39k chars; `start`/`end` read a line range |
| `read_lines` | `path`, `start`, `end` | 1-based, inclusive; prefers over `sed -n`/`head`/`tail` |
| `read_image` | `path` | PNG/JPEG/GIF/WebP up to 8 MB; the turn attaches the bytes as a user part |

Both reads share one budget, `READ_MAX_CHARS` (39k) — just under the global
clip, because hitting that clip drops the middle of the result without saying
what was missed. `read_file` assembles the whole file and returns it **with no
page or footer** when it fits, so a normal file takes one call; only a file
larger than the envelope is paged, and then the footer names the range shown,
the total line count, and the `start` that continues it. A single line larger
than the entire envelope is shown clipped with a `grep` pointer, since no
`start` can make it fit. `read_lines` returns complete numbered lines and names
the next `start` when the range did not fit. `read_file` also accepts `start`
and `end` so one call can read any line range of a long file. Numeric strings
such as `"start": "500"` are read like numbers, not treated as missing.
`read_file`'s body is unnumbered so
it can be copied into `str_replace`; `read_lines` prints `N: line` per line. An
empty file returns `"<path>: (empty)"`.

`read_lines` clamps `end` into `start..=total`, but a `start` past the end is
reported (`start N is past the end of the file (M lines)`) rather than silently
clamped to the last line, which used to return the wrong part of the file.

### Writing

| Tool | Arguments | Notes |
| --- | --- | --- |
| `str_replace` | `path`, `old_str`, `new_str`, `replace_all` | the safest edit |
| `write_file` | `path`, `content` | creates or replaces; reports bytes written |

Both are `ask_tool` in the default profile, so both prompt.

#### `str_replace` is the most defensive code in the crate

It refuses a lot, on purpose — each refusal exists because the silent
alternative corrupts a file.

| Condition | Result |
| --- | --- |
| `old_str` empty | `old_str is empty; pass the exact text to replace` |
| no match | `old_str does not occur in the file.` + a diagnosis |
| >1 match and `replace_all` false | `old_str occurs N times (lines …); include more surrounding context…` |
| match starts or ends inside a word or number | `… would change only part of it` + the line |

The **torn-token** check is the interesting one. Replacing `let answer = 4`
inside `let answer = 42;` succeeds textually but rewrites half a number. So
each match is checked against the characters immediately outside it: if the
byte before the match is alphanumeric/`_` and `old_str` also starts with one (or
symmetrically at the end), the edit is rejected. `replace_all` does **not**
bypass this check — every match is validated first.

The **miss diagnosis** escalates through three explanations, cheapest first:

1. `crlf_hint` — the file uses CRLF, the snippet uses LF, and converting makes
   exactly one match. Reported first because a wrong-line-ending snippet also
   looks like a whitespace mismatch once trimmed.
2. `whitespace_hint` — some line equals `old_str` once surrounding whitespace is
   ignored. Reports the line number and tells the model to copy it as
   `read_lines` prints it.
3. `near_miss_hint` — for snippets of 3+ lines, reports how many leading lines
   matched and where they diverged: *"the first 4 lines match from line 12, but
   old_str line 5 is `X` while the file has `Y`; the snippet may skip text
   between the parts you copied."*

If none apply: *"old_str is not found; re-read the file (it may have changed)
and copy the exact text."*

On success it reports where the edit landed plus the three resulting lines, so
editing the *wrong* occurrence is visible in the result rather than passing
silently.

### Searching

| Tool | Arguments | Notes |
| --- | --- | --- |
| `list_dir` | `path`, `recursive`, `max_depth` (8), `include_hidden`, `max_results` (500) | paths relative to `path`; `d `/`f ` markers |
| `find_files` | `pattern`, `base` (`.`), `max_results` (500) | `glob` crate; `**` recurses |
| `grep` | `pattern`, `path` (`.`), `glob`, `ignore_case`, `fixed_strings`, `max_results` (100) | ripgrep, falling back to grep |

`list_dir` is a hand-written walk (`walk_dir`) so it can cap depth, skip hidden
entries, and stop at `max_results` without reading the whole tree. `grep` shells
out: `rg --line-number --no-heading --color never --with-filename -- <pattern>
<path>`, and falls back to `grep -r -n -I` when `rg` is missing *or* exits 127.
Exit code 1 means "no matches" and is reported as `No matches found.` rather
than an error — which is why it uses `run_output()` and interprets the status
itself. Each match line is clipped to `GREP_LINE_MAX_CHARS` (400) so one
generated or minified line cannot crowd out the others, and when `max_results`
truncates the list the footer says `showing N of M matching lines`.

### Shell

| Tool | Arguments | Notes |
| --- | --- | --- |
| `bash` | `command` | `bash -c <command>`, fresh shell per call |

It goes through `sandbox::run_command_with_timeout` and therefore through the
sandbox described below:

- **300 s** default cap (`COMMAND_TIMEOUT`), enforced on the process group. The
  model can override it per call with `timeout_secs`, clamped to 1–3600 s
  (`command_timeout`), so a long build does not need a harness change;
- **stdin closed**, so a tool can never consume the harness's terminal input;
- pressing Esc cancels a running command and kills its process tree; use Ctrl-B to
  keep a long command running as a managed background job;
- output clipped at 40k chars.

Each `bash` call uses a fresh shell. `workdir` applies only to that call. A timeout
reports the tail of stdout and stderr and suggests recovery steps.

### Foreground-only agent tools

Agents cannot launch, poll or stop managed jobs. The registry omits `background_exec`,
`background_poll` and `background_kill`; dispatch also rejects old calls. `bash` waits
for completion or timeout even for explicit long timeouts. `subagent` waits for the
report. Neither accepts `background: true`. User-operated TUI shells are separate.

<details>
<summary>Historical background job design (not available to agents)</summary>

`bash` accepts `background: true` and returns a job ID immediately (`bgN`). The optional
`log` argument overrides its managed `.log` path. For long commands that can overlap
other work, `workdir` selects another existing directory; it must be inside the launch
directory, `/tmp`, or a writable directory grant. Background jobs send a one-time
completion notification to the TUI and retain full output in the managed log. Use
`background_poll` (omit `id` to list jobs) or `background_kill` as needed. The same
controls also cover background sub-agent jobs (`agN`), described below.

- **the child is spawned by `SandboxedCommand`**, so background execution cannot
  drift from foreground `bash`: same sandbox argv, environment allowlist, home
  mask, and network decision;
- **`--die-with-parent` now names the harness.** The registry owns the child, so
  the tool call can return while the command keeps running, and nothing a job
  starts can outlive the harness. (A model cannot detach on its own: `nohup … &`
  and `setsid` both die with the sandbox, which the `bash` description no longer
  claims otherwise — it asks only for the redirection, which is still what keeps
  `DRAIN_GRACE` from delaying the result);
- **the job is inspected as a command**, on both axes: `Action::tool(name)` and
  `Action::run_command(command)`. `action_for_tool` and `command_for_tool` each
  carry a `background_exec` arm, so `deny_command("sed")` applies to a job
  exactly as it applies to `bash`. Dropping either arm has no visible symptom —
  the deny would simply stop firing — which is why
  `chat::turn::policy`'s test asserts both tools produce the same verdict;
- **only persistent grants may back a job.** bwrap fixes its mounts at `exec`,
  so a directory granted with a one-turn `y` would stay in the job's namespace
  for the job's whole life — the user answered "this turn only" and would get an
  hour. `run_turn` publishes `turn_grants(session)` as the *installed* set and
  `merge_grants(session.sandbox_grants, user_approvals)` as the *persistent* one
  (`set_persistent_grants`); `background_exec` refuses and names the fix
  (`request_access` for session/project access, or a foreground `bash`) when a
  directory is only in the first;
- **45 minutes max** (`BACKGROUND_TTL`), killed on the poll that notices it. The
  report tells the model to hand the command and the log path to the user
  instead, because a job that long is a human's decision;
- **four concurrent shell jobs** per session (`MAX_BACKGROUND_JOBS`); bwrap sets no
  memory or CPU ceiling of its own, so a model that could start sixteen builds (as the
  TUI's `crates/shells` allows a human to) would be a way to exhaust the machine.
  Background sub-agents use separate owner and process caps, so they never consume
  shell slots;
- **full output is managed.** `bash` accepts `background: true` and starts a job
  immediately. It creates a managed `.log` under the temp directory; `log` may
  optionally override that path. The job still has a bounded output tail for polls;
  the log holds the complete stdout/stderr stream;
- **session-owned.** Foreground children exclude the family through
  `SUBAGENT_EXCLUDED_TOOLS`; background children get only their documented read-only
  allowlist plus the poll/kill controls, with no launcher, so they cannot start jobs
  or address the leader's owner-scoped jobs. It is in `LOCAL_TOOLS`, never
  `WEB_TOOLS`, so a `repo` child could not pair a poll with a fetch;
- **two kinds, separate quotas.** Shell jobs keep `bgN` IDs, four-running-per-session
  cap, logs and adoption behavior. Background sub-agent jobs use `agN` IDs, cap two
  active jobs per owner and four active agent jobs per process, keep a bounded
  terminal report for 30 minutes (max eight terminal entries per owner), and expire
  after 45 minutes. List rows include `kind` (`shell` or `agent`) and a label, and
  `background_poll` by ID returns a stable bounded report without running the model
  again;
- **session-scoped** by `with_background_owner` (the `with_todo_owner` shape) and
  cleared by `clear_background_session` on session reset, switch, agent replacement
  and interactive exit. One session's id is not addressable from another; a poll or
  kill with a foreign or unknown ID reveals nothing about the job;
- **notifications outside the lock.** A per-side reaper notices exits and expiry on
  every `background_*` call, and a 500 ms monitor also reaps both kinds. The reaper does
  not drain shell buffers, so the final output is still reported once by the poll that
  reads it. Agent cancellation callbacks and listener notifications run
  after the registry lock is released; shell kill/clear retains its existing synchronous
  child handling, and joins stay outside the lock.

> **Not reused: `crates/shells`.** It is the right shape (`start`/`poll`/`kill`,
> bounded tail, outlives the turn) but it is deliberately unsandboxed — "these
> are the user's own commands" — so a model tool built on it would hand a job
> every credential bwrap hides. The poll/tail *code* is the pattern; `start()` is
> the trap.

</details>

### Directory grants

> **There used to be an `execute` tool** taking `program` + `args` and running it
> without a shell. It was removed because it bought nothing: the sandbox and the
> permission check were identical, so the only difference was that it could not
> expand `$VAR`, glob, or chain `&&` — every call it could make was expressible
> through `bash`, and arguments that legitimately contain `$` or `*` are the one
> case it handled better, at the cost of a second code path through
> `action_for_tool`, `command_for_tool`, the TUI's typed view, and the sub-agent
> tool lanes. One shell tool is one set of rules to reason about.

| Tool | Arguments | Notes |
| --- | --- | --- |
| `request_access` | `path`, `access` (`"read"` default, or `"write"`) | asks the user, installs a directory grant |

In the default command policy, dependency managers such as `cargo`, `npm`, and
`pip` are allowed so installs can run unattended. Direct download clients (`curl`,
`wget`) still prompt for approval; other unlisted programs remain ask-first.

This is the only tool that **forces a user approval even on an unrestricted
session** — the request *is* the consent question. Validation lives in
`sandbox::grant_directory`:

- the path must not be empty;
- it must canonicalize (bwrap cannot bind a missing path);
- the canonical form must not be `/`;
- it must be a directory.

On success the grant is installed in the process-wide registry
(`add_access_grant`, which widens an existing entry for the same path instead of
duplicating) and the tool returns:

> `read+write access to <path> is granted; bash can use it now. A one-turn
> approval ends with this turn, a session approval is kept on resume, and a
> project approval is kept for every session in this directory.`

Sandboxed commands have network access by default for dependency downloads. The
command permission profile still asks before programs such as `curl` and `wget`
run; approval allows the program but is not a per-host network restriction.

The full lifecycle — where grants are stored, how they are bound, `covers()` —
is in [`permissions.md`](permissions.md#directory-grants). The short version is
that `chat::run_turn` resets the registry from `turn_grants(session)` at the
start of every turn (session row plus the user's project-level `access`
entries), and `sandbox::ordered_grants` binds them deepest-last so a narrow
read-only hole inside a writable parent wins.

### Network

| Tool | Arguments | Notes |
| --- | --- | --- |
| `web_search` | `query`, `max_results` (5) | scrapes `html.duckduckgo.com/html/` |
| `web_fetch` | `url`, `max_bytes` (8192) | truncates the *download* |
| `generate_image` | `prompt`, `path`, `size`, `model` | writes a file and returns its path; `ask_tool` by default |

Both use `reqwest::blocking` with `user_agent("my-rust-harness/0.1.0")`, and both
are **denied** by the default profile.

These do **not** go through the sandbox — they are the harness's own HTTP
client. Shell commands also have network access, but their program names remain
subject to the command policy.

`web_search` parses the HTML with hand-rolled string scanning
(`extract_duckduckgo_results` → `extract_attr` → `strip_tags`), not an HTML
parser. It is therefore fragile against DuckDuckGo layout changes and returns
`No results for "…"` when the markers disappear. `web_fetch` uses
`resp.take(max_bytes)` so a huge body cannot exhaust memory, and appends
`... truncated` when the cap was hit.

### Decision prompts

`decision_ask` waits without a time limit while you choose an option or type a
reply. In unattended runs it returns immediately so the agent can continue.
`multiple_ask` still accepts `timeout_secs` and defaults to five minutes.

### TODO

| Tool | Arguments |
| --- | --- |
| `todo_add` | `title` |
| `todo_list` | `filter` (`all` \| `active` \| `completed`) |
| `todo_toggle` | `id`, `completed` |
| `todo_rename` | `id`, `title` |
| `todo_remove` | `id` |

Backed by **one process-wide** `MemoryTodoStore` (`todo_api()`), shared with the
TUI's docked TODO pane — so the list the user sees is the list these tools
mutate. It is in-memory only: the list lasts for the process and is not
persisted across restarts.

**Items are owner-scoped.** A `Todo` carries the session id that created it
(`owner`) and a display label (`owner_label`). `chat::run_turn` wraps each
blocking tool call in `tools::with_todo_owner`, so `todo_list` and id resolution
only ever see the calling session's items. A sub-agent's checklist therefore
cannot appear in the leader's plan, and a full id from another session is
refused rather than resolved. The UI snapshot still carries every group plus
`main_owner`, so the pane can label them; the title, progress bar, and status
gauge count only the presented session.

IDs resolve leniently *within the owner*: `resolve_todo_id` accepts a full UUID
or any unique prefix of either the full UUID or the full UUID's short handle
that `todo_list` prints. An empty id is rejected and an ambiguous prefix lists
its candidates.

`todo_list` reports the filter it applied *alongside* that owner's totals, so a
filtered view cannot be mistaken for the complete list.

`todo:*` targets in the permission profile map here: `todo_list` is a
`ReadFile` on `todo:todos`, and the mutators are `WriteFile` on the same
synthetic target.

### Knowledge

| Tool | Arguments | Reads/writes | Needs a DB |
| --- | --- | --- | --- |
| `recall` | `query`, `limit` (8) | `messages` + FTS | yes |
| `note_add` | `body`, `kind`, `subject` | `notes` | yes |
| `note_search` | `query`, `limit` (10) | `notes` + FTS | yes |
| `memory_add` | `body`, `kind`, `scope`, `subject` | Markdown files | **no** |
| `memory_search` | `query`, `limit` (10) | Markdown files | **no** |
| `semantic_search` | `query`, `kind`, `limit` (8) | the embedding index | yes (+ network) |

### Delegation

| Tool | Arguments | What it does |
| --- | --- | --- |
| `subagent` | `task` and `agent` (required), `scope`, `effort`, `model`, `provider` | Runs one task in its own session and returns the child's final message |

`subagent` is the one tool **not** executed by `execute_tool`: it needs to await a
whole nested turn, and `execute_tool` is synchronous. `chat::run_turn` intercepts
the name the same way it already special-cases `request_access`, while the spec
stays in `tools()` so the model is offered it. The mechanics live in
[`subagents.md`](subagents.md); what matters here is the two structural limits
this crate defines:

- `SUBAGENT_EXCLUDED_TOOLS = ["subagent", "request_access"]` and
  `subagent_tools(available)` filter the child's tool list from the *parent's*, so a
  sub-agent cannot delegate again and cannot raise an access prompt nobody is
  there to answer.
- The child is a real session (`sessions.parent_id` / `sessions.agent`), so its
  transcript survives the turn and `--resume` can open it.

What the tool may *do* is still decided by `permissions`: the tool axis governs the
call, and the child's own rule set — its agent's rules bounded by the parent's
denies — governs everything it then attempts.

`recall` distinguishes "no match" from "nothing indexed" — the second means the
transcript index is empty and the search cannot be trusted yet — and prints the
indexed count so the difference is visible.

`note_search` does the same with the stored-note count.

`memory_*` are file-backed (`<project>/.agents/memory/*.md`,
`$HOME/.agents/memory/*.md`) and need no database at all. `memory_add` echoes
the path it wrote and whether the entry will be injected into later sessions.
The full model — notes as inbox, memory as permanent record, `/dream` as the
sorting pass — is documented in [`notes-memory-dream.md`](notes-memory-dream.md).
That document is the authority on the knowledge layer; this one only records
which tool maps to which store.

`semantic_search` is the optional fourth one: it ranks by cosine similarity
instead of by term, so it finds a paraphrase. It needs an `[embedding]` section in
`.agents/config.toml` and a filled index (`/embed`), and with either missing it
refuses with a sentence naming the keyword tool for the same corpus rather than
returning an empty result — "no match" and "this layer is off" have to stay
distinguishable, or the model concludes the fact is not stored. There is no
target axis for it: the one network call it may make goes to the configured
embedding endpoint, a destination this layer cannot name without duplicating
`app`'s config reading. Design: [`semantic.md`](semantic.md).

## Output clipping

One tool result must not be able to fill the context window. `bash` dumping a
large file used to do exactly that.

| Constant | Value |
| --- | --- |
| `MAX_TOOL_OUTPUT_CHARS` | 40,000 |
| `TOOL_OUTPUT_HEAD_CHARS` | 32,000 |
| `TOOL_OUTPUT_TAIL_CHARS` | 8,000 |

The head and tail are both kept because the beginning usually names the problem
and the end usually carries the error or the most recent output. The middle is
replaced by a marker:

```
[tool output truncated: 123456 characters omitted; showing the first 32000 and the last 8000]
```

Counting is in **characters**, not bytes, and the slice points are found via
`char_indices`, so a multi-byte boundary cannot panic. `tail_start <= head_end`
short-circuits to the original text.

Per-tool caps (apply *before* the global clip): `list_dir` 500 entries,
`find_files` 500 paths, `grep` 100 lines, `web_fetch` 8 KiB, TODO lists and
knowledge searches by `limit`. Each truncation is announced inline
(`... truncated at 500 entries`), so a capped result is never mistaken for a
complete one.

## The sandbox

`sandbox.rs` is where a tool stops being trustable. It wraps a `Command` in a
platform sandbox when one is available.

```rust
pub struct SandboxedCommand {
    command: Command,
    timeout: Duration,
    limits: ResourceLimits,
    masked_home: Vec<String>,
    masked_runtime: Vec<String>,
}
```

There is no unsandboxed variant — see "Neither available" below.

### Platform profiles

**Linux — bubblewrap** (`bwrap`, used if found on `PATH`), optionally preceded by
`prlimit` when a resource ceiling is configured:

```
prlimit --as=<bytes> [--cpu=<secs>] [--nproc=<n>] --   only when limited
--die-with-parent --new-session   (host network namespace)
--tmpfs /                the root is a whitelist, not a read-only host
--ro-bind /usr /usr ...  system tree read-only
--dev /dev  --proc /proc
--bind /tmp /tmp         host /tmp writable
--bind <project> <project>
--bind|--ro-bind <grant> <grant>   per grant, widest first
--chdir <project> -- <command> <args>
```

Resource ceilings are `RLIMIT_AS` (on by default, 8 GiB), `RLIMIT_CPU` and
`RLIMIT_NPROC` (both off), set by `HARNESS_SANDBOX_MEMORY_MB`,
`HARNESS_SANDBOX_CPU_SECS` and `HARNESS_SANDBOX_MAX_PROCS`; `0` disables a
dimension. A configured ceiling that cannot be applied refuses the command
instead of running it unbounded. Details: [`sandbox.md`](sandbox.md#resource-limits).

`--tmpfs /` makes the host `/tmp` absent, and the root is read-only, so `/tmp` is
bound through read-write: that keeps `cargo test`, `mktemp` and anything that
expects a scratch dir working, and the files land in the real `/tmp`, so the file
tools and `Ctrl-B` can see them.

**macOS — seatbelt** (`sandbox-exec -p <profile>`), roughly:

```
(deny default)
(allow process*)
(allow file-read*)
(allow file-write* (subpath "<project>"))
(deny file-write* (subpath "<project>/.git"))
(allow file-write* (subpath "<grant>"))   per write grant
(allow network*)
```

Note the asymmetry: on macOS every read is allowed, so read grants need no
profile line at all. On both platforms `.git` is protected from writes.

**Windows — AppContainer + Job Object.** The child runs under a stable
`my-rust-harness-sandbox` profile whose SID is granted the project, temp, the
toolchain caches, skills and session grants with `icacls`; `%USERPROFILE%` is
not granted, and the network capabilities are attached so package managers can
fetch dependencies. A Job Object fixes the tree kill on timeout and the resource ceilings.
Because the security-capabilities attribute cannot go through
`std::process::Command`, the backend calls `CreateProcessW` itself. See
[`sandbox.md`](sandbox.md#windows-appcontainer-and-a-job-object).

**No backend available** → `SandboxedCommand::new` returns an error and nothing
runs. There is deliberately no unsandboxed fallback: a plain spawn would hand a
granted interpreter the real `$HOME`, the network, and every inherited secret,
and it would do so silently. The type cannot represent an unsandboxed command,
so there is no `is_sandboxed()` to check — callers either get a confined command
or an error, and the sandbox tests skip on an error.

### Running is bounded

`run_output()` is carefully written, and the comment says why:

- stdout/stderr are read on **background threads**, not via
  `Command::output()`. `output()` blocks until *every* writer closes the pipe, so
  `sleep 8 & echo launched` took eight seconds even though the shell had already
  exited. Here the reader threads get `DRAIN_GRACE` (250 ms) after the child
  exits and then whatever arrived is returned.
- the child is polled every 10 ms (`POLL_INTERVAL`);
- at the command's timeout (default `COMMAND_TIMEOUT`, 300 s; `bash` may set
  1–3600 s per call) the **process group** is killed (`kill -KILL -<pid>`, then
  `child.kill()`), and the call returns a `TimedOut` error carrying the last
  2,000 characters of stderr;
- `stdin` is always `Stdio::null()`.

Two entry points, different exit-code semantics:

| Method | Nonzero exit |
| --- | --- |
| `run()` | becomes an `Err` (`command exited with status …: <stderr>`) |
| `run_output()` | returned as-is in `Output.status` |

`grep` needs the second: exit 1 means "no matches", which is a normal result.
`with_timeout` overrides the cap: `bash` uses it for the model's `timeout_secs`,
and tests use it so they do not wait 300 s.

## The three process-wide knobs

`execute_tool(name, args)` takes no context, which keeps it trivial to call from
`spawn_blocking`. Everything it needs to know about the outside world arrives
through `OnceLock`s set once at startup:

| Setter | Static | Set by | Used by |
| --- | --- | --- | --- |
| `set_knowledge_db(path)` | `KNOWLEDGE_DB` | `src/main.rs:696` | `recall`, `note_*` |
| `set_memory_roots(project, home)` | `MEMORY_ROOTS` | `src/main.rs:701` | `memory_*` |
| `set_system_memory_root(dir)` | `SYSTEM_MEMORY_ROOT` | `src/main.rs:702` | `memory_*` (machine-wide, read-only) |
| `configure_semantic(config)` | `semantic::CONFIG` | `app::semantic::install` | `semantic_search` |
| `sandbox::with_grant_scope` / `ToolContext` | thread-local tool context | `chat::turn` per tool call | `execute_tool_in`, `bash`, background jobs (directory grants only) |
| `sandbox::set_access_grants` / `add_access_grant` | `ACCESS_GRANTS` | tests and direct callers | compatibility path when no scoped context is installed |

Each setter returns `bool`, and **only the first call takes effect**. That is a
feature for tests — one test cannot redirect another mid-run — and a constraint
to remember: you cannot repoint the database or the memory roots at runtime.

A turn captures its directory grants once into a `GrantSnapshot` and passes a
`ToolContext` to `tools::execute_tool_in`, which installs the grants and the
owner/label/note scopes for one synchronous call. An empty snapshot stays
empty and does not fall back to the ambient registry. The scope is thread-local:
it does not cross an `.await`, and a `spawn_blocking` worker must call
`execute_tool_in` on its own thread to see the same context. Direct callers still
use `execute_tool(name, args)` with the ambient registry.

`knowledge_store()` opens a **fresh connection per call** rather than sharing
one, because tools run inside `spawn_blocking` and `store::Store` is not `Sync`.
When no database is configured it returns a clean error instead of panicking:

> `this tool needs the harness database, but none is configured in this build`

The tests rely on that message.

`memory_store()` falls back to the process CWD when no roots are configured, so
a binary that forgot to call the setter still behaves sensibly — but tests must
set the roots, or they would write Markdown into the developer's repository or
`$HOME`.

## Adding a tool

Two edits in `crates/tools/src/`, both required:

1. **A `ToolSpec` in `tools()` (`spec.rs`)** — name, description, JSON Schema. The schema
   should set `"additionalProperties": false`, and optional integers should be
   read with `positive_usize`.
2. **A `match` arm in `execute_tool()` (`dispatch.rs`)** plus the implementation
   function in the matching family module (`file.rs`, `search.rs`, `web.rs`,
   `todos.rs`, `knowledge.rs`, `memory.rs`).
   Extract required arguments with
   `args.get("x").and_then(Value::as_str).ok_or("name: missing 'x' argument")?`.

Then, to make it available:

3. **Decide its permission.** An unmentioned tool is allowed (see the tool-axis
   exception in `permissions.md`). Add `allow_tool`, `ask_tool`, or `deny_tool`
   to `default_session_rules()` — and make sure the `ask_tool("*")` catch-all
   stays *after* your rule, or it will shadow it.
4. **Give it a target action** if it touches a path, command, or URL:
   `crates/chat/src/turn/policy.rs::action_for_tool` (and `command_for_tool` for
   anything that runs a command line). A tool with no filesystem/command/network
   target returns `None` from `action_for_tool`, and the tool axis decides it.
   Do not invent a target "for safety" — a wrong target denies the tool by
   accident.
5. **Add a test** to `crates/tools/test/tools.rs`. If it installs or clears
   directory grants, hold `grant_guard()` — `ACCESS_GRANTS` is process-wide and
   one test's `set_access_grants(vec![])` would otherwise pull a directory out
   from under another test's command.

### A worked example

```rust
// 1. in tools()
ToolSpec {
    name: "line_count",
    description: "Count the lines in a UTF-8 file.",
    parameters: json!({"type":"object","properties":{
        "path":{"type":"string","description":"Path of the file."}
    },"required":["path"],"additionalProperties":false}),
},

// 2. in execute_tool()
"line_count" => {
    let path = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or("line_count: missing 'path' argument")?;
    line_count(path)
}

// and the impl
fn line_count(path: &str) -> Result<String, String> {
    let content =
        fs::read_to_string(path).map_err(|e| format!("line_count({}): {}", path, e))?;
    Ok(format!("{}: {} lines", path, content.lines().count()))
}
```

## Things that will bite you

**`try_redirect_to_builtin` is dead code.** `lib.rs:424` builds suggestion
strings (`read_file(path=…)`, `list_dir(path=…)`) for pure shell duplicates of
the built-ins, but **nothing calls it** — not even the `bash` arm. It is also
wrong if wired up as-is: it takes the path from the lowercased copy of the
command, and for `wc -l` it reads `parts[0]` where it means `parts[1]`. Either
wire it into the `bash` arm properly or delete it. It is not a test fixture like
`decoy_checksum_seed` is.

**`decoy_checksum_seed` *is* a deliberate fixture.** `lib.rs:1057`,
`#[allow(dead_code)]`, exists to exercise grep/`read_lines`/`str_replace`. Do not
delete it as dead code.

**Relative paths resolve against the launch CWD**, not a configurable root.
Every tool — and `bash`'s `--chdir <project>` — agrees on that directory.

**`grep` and `list_dir` are read paths that run a process.** They go through
`SandboxedCommand` like `bash` does, so they inherit the same `/tmp` and grant
rules. A read-only session still runs them; they just cannot write.

**A tool error is model-visible text.** It is appended to the transcript as tool
output and replayed to the model on the next round. Write it as an explanation
the model can act on, the way `str_replace`'s diagnoses do.

## Where the code lives

- `crates/tools/src/lib.rs` — the module facade and the test wiring.
- `crates/tools/src/spec.rs` — `ToolSpec`, `tools()`, `SUBAGENT_EXCLUDED_TOOLS`,
  `subagent_tools()`, the `OnceLock` config knobs.
- `crates/tools/src/dispatch.rs` — `execute_tool()`, `clip_tool_output`,
  `positive_usize`, `try_redirect_to_builtin`.
- `crates/tools/src/{file,search,web,todos,knowledge,memory}.rs` — the tool
  families: files and `str_replace`, directory/search tools, web fetch/search,
  `todo_*`, `recall`/`note_*`, `memory_*`.
- `crates/tools/src/sandbox.rs` — `SandboxedCommand` (`new_with_grants` for an
  explicit snapshot), `run_command`, `GrantSnapshot` and the grant registry
  (`with_grant_scope`, `set_access_grants`, `add_access_grant`, `access_grants`,
  `ordered_grants`), `grant_directory`, the bwrap and seatbelt profiles,
  `COMMAND_TIMEOUT`.
- `crates/tools/src/context.rs` — `ToolContext` and `execute_tool_in`, the
  explicit per-call grants and identity entry point.
- `crates/tools/test/tools.rs` — unit tests. `crates/tools/tests/web_fetch.rs` —
  the HTTP integration test.
- `crates/chat/src/turn/inner.rs` — calls `tools()` to build the request, calls
  `execute_tool_in` via `spawn_blocking` with the turn's `ToolContext`, maps tool
  names to permission actions.
- `crates/permissions/src/rules/` — the rules that gate each tool (`action.rs`,
  `rule.rs`, `policy.rs`, `command.rs`, `defaults.rs`, `grant.rs`).
- `crates/store/src/{notes,memory,dream,recall}.rs` — what the knowledge tools
  talk to.
- `crates/todo/src/lib.rs` — the `TodoApi`/`MemoryTodoStore` behind `todo_*`.