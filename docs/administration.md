# Administration requests

**Status: implemented.** The agent can ask the user to perform a system
administration operation — install a missing development package, restart a
service — and it never holds administrative authority itself. This page is the
design; the code is `crates/permissions/src/admin.rs` (types and the rules),
`crates/chat/src/turn/admin.rs` (the turn loop's handling),
`crates/tools/src/admin.rs` (the process-wide settings) and
`crates/app/src/admin.rs` (the config reader and `/admin`).

## At a glance

| Level | Tools | Decided by |
| --- | --- | --- |
| 0 — ordinary tools | `read_file`, `grep`, `find_files`, knowledge tools | the permission policy |
| 1 — sandboxed execution | `bash`, `background_exec` | the policy, enforced by bwrap/Landlock/sandbox-exec |
| 2 — extended sandbox access | `request_access` | the user, stored as a session or project grant |
| 3 — administrative requests | `request_admin` | the user, **not stored at all** |

Approval at one level says nothing about another. In particular an unrestricted
session (an empty permission list) still cannot obtain level 3: the check is
separate from the policy and runs first.

## Privacy, in one paragraph

Administration level 3 lets the model request a privileged *outcome*, never
privileged *execution*. There is no `sudo` passthrough and no field that could
carry a shell line. The model names an operation and a target; in manual mode
the user decides whether to act and does it in their own terminal. No password
reaches the transcript or SQLite, and nothing is stored.


## The idea in one sentence

> The agent can request a privileged *outcome*; it does not get privileged
> *execution*.

That is why there is no `sudo` passthrough and no field in the request that could
carry a shell line. The model names an operation and a target; in the default
**manual** mode the user decides whether to act, does it in their own terminal,
and says what happened. In **os-managed** mode the harness runs that one fixed
operation through the host's privileged interface, and the host's own policy
allows or refuses it (see [os-managed mode](#os-managed-mode)). In **privileged**
mode the model may name a program and its argv words, and a person must approve
that exact `sudo -n` command line every time (see
[privileged mode](#privileged-mode)); the `sudoers` policy still has the last
word, and nothing is stored.

## The four capability levels

| Level | Tools | Decided by |
| --- | --- | --- |
| 0 — ordinary tools | `read_file`, `grep`, `find_files`, knowledge tools | the permission policy |
| 1 — sandboxed execution | `bash`, `background_exec` | the policy, enforced by bwrap/Landlock/sandbox-exec |
| 2 — extended sandbox access | `request_access` | the user, stored as a session or project grant |
| 3 — administrative requests | `request_admin` | the user, **not stored at all** |

Approval at one level says nothing about another. In particular an unrestricted
session (an empty permission list) still cannot obtain level 3: the check is
separate from the policy and runs first. The same holds inside level 3: the three
`mode` values are one setting, so enabling `manual` or `os-managed` never enables
`privileged`.

## What the model sends

```json
{
  "operation": "install_package",
  "target": "libssl-dev",
  "reason": "The Rust build requires OpenSSL development headers."
}
```

`operation` is one of `install_package` and `restart_service`. There is
deliberately **no** field for a shell line, a script, a password, an environment
or a run-as user — the schema sets `additionalProperties: false`. In `privileged`
mode the two fields below replace `operation`/`target`; they are still not a
command line (see [privileged mode](#privileged-mode)):

```json
{
  "command": "apt-get",
  "args": ["install", "-y", "libssl-dev"],
  "reason": "The Rust build requires OpenSSL development headers."
}
```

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

In os-managed mode the host ran the command, so its exit status is evidence:

```
operation=install_package target=libssl-dev status=os_managed_completed verified=true

<the command's output, clipped to 4000 characters>

The host ran `sudo -n apt-get install -y --no-install-recommends libssl-dev` and it
succeeded. You still hold no administrative authority: confirm what is now
available by re-running the command that was blocked.
```

`verified=false` is the point in manual mode. The harness has no way to know whether the package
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
mode = "manual"                # or "os-managed", or "privileged"
request_timeout_secs = 300      # also bounds an os-managed or privileged run
package_manager = "auto"        # apt-get | dnf | pacman | zypper; os-managed only
allowed_operations = ["install_package", "restart_service"]
privileged_programs = []        # bare program names; privileged only, empty = none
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
- The timeout is clamped to 10..=3600 seconds, and in os-managed mode it is also
  the run's time limit.
- `package_manager` names one *program*. `auto` (or a missing value) reads
  `/etc/os-release`; a value this build cannot drive is reported at startup and
  refuses every os-managed request, because a quiet fallback would run a manager
  the user did not choose.
- A malformed `[administration]` section leaves administration disabled with a
  warning; the rest of the file is read separately and still applies.
- `privileged_programs` is an allowlist where **empty means none** — the opposite
  of `allowed_operations`, because here an empty list would otherwise mean every
  program on the host. An entry that is not a bare name (a path, an option, a
  command line) is reported at startup and ignored, so a typo narrows.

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

A `privileged` request uses the same band with one answer instead of two:

```
 ! ADMINISTRATIVE action requested · run privileged command: sudo -n apt-get install jq
  reason: The generated fixtures need jq.
  The harness runs this with `sudo -n`; only your sudo policy decides, the agent gets no shell, and this covers this one command.
[r] run it now   [n] deny
```

There is no second phase, because the user did not perform anything: they
approved one command line. If the band never answers, the request times out into
a refusal and nothing runs.

## os-managed mode

Level 2 of the original design: the harness stays an unprivileged requester and
hands the operation to a trusted system component that does its own
authorization. On Linux that component is `sudo` with a `sudoers` policy.

Nothing about the request changes: the model still sends an operation and a
target. What changes is who performs it, and who decides.

```text
model: request_admin(install_package, libssl-dev)
  └─ the harness builds one fixed argv:  sudo -n apt-get install -y --no-install-recommends libssl-dev
       └─ sudo reads /etc/sudoers.d/*:  allowed without a password?  run it  :  refuse
```

- **The argv is built by the harness.** `[administration] package_manager` picks
the program; every argument is fixed per operation and the target is one word,
re-validated by the builder. No shell is involved, so there is no quoting to get
wrong. `install_package` becomes `apt-get install -y --no-install-recommends
<pkg>`, `dnf install -y <pkg>`, `pacman -S --noconfirm --needed <pkg>` or
`zypper --non-interactive install <pkg>`; `restart_service` is `systemctl
--no-ask-password restart <svc>` on every distribution.
- **`-n` is the security property, not a convenience.** `sudo -n` never asks for a
password. It fails at once when the policy would prompt, so the harness cannot
collect a credential, no password reaches the transcript or SQLite, and the
authentication boundary stays between the user and the operating system. The
environment is cleared except `PATH`, `LANG` and `LC_ALL`; stdin is closed.
- **No confirmation band.** The authorization already happened, in the `sudoers`
file, at a time when the user was not talking to a model. A second prompt would
imply the harness is the authority. The transcript still shows the tool call and
a warning line naming the exact command before it runs.
- **A run needs an interactive session.** `Approver::admin_interactive` defaults
to `false`; only the TUI and the line REPL answer `true`. So `--prompt`, a
schedule and a sub-agent cannot start a privileged run even when the policy would
allow it, and the model is told so.
- **Verification is real.** The result carries `verified=true` only when the
host's command exited zero; otherwise it is a tool error carrying the clipped
output, and the advice names the `sudoers` rule the user would have to add.

A minimal policy — only the two commands this harness builds, only without a
password:

```text
# /etc/sudoers.d/my-harness   (edit with visudo -f)
Cmnd_Alias HARNESS_ADMIN = /usr/bin/apt-get install -y --no-install-recommends *, \
                           /usr/bin/systemctl --no-ask-password restart *
yourname ALL=(root) NOPASSWD: HARNESS_ADMIN
```

If the rule is absent, `sudo` exits non-zero with "a password is required" and
the model reports that instead of pretending the package is installed.

## privileged mode

Level 3 of the original design: the model names a program and its arguments, and
the harness runs that one command with the host's administrative authority — but
only after a person approved the exact command line.

```text
model: request_admin(command: apt-get, args: [install, -y, jq])
  └─ is `apt-get` in the user's privileged_programs?  no → refused, nobody asked
  └─ the band shows:  sudo -n apt-get install -y jq        →  [r] run it now  /  [n] deny
       └─ approved  →  sudo -n apt-get install -y jq
            └─ sudo reads /etc/sudoers.d/*:  allowed without a password?  run it  :  refuse
```

What makes this different from a privileged shell:

- **It is argv, not a command line.** `command` is one bare program name and each
  `args` entry is one argument, executed directly. There is no shell, so there is
  no quoting to get wrong and a `;` inside an argument is a character in that
  argument.
- **The program is a bare name, never a path.** `sudo -n` resolves it through its
  own `secure_path`, so a name the model invents cannot resolve to `/tmp/apt-get`.
  A leading `-` is refused for the same reason a package name is: it would become
  an option on the command.
- **The user's list narrows it.** `privileged_programs` must name the program, and
  an empty list allows nothing. This is the one place where an empty list means
  "none" rather than "no opinion".
- **A person approves every request.** No `manual`/`os-managed` request is a path
to this mode, nothing is stored, and `r` covers exactly one command line. `-n`
  still means no password is read, the environment is cleared and stdin is closed.
- **The host still decides.** Approval in the harness does not make `sudo` run
  anything; the same `sudoers` rule is still required. Two independent controls,
  and neither implies the other.

A run is only started by an interactive session: `--prompt`, a schedule and a
sub-agent get `status=unavailable` and nothing runs.

The result distinguishes the two controls from the third:

```
operation=run_command target="sudo -n apt-get install -y jq" status=privileged_completed verified=true

The user approved this exact command line and the host ran it; it succeeded. ...
```

`verified=true` is the host's exit status here, which is stronger evidence than a
manual report — but it is still not a grant: the model holds no authority
afterwards and must confirm the effect by retrying what was blocked.

## The audit trail

One row per request, written after the outcome is known:

```sql
admin_requests(id, session_id, tool_call_id, operation, target, reason,
               decision, outcome, created_at)
```

`decision` is `reviewed`, `denied`, `cancelled` or `os_managed`; `outcome` is
`user_reported_completed`, `user_reported_failed`, `os_managed_completed`,
`os_managed_failed`, `privileged_completed`, `privileged_failed`, `denied` or
`unavailable`. There is no `approved` spelling, because nothing is granted to the
model — and `os_managed` is deliberately not `reviewed`, because no person
reviewed that one. A privileged run *is* `reviewed`, because a person read that
exact command line before it ran; the two are kept apart on purpose, so the trail
can say who allowed what. A privileged request is recorded with
`operation=run_command` and the command line as its `target`. Nothing secret goes
in the row: the harness never sees the user's terminal, their password or the
administrator's output.

`/admin` prints the settings and the newest requests for this session;
`/admin history` prints more of them for the database. The report is an audit
view, not a tamper-proof system log.

## What is not implemented, on purpose

- **No password handling.** The authentication boundary is user ↔ operating
  system. The model never sees a credential, and no credential is stored in
  SQLite or in a transcript.
- **No third-party privileged helper.** os-managed mode uses `sudo`, which is
  already on the host and already audited by the OS. A background daemon with a
  socket would be another attack surface for no new capability.
- **No script and no shell, even in `privileged` mode.** The model supplies a
  program and argv words, never a string handed to `sh`: a single confirmation
  does not communicate the effects of an arbitrary script, but it does describe
  one program with visible arguments. The argv is shown in full before it runs,
  and a command too long to show is refused rather than truncated.
- **No stored privileged approval.** Every privileged request asks again; there is
  no session or project answer, and a resumed session carries nothing over.

## Tests

The negative cases live where the refusal is: `crates/permissions/test/permissions/admin.rs`
(validation, eligibility, settings, replies), `crates/chat/test/chat/admin.rs`
(a child cannot ask, a disabled feature refuses, a denial is an error and is
audited, os-managed runs nothing without an interactive session and never starts
on a cancelled turn, an unlisted program never reaches a prompt, and an approved
privileged command really runs that one argv), `crates/tools/test/tools/admin_tools.rs`
(the dispatcher refuses the name; the schema carries a program and argv words, not
a command line), `crates/store/test/store/admin.rs` (the audit table) and
`crates/tui/test/tui/admin_prompt.rs` (the band, its phases including the
single-answer privileged one, control-character stripping, and a short terminal). The os-managed argv,
package-manager detection and runner live with the code: `crates/tools/src/admin.rs`
(`[cfg(test)] mod tests`), which runs `/bin/sh` plans so it needs no `sudo` and no
package manager.
