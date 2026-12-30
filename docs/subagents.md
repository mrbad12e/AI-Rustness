# Sub-agents

**Status: implemented.** Delegation: the model hands one self-contained task to a
*sub-agent* that runs in its own session, with its own system prompt, its own tool
loop, and its own context window — and gets back only the final report.

The motivating case: *"`@explorer find how permissions flow from the tool call to
the store`"*. Done inline, that means one model reading fifteen files into **this**
conversation's context. Done as a delegation, the exploration happens elsewhere and
what lands here is a paragraph.

Companion documents: [`tools.md`](tools.md) (the `subagent` tool as a tool),
[`permissions.md`](permissions.md) (what the child may do).

## At a glance

| You want to… | Look at |
| --- | --- |
| Delegate from a prompt | [`@<agent>` now means "delegate"](#the-user-facing-change-agent-means-delegate) |
| Know what the child may do | [The rules a child runs under](#the-rules-a-child-runs-under) |
| Choose provider/model/persona | [`agent` / `model` / `provider`](#choosing-provider-model-and-persona) |
| Keep a web researcher out of the repository | [Lanes (`scope`)](#lanes-scope) |
| Share findings between sub-agents | [The notes bus](#the-notes-bus) |
| Find a sub-agent's transcript afterwards | [The child is a real session](#the-child-is-a-real-session) |
| Know why it cannot delegate further | [Two guarantees that are code](#two-guarantees-that-are-code-not-prompt) |

The one-sentence version:

> **`chat::subagent::run_subagent` creates a child session, runs one nested tool
> loop on it, and returns the child's last assistant message as the parent's tool
> result.**


## TL;DR

| You want… | Look at |
| --- | --- |
| To delegate from a prompt | [`@<agent>` now means "delegate"](#the-user-facing-change-agent-means-delegate) |
| To know why `@explorer` did not change the session | [It is one turn, not activation](#how-to-reach-a-sub-agent) |
| To know what the child may do | [The rules](#the-rules-a-child-runs-under) — this is the part to get right |
| To run a sub-agent on another provider or model | [`agent` / `model` / `provider`](#choosing-provider-model-and-persona) |
| To keep a web researcher out of the repository | [`scope`](#lanes-scope) |
| To share findings between sub-agents | [The notes bus](#the-notes-bus) |
| To find a sub-agent's transcript afterwards | [`sessions.parent_id`](#the-child-is-a-real-session) |
| To know why it cannot delegate further | [No recursion](#two-guarantees-that-are-code-not-prompt) |

The one-sentence version:

> **`chat::subagent::run_subagent` creates a child session, runs one nested tool
> loop on it, and returns the child's last assistant message as the parent's tool
> result.**

## The user-facing change: `@agent` means delegate

Before this feature, `@reviewer check this diff` attached the persona's prompt as
an `<agent>` block and the *current* model adopted the role for that turn. Same
model, same context window, same session: the mention was a label, not a
delegation. For `@explorer` — whose entire point is "go read a lot of files so I
don't have to" — that was the wrong behaviour.

`mentions::expand` now emits `<agent … run="subagent">` with an explicit
instruction to call the `subagent` tool with `agent="<name>"`, followed by the
persona's own instructions inside `<instructions>`. Two details:

- **The fallback stays.** The block says "if this session has no `subagent` tool,
  adopt these instructions for this turn instead", which is exactly what a nested
  run sees (a child is not offered `subagent`). So an `@agent` mention inside a
  sub-agent's task still works.
- **The tags are defused.** A persona prompt containing `</agent>` or
  `</instructions>` used to be able to close its own wrapper and have the rest read
  as harness prose. `defuse_block_close` neutralises closers in every block body
  (agent, file, directory). This was a pre-existing hole; the delegation framing
  made it worth closing.

Delegation is still **one turn**. It does not activate the agent, does not change
the session's prompt, and does not touch `sessions.permissions`. `/agents <name>`
is still what activation means.

## How to reach a sub-agent

1. **`@<agent>` in a prompt** — the mention block tells the model to delegate to
   that agent. Works in the REPL, `--prompt`, and the TUI, because all three go
   through `repl::run_once_with`.
2. **The model decides** — the system prompt says to use `subagent` when a request
   would otherwise mean reading many files, and to do the work directly when it is
   one edit. This is a heuristic, not a rule.

Both paths require an explicit `agent` from `list_subagents` or `/agents`.
`general` is an ordinary name: it works only if installed. If no agents are
installed, do the work directly or install an agent first.

## Choosing provider, model, and persona

`SubagentRequest` parses the tool arguments; `HarnessSubagentHost` (in `src/subagent.rs`)
resolves them. Precedence, per field:

| Field | 1st | 2nd | 3rd |
| --- | --- | --- | --- |
| provider | `provider` argument | agent's `provider` | parent's provider |
| model | `model` argument | agent's `model` | parent's model |
| instructions | agent's `system_prompt` | standalone sub-agent prompt | — |

So "send cheap exploration to a small model on another provider" is
`subagent { task, agent: "explorer", provider: "local", model: "qwen3-4b" }`, and it
needs no new agent file.

Agents can also declare an ordered `fallbacks` list of provider/model pairs in their
JSON definition. On retryable request failures, the child switches targets in order
while preserving its session and tool history. An absent `fallbacks` field inherits
the process-wide `[[fallback]]` entries from `.agents/config.toml`; an explicit empty
list disables fallback for that agent. Provider credentials and protocol dialects are
resolved from the saved provider configuration. The web dashboard exposes these
ordered alternatives in the agent editor.

The **host** is a trait (`chat::SubagentHost`) implemented in the binary, because the
decision needs things `crates/chat` deliberately does not own: the provider table in
`~/.agents/config.json`, the agent files in `~/.agents/agents/`, and API keys. The
chat crate owns the conversation (prompt, nested loop, transcript, report).

Two host behaviours worth knowing:

- **API keys**: a child on the *parent's* provider borrows the parent's key, which
  `run_turn` passes down; keys live in the config file and the parent's may have come
  from the command line. A child on a *different* provider reads that provider's key
  from the config.
- **No host installed** means delegation is unavailable (`NoSubagentHost` returns an
  error), **not** an unrestricted fallback. A default that grants more than the parent
  had is the one thing this must never do.

## The rules a child runs under

This is where a delegation could become a privilege escalation, so it is code, not
prompt text. `src/subagent.rs::bounded_rules(parent, agent, cwd)`:

| Parent | Agent | Child gets | Why |
| --- | --- | --- | --- |
| unrestricted (no rules) | has rules | the agent's rules | nothing to lose; the agent defines the job |
| restricted | has rules | **parent's denies, then the agent's rules** | naming a permissive agent must not widen the session |
| restricted | no rules | the parent's rules verbatim | an empty list means *unrestricted* to `run_turn`; falling through would open the child |

Two deliberate asymmetries:

- Only the parent's **denies** are inherited, never its allows. Inheriting allows
  would hand a read-only explorer a writer's permissions — the same escalation from
  the other direction.
- `ask` rules are **not** inherited. A child cannot answer an `ask` (nobody is
  watching), so carrying one over would only produce a denial with a confusing
  reason. The child's approver is `DenyApprover`, and the excluded `request_access`
  tool means it cannot raise a prompt at all.

One allow is re-applied: the **absolute spelling of the launch directory and
`/tmp`**. The default profile expresses that grant as `deny_read("/**")` followed
by `allow_read("<cwd>/**")`; carrying the deny but not its allow made the child
refuse `write_file /repo/src/main.rs` even when its agent allowed the relative
form — and the child shares the parent's cwd and `bash` sandbox, so it could
already reach that path through the shell. `bounded_rules` probes the parent's own
policy for `<cwd>/probe` and `/tmp/probe` and only re-adds the scope where the
parent itself permits it, so an older or custom profile that really means "no
absolute paths" keeps that restriction on the child too.

The rules are written **onto the child's session row** (`NewSession.permissions`),
not merely held in the runner, because `chat::run_turn` builds its `Policy` from
`session.permissions` — and an empty list there means `Policy::allow_all()`.

What the *model* may run is the other axis: `subagent` is governed by the parent's
tool axis (`action_for_tool` returns `None` for it, so there is no path target). The
default profile allows it — delegation is not a new capability, since the child's own
calls are checked — because an `ask` there would open a prompt for the very action
the user delegated to avoid.

## Two guarantees that are code, not prompt

A model can argue with an instruction, so neither of these depends on one.

**No recursion.** `tools::subagent_tools(parent_tools)` filters the child's tool
list from the parent's, minus `SUBAGENT_EXCLUDED_TOOLS`, so the request has no
`subagent` in it at all. The depth counter (`MAX_SUBAGENT_DEPTH = 1`, a thread-local
set by `deeper()`) is the second lock: a user turn is depth 0 and a child is depth 1,
and `run_subagent` refuses at the cap. The thread-local rather than a parameter keeps
`run_turn`'s signature stable across the REPL, the TUI, and schedules, and it is
restored on unwind so a panicking child cannot make its parent look like a child.

**An unbounded run.** There is no per-delegation call cap. A child explores until it
writes its report; it is bounded by its own context window, the per-command timeout
(`COMMAND_TIMEOUT`), and the depth cap, not by a step budget. An earlier
`MAX_SUBAGENT_STEPS = 24` refused the 25th call with a tool error, which cut off
legitimate exploration mid-batch (a 24-call `@explorer` run on this repository hit it)
and turned the rest of the run into budget errors. `StepCounter` now only records how
many calls ran, for the report; `run_turn` passes `None` just as before.

## Lanes (`scope`)

A delegation carries a `scope` that narrows the child's tool list to one lane:

| `scope` | Keeps | Drops |
| --- | --- | --- |
| `repo` | file tools, `bash` | `web_fetch`, `web_search` |
| `web` | `web_fetch`, `web_search` | file tools, `bash` |
| `all` (default) | everything | — |

`tools::subagent_tools_scoped` applies the filter after `subagent_tools`, so the
exclusions are still enforced. Knowledge tools (`recall`, `note_*`, `memory_*`)
and `todo_*` are kept in every lane: they are the delegation's coordination
channel, not a repo or network capability. The scope is a *tool-list* bound; the
agent's permission rules still decide what a kept tool may touch.

`todo_*` being present does **not** make the list shared. Each item is owned by
the session whose turn created it (`tools::with_todo_owner` sets the owner from
`session.id`), so a child's checklist stays out of the leader's `todo_list` and
the leader's ids are not resolvable from the child. The TUI groups the items by
owner and reports only the presented session's progress. Notes are the bus;
TODOs are per-session scratch state.

This is the fix for the observed overlap where an `external-scouter` child spent
about a quarter of its calls re-reading repository files an `explorer` had
already mapped: a web task can now be delegated with `scope: "web"`, which makes
the local tools unavailable rather than merely discouraged.

## The notes bus

Notes are the shared bus for one delegation tree. `run_turn` computes the *root*
session id — the leader's id for a child, its own id for a leader — and
`tools::with_note_scope` tags every `note_add` with it. `note_search` accepts a
`scope` argument:

- `all` (default): every live note, as before.
- `run`: notes tagged with this run plus untagged notes.

So an explorer can `note_add` its map, and a later scouter or builder can
`note_search` with `scope: "run"` and read it without the leader copying the
report into every task. The leader sees the same pool, because it tags notes with
its own id. Untagged notes are included, so hand-written or pre-scope notes are
never hidden from a run search.

The child prompt spells this out and tells the child to record durable findings
before it finishes; the leader is told to curate stable facts into memory itself.

Two things are pushed rather than pulled, because a pull costs a request:

- The prompt carries an **"Already established this run"** block built from
  `Store::notes_in_run` — up to 8 notes, subject ≤40 chars and first body line
  ≤90 chars, `…`-truncated. Worst case is a few hundred tokens, less than one
  `note_search` call answers with.
- The report carries a **`run_notes` digest** of the notes written during that
  child's run, so the leader learns what the child found without searching for
  it. The block is appended after the answer, never before it.

## A refusal is final

`permission denied` used to read like a transient error, so a model re-asked —
and each re-ask is a full request. Observed: a delegation issued four `bash ls`
calls in three seconds, the burst tripped the provider's rate limit, and the run
died with every tool call it had made unexported.

Two changes:

- The refusal text (built by `denied_result` / `refused_result` in
  `crates/chat/src/turn/policy.rs`) says the decision is not transient and cannot
  succeed this turn; a denied `bash` additionally names the file tools that work
  instead. The child prompt states the same rule up front.
- `run_turn` keeps a per-turn set of `(tool, target, reason)` refusals. A repeat
  is still written to the store, because every tool call needs a result row, and
  still pushed to history, because the assistant message holding that `tool_call_id`
  is already there and a provider rejects an unanswered call — but it is answered
  with `refused_result` ("already refused this turn") instead of a fresh
  explanation, and the observer says what happened.

Only a refusal the **policy** made is remembered. A refusal the **user** made
(`Approval::Deny`) is not, and neither is an approval timeout: the first answers
one prompt, and the second may just be a UI that is slow or absent, so neither
proves that asking again would fail. Those repeats are re-asked and re-explained
in full, which is what keeps a timeout recoverable.

The tool list itself is **not** pruned: `api_tools` is built once per turn and
never rebuilt, because mutating it invalidates the provider's prompt cache. The
model keeps being offered the tool and is told in words that asking is wasted.

## The child is a real session

`run_subagent` calls `store.create_session`, so the delegation leaves a transcript.
Migration `009_subagents.sql` adds two columns:

| Column | Meaning |
| --- | --- |
| `sessions.parent_id` | the session that delegated; `''` for a user session |
| `sessions.agent` | the persona it ran as; `''` for none |

Both are display/grouping metadata: the instructions are already in
`system_prompt` and the rules already in `permissions`, so **nothing re-reads the
agent file at run time**. There is no foreign key on `parent_id` on purpose — deleting
a parent must not cascade away a child's work.

The report names the child's session id, so a human can `--resume` it: the transcript
is the evidence for the answer, and a report you cannot check is a report you have to
take on faith.

## What the parent sees

The child's exploration stays out of the parent's context; only the report lands. But
the parent's *user* should still be able to watch, so `DelegationObserver` forwards the
child's tool calls, thinking, and messages to the parent's observer **labelled**:

```
→ subagent:explorer:grep   (tool call)
│ [subagent:explorer] …
delegating to agent 'explorer': find how permissions flow … 
sub-agent 'explorer' finished (6 tool call(s), session 0199…).
```

Without the label, a sub-agent's reasoning appears in the transcript as if the parent
had done it, which is precisely the confusion delegation is meant to remove.

The report itself is `SubagentReport::to_tool_text()`:

```
sub-agent 'explorer' finished after 6 tool call(s) using aliyun/qwen3-max (session 0199ab…).
adapter: Legacy; effort: low; duration: 12.50s; completed requests: 4; reasoning chars: 135; tokens in/out: 4200/531; reasoning tokens: N/A
prompt token estimates (sum): instructions 900; notes 160; tool schemas 1800; history 1000 (first 0 → last 650); tool calls per reply: [1, 3, 2, 0]

