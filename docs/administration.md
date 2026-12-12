# Administration requests

The agent can ask the user to perform a system administration operation — install
a missing development package, restart a service — and it never holds
administrative authority itself. This page is the design; the code is
`crates/permissions/src/admin.rs` (types and the rules), `crates/chat/src/turn/admin.rs`
(the turn loop's handling), `crates/tools/src/admin.rs` (the process-wide
settings) and `crates/app/src/admin.rs` (the config reader and `/admin`).

## The idea in one sentence

> The agent can request a privileged *outcome*; it does not get privileged
> *execution*.

That is why there is no `sudo` passthrough, no generic privileged shell, and no
field in the request that could carry a command. The model names an operation and
a target; the user decides whether to act, does it in their own terminal, and says
what happened.

## The four capability levels

| Level | Tools | Decided by |
| --- | --- | --- |
| 0 — ordinary tools | `read_file`, `grep`, `find_files`, knowledge tools | the permission policy |
| 1 — sandboxed execution | `bash`, `background_exec` | the policy, enforced by bwrap/Landlock/sandbox-exec |
| 2 — extended sandbox access | `request_access` | the user, stored as a session or project grant |
| 3 — administrative requests | `request_admin` | the user, **not stored at all** |

Approval at one level says nothing about another. In particular an unrestricted
session (an empty permission list) still cannot obtain level 3: the check is
separate from the policy and runs first.

## What the model sends

```json
{
  "operation": "install_package",
  "target": "libssl-dev",
  "reason": "The Rust build requires OpenSSL development headers."
}
```

`operation` is one of `install_package` and `restart_service`. There is
deliberately **no** field for a command, a script, a shell, a password, an
environment or a run-as user — the schema sets `additionalProperties: false`, so
an approval can never amount to arbitrary root execution.

`target` is validated independently of the schema, by an allowlist: ASCII letters,
digits and `- _ . + @ : /`. Whitespace, `;`, `$`, backticks, quotes, control
characters and a **leading `-`** are refused. The last one matters: `-rf` is a
name that `apt` would read as flags.

## What the model gets back

```
operation=install_package target=libssl-dev status=user_reported_completed verified=false

The user reports they performed this. You still have no administrative authority:
verify by re-running the command that needed it.
```

`verified=false` is the point. The harness has no way to know whether the package
is installed; the model finds out the same way it found the problem — by running
the command again. A refusal, a cancellation and a timeout all come back as a
`[tool error: request_admin]`, with the advice that this is a decision, not a
transient failure.

## Eligibility: who may ask

Four checks, in this order, before a human is shown anything:

1. **Enabled.** Off by default. Only `~/.agents/config.toml` can turn it on.
2. **Not a delegated child.** `sessions.parent_id` is non-empty in a sub-agent, and
   the tool is also in `SUBAGENT_EXCLUDED_TOOLS`, so a child is not even offered
   it.
3. **A well-formed request.** An unsupported operation or a bad target is an error
   the model can correct, not a prompt for the user.
4. **An operation the user allows** (`allowed_operations`).

Interactivity is not a flag to get wrong: the answer is the approver's. An
approver that cannot ask a human keeps `Approver::poll_admin`'s default, which is
`AdminOutcome::Unavailable` — so `--prompt`, a scheduled run and a sub-agent all
fail closed without a second code path. `--prompt` and schedules use
`DenyApprover`, which inherits that default.

## Configuration

`~/.agents/config.toml`:

```toml
[administration]
enabled = true
mode = "manual"
request_timeout_secs = 300
allowed_operations = ["install_package", "restart_service"]
```

| Source | Can enable | Can narrow |
| --- | ---: | ---: |
| `~/.agents/config.toml` (user) | yes | yes |
| `<project>/.agents/config.toml` | **no** | no |
| an agent persona's rules | no | no |
| a model tool call | no | no |
| a stored session | no | no |

The project file is not read for this section at all. `app::admin::load` reads the
user's file and nothing else, and the value is installed process-wide through
`tools::set_admin_settings` — the same shape as `disabled_tools`, because the turn
loop, the tool catalog and `/admin` must agree.

- An **empty** `allowed_operations` means "no opinion" and therefore both
  operations.
- A list that names only unknown operations narrows to **nothing**; a typo must
  never widen what may be asked for.
- The timeout is clamped to 10..=3600 seconds.
- A malformed `[administration]` section leaves administration disabled with a
  warning; the rest of the file is read separately and still applies.

## The prompt

The TUI draws a dedicated band above the composer — not the permission band with
other words, because the answers are different:

```
 ! ADMINISTRATIVE action requested · install system package: libssl-dev
  reason: The Rust build requires OpenSSL development headers.
  You perform this yourself; the agent gets no privileged shell and no stored approval.
[r] review and perform it   [n] deny
```

After `r`:

```
[c] done   [f] attempted, failed   [Esc] cancel
```

- Model-supplied text is stripped of control characters before it is drawn: a
  `\x1b[2J` in a "reason" would clear the screen the request is on.
- The band never trades away the line that names the request or the keys row. A
  short terminal gives up the reason's wrapped tail first.
- Esc cancels in either phase, and the request times out into a refusal. A UI that
  never answers cannot leave a turn hanging forever.
- The REPL asks the same two questions on stdin. EOF at either point is a refusal.

## The audit trail

One row per request, written after the outcome is known:

```sql
admin_requests(id, session_id, tool_call_id, operation, target, reason,
               decision, outcome, created_at)
```

`decision` is `reviewed`, `denied` or `cancelled`; `outcome` is
`user_reported_completed`, `user_reported_failed`, `denied` or `unavailable`.
There is no `approved` spelling, because nothing is granted. Nothing secret goes
in the row: the harness never sees the user's terminal, their password or the
administrator's output.

`/admin` prints the settings and the newest requests for this session;
`/admin history` prints more of them for the database. The report is an audit
view, not a tamper-proof system log.

## What is not implemented, on purpose

- **No password handling.** The authentication boundary is user ↔ operating
  system. The model never sees a credential, and no credential is stored in
  SQLite or in a transcript.
- **No OS-managed privileged operations.** A future level would hand narrowly
  defined operations to a trusted system component that does its own
  authorization. That is a separate security review, not a flag.
- **No generic privileged execution.** A single confirmation does not communicate
  the effects of an arbitrary script, so the level is not offered.

## Tests

The negative cases live where the refusal is: `crates/permissions/test/permissions/admin.rs`
(validation, eligibility, settings, replies), `crates/chat/test/chat/admin.rs`
(a child cannot ask, a disabled feature refuses, a denial is an error and is
audited), `crates/tools/test/tools/admin_tools.rs` (the dispatcher refuses the
name; the schema has no command field), `crates/store/test/store/admin.rs` (the
audit table) and `crates/tui/test/tui/admin_prompt.rs` (the band, its two phases,
control-character stripping, and a short terminal).