<the child's last assistant message>
```

The completion notice and tool result summarize the child loop, including tool time.
Completed requests count decoded chat replies, not HTTP retries or failed attempts.
Effort is the child's requested setting, not a claim that the provider honored it;
levels are a common vocabulary, and the provider/model adapter may map a requested
level to its nearest supported value or to a switch-only behavior.

Reasoning characters count Unicode scalar values received even with display off.
No reasoning text is included in the diagnostic. A positive character or reasoning
token count with effort off raises a warning. Zero characters alone cannot rule out
hidden reasoning. Token counts come from provider usage, not estimates: `N/A`
means no reports, and partial totals show coverage. Reasoning tokens are a separate
diagnostic, never added to `/cost`.

The second line estimates input size separately for instructions (including the
child's task and request-time tool guidance), the rendered run-note digest,
the provider-specific `tools` field, and the rest of the conversation. It sums each
category across completed requests, so repeated input counts every time. First
and last history estimates show how much the conversation grew. Message estimates
use the context gauge; note text and serialized schemas use roughly four characters
per token. These numbers are not provider tokenization, cache-hit counts, or billing
and omit provider-specific framing. The diagnostic contains counts, not prompt text.

`tool calls per reply` lists the number decoded in each reply, including a final
`0` when the last reply contains no calls. It may include denied or cancelled calls,
so it need not match the executed-call count at the top of the report. Children are
encouraged to group independent calls in one reply, but the harness still executes
them in order and checks each call's permissions. If project instructions must
be read first, wait for that result before choosing the next calls. The same
applies to any call whose arguments depend on an earlier result.

To compare efforts, run the same task and agent/provider/model in fresh scratch
sessions with the same tool scope, permissions and note state. Use tasks with a
verifiable answer and independent reads after any required first read. Rotate the
order across repetitions (`off, low, high`; `low, high, off`; `high, off, low`),
and compare medians for duration, completed requests and reported input/output
tokens. Check answer correctness and required ordering against the child transcript;
compare batch sizes and prompt estimates to explain differences in request counts
and repeated input. Do not treat failed runs or missing usage as zero.

A stopped run puts `[stopped: …]` **before** the answer, so the caveat cannot be
skimmed past. An empty answer says so rather than looking blank — and if the run
stopped early it says that instead of suggesting the work "may have been done",
because there is a reason in the caveat and no report to read.

"The child's request fails" is the case worth understanding. A failed model request
is **not** an `Err` from the turn loop: the transcript is still valid and an
interactive user can resume, so the loop breaks out, keeps the transcript, and
returns `Ok(TurnReport)` with `failure: Some(reason)`. The reason has to be carried
there because `observer.error` only writes to the screen — it persists no message
row — so without that field a delegation saw `Ok` with an empty answer and told the
parent model only that the child "produced no final message". A rate limit, a
crashed server, and a prompt the child ignored were indistinguishable. The
`[stopped: HTTP error 429 Too Many Requests: …]` caveat the parent reads comes from
`TurnReport::failure`.

Note what is **not** retried: nothing after output has reached the user. A `429`,
a `5xx`, a connection failure, and a stream that died **before its first delta**
are retried (twelve attempts by default over ~71s, `Retry-After` honoured and
clamped to 15s, otherwise 1s → 2s → 4s → 8s), because those can be re-issued
safely — but once a delta has been forwarded to the observer, a failure is
reported instead of retried, since a second attempt would duplicate what is
already in the transcript. The `started()` flag is that line, and it is the same
line `payload_failure` draws for an in-stream provider error. Before it existed,
whether a reset recovered depended on which side of the response headers it fell
on: the identical `Connection reset by peer` during `send()` was a
`Failure::Connection` and was retried. The budget is not persisted
with the session (it describes the network the running binary sees, not the
conversation), and the wait is interruptible by a cancel, so a wide budget cannot
leave Esc dead. A child issues one request per tool-loop step, so a
quota-constrained provider used to fail it mid-run while the parent kept working;
the `[stopped: …]` caveat is now the *last* resort rather than the first.

When the budget *is* spent, the report does not leave the parent guessing: a stop
that looks transient (a rate limit, a server error, a dropped connection, or a
stream that died before any output — `chat::retry::is_retryable_failure`) adds a
`[retryable: …]` line to
`to_tool_text` telling the model to re-issue the same `subagent` call with the
same task. A `401`/`404` gets no such line, and neither does a cancellation —
a user's Esc is a decision, not a transient failure.

## Failure modes, on purpose

Every failure becomes an ordinary `[tool error: subagent]` result, which the parent
model can read and react to, instead of ending the parent's turn and losing the work
already done in it:

| Failure | Reported as |
| --- | --- |
| no `task` in the arguments | `'task' is required` |
| missing, blank, or unknown agent | asks for an installed name from `list_subagents`; no child starts |
| provider not in `config.json` | names the provider and `/provider` |
| already at the depth cap | "a sub-agent may not delegate to another one" |
| no tools the child could use | says the delegation would have nothing to work with |
| child's request fails | a report with `[stopped: …]` and whatever it had said |

## Sandbox grants across the nesting

Each turn captures its directory grants from `turn_grants(session)` (the session
row plus the user's project-level `access` entries) into a `GrantSnapshot` and
passes it to the policy and to every tool call through `tools::execute_tool_in`.
The scope is thread-local and installed only for one synchronous call, so a
nested child run uses its own snapshot and cannot change the parent's grants;
`run_subagent` no longer saves or restores the process-wide registry around the
await.

## Background sub-agents (disabled)

Delegation is synchronous in every mode. The legacy `background_subagents` config
key is parsed for compatibility but cannot enable background delegation. Stale
requests with `background: true` fail without starting a child.

<details>
<summary>Historical experiment (no longer available)</summary>

Background delegation lets the interactive root start a read-only `repo` sub-agent and
keep working while it runs. It is **off by default**. Set `background_subagents = true`
in `.agents/config.toml` (project or global; see [configuration](cost-config.md)). The
TUI and the terminal line REPL enable it; piped input, `--prompt`, schedules and other
unattended paths stay foreground-only, and `/init` rejects background because its
flow requires inline findings.

The model requests it with `subagent { "agent": "<name>", "task": "…", "scope": "repo", "background": true }`.
The `background` property is advertised only when the turn's gate allows it, and
`delegate` enforces the same gate on raw arguments. Omitting the flag or passing
`false` keeps the normal blocking foreground path.

- **Read-only allowlist.** The child gets only `read_file`, `read_lines`,
  `read_image`, `list_dir`, `find_files`, `grep`, `recall`, `note_add`, `note_search`,
  `memory_add`, `memory_search`, `semantic_search`, `background_poll` and
  `background_kill`. The parent's enabled tools still filter this list. Writes, edits,
  shell, web and `subagent` are never offered to a background child.
- **Owned execution.** The parent reserves an `agN` job and receives a receipt as a
  normal persisted tool result; the worker starts only after that receipt is stored.
  The worker opens its own connection to the active file-backed database (not an
  in-memory DB), has its own child session, sequence, history, observer and per-job
  cancellation token, and uses a fail-closed approver. It does not copy the parent's
  live store or sequence. A failed receipt write, database open or child step settles
  as failed or cancelled and releases the slot; it never falls back to the default
  database, and a store-open failure makes no provider request.
- **Caps and lifecycle.** Active agent jobs are capped at two per owner and four per
  process; starting, running and cancelling jobs count. Background jobs expire after
  45 minutes and terminal reports are retained for 30 minutes, with at most eight
  terminal entries per owner and oldest-terminal eviction. Shell jobs keep their own
  four-job quota and `bgN` IDs.
- **Polling and cancellation.** `background_poll` lists both kinds and returns the
  final bounded report for an agent job by ID; repeated polls return the same report
  and do not call the model again. `background_kill` requests cooperative cancellation:
  the worker checks it at tool boundaries, retry waits and before provider/store work.
  An in-flight HTTP request and a running read-only tool are not interrupted, so a job
  can show `cancelling` (cleanup pending) until its worker ends. The terminal report is
  written only after the child history is final. Usage is accounted once by the normal
  turn path.
- **Interrupts and session changes.** Interrupting the parent turn does not cancel
  accepted background jobs. Switching, creating or replacing a session stops and
  clears only the session being left; interactive exit clears the listener, removes the current
  session's job entries and signals cooperative cancellation, without waiting for an
  in-flight worker (process exit ends any still-running work). There is no restart
  recovery: jobs do not survive the process and need no schema migration.
- **Limits.** V1 does not run parallel writers, child shell commands, web tools,
  retries with additional cost, dependent task graphs or scheduled/one-shot launches.
  The comparison with swarm and the unmeasured live-provider checks remain
  outside this guide.

</details>

## Adding to this

- **A new tool for children**: nothing to register. `subagent_tools` filters the same
  static `tools()` list, so a new tool is inherited unless it is added to
  `SUBAGENT_EXCLUDED_TOOLS`.
- **A new way to pick a child** (a config file, a routing table): implement
  `chat::SubagentHost` and install it with `chat::set_subagent_host`. The chat crate
  needs no change.
- **Running several children in the background** uses one bounded worker thread per
  job with its own `Store` and current-thread runtime, behind the explicit opt-in gate
  described above. Foreground delegation still awaits each call in order. Adding
  automatic resumption, retries with extra cost or durable jobs is separate work and
  needs its own approval.

## Where the code lives

```
crates/chat/src/subagent.rs      SubagentHost/SubagentTarget, SubagentRequest,
                                 run_subagent, StepCounter, depth, prompt, report,
                                 DelegationObserver
crates/chat/src/turn/           run_turn / run_turn_with (mod.rs),
                                 run_turn_inner / delegate (inner.rs); the
                                 `subagent` branch, `delegate()`, and the note scope
crates/tools/src/spec.rs         the `subagent` ToolSpec, SUBAGENT_EXCLUDED_TOOLS,
                                 subagent_tools(), SubagentScope, subagent_tools_scoped()
crates/tools/src/knowledge.rs    note scope (with_note_scope), note_add/note_search
crates/tools/src/notes.rs (store) search_notes_scoped
crates/permissions/src/rules/defaults.rs  default_session_rules() allows the tool
crates/mentions/src/expand.rs    the `<agent run="subagent">` block, defuse_block_close
crates/store/src/migrations/009_subagents.sql
src/subagent.rs                  HarnessSubagentHost, bounded_rules
test/subagent_host.rs            bounded_rules tests
crates/chat/test/subagent.rs     request, scope, step count, depth, prompt, report tests
agents/                          canonical persona JSONs (installed to ~/.agents/agents/)
```