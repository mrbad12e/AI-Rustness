# Scheduled jobs: `/schedule`

A scheduled job is a prompt the harness runs on its own, on an interval. This page
is about **managing** them: `/schedule` in the REPL and TUI, and the `--schedule*`
flags for a shell. Everything here works with no model request except `run` and
`--run-schedules`.

| You want… | Use |
| --- | --- |
| To see what is scheduled and what it did | `/schedule list` (or `--schedules`) |
| To run a job *now* rather than at 3am | `/schedule run <name>` |
| To find out why the last run failed | `/schedule log <name>` |
| To stop a job without losing its history | `/schedule disable <name>` |
| To define a job from a script | `--schedule-add <name> …` |
| To let cron or systemd drive it | `--run-schedules` |

```
/schedule                          # same as list
/schedule add nightly every=1440 task="review the open TODOs"
/schedule add writer mode=apply rules=./rules.json task="fix the lints"
/schedule run nightly
/schedule log nightly 5
/schedule disable nightly
/schedule remove nightly
```

---

## The two kinds of job

A job is a `kind` and a `mode`.

| kind | what it does |
| --- | --- |
| `dream` | the built-in curation pass: old notes into curated memory. Default. |
| `task` | a prompt you supply. |

| mode | what the model may do |
| --- | --- |
| `propose` | **One tool-less request.** The reply is stored as a *proposal*. Cannot touch anything. Default. |
| `apply` | A real tool-calling turn, under the job's own permission rules. |

Defaults matter more than any other line on this page: `/schedule add x` — a name
and nothing else — creates the dream pass, propose-only, daily. A user who types
that and walks away gets something that **cannot edit a file**.

### Why `propose` is safe by construction

`propose` does not decide not to act. It calls `chat::complete_responses`, whose
request body is `{model, input}` — **there is no `tools` field at all**. A prompt
instruction can be argued with by a model; an absent field cannot.

The proposal is stored in `schedule_runs.proposal` and printed by `run` and `log`. It
is never applied.

### Why `apply` refuses to exist without rules

An `apply` job can change the working tree with nobody present, so both `--schedule-add
--schedule-mode apply` and `/schedule add … mode=apply` refuse to create one without a
rule set:

```
an 'apply' job needs an explicit rule set: it can change the working tree with
nobody watching, so it must say exactly what it may do. Pass rules=<PATH> to
/schedule add, or --schedule-rules <PATH> with --schedule-add.
```

That check is enforced **three times**, on purpose, because it is the one decision
that determines whether an unattended job may write:

1. `app::schedule::create` refuses to build one;
2. `store::add_schedule` refuses to store one;
3. `repl::schedule::session_permissions` re-parses the stored rules at run time and
   returns an error rather than an empty list.

Step 3 is the one that is easy to get wrong. `chat::run_turn` builds its `Policy`
from `session.permissions`, and an **empty** rule list means `Policy::allow_all()` —
unrestricted. So a job whose stored rules no longer parse must *fail*, not run. A
drifted job therefore shows up in the record as `failed` with
`unreadable rule set; refusing to run it`, and makes no model request at all.

### The rule file

A JSON array of `{"kind", "pattern", "allow"}` objects:

```json
[
  {"kind": "ReadFile",  "pattern": "**",                      "allow": true},
  {"kind": "WriteFile", "pattern": "**/scheduled-output.txt", "allow": true},
  {"kind": "WriteFile", "pattern": "**",                      "allow": false},
  {"kind": "RunCommand","pattern": "cargo *",                 "allow": true}
]
```

- `kind` is a PascalCase `ActionKind`: `ReadFile`, `WriteFile`, `RunCommand`,
  `Network`, `Tool`. Lowercase `"read"` looks right and is the mistake a hand-written
  file is most likely to make — which is why the error names the accepted values.
- Rules are **first match wins**, and the policy is deny-by-default, so the order in
  the file is the policy. That is what makes the third line above effective after the
  second.
- A path pattern is matched against the **resolved absolute path**, because the
  policy judges what `std::fs` will actually open. `scheduled-output.txt` alone never
  matches `/home/you/proj/scheduled-output.txt`; write `**/scheduled-output.txt`.
- The set is refused if it is empty (that means unrestricted) or has no `allow` rule
  (nothing is granted).
- The file is **re-serialized** before storage, so the stored JSON is known to parse
  back into the same `permissions::Rule` values. A typo cannot create a job whose
  rules silently fail to apply later.

---

## What a run records

Every run is a row in `schedule_runs`: `status`, `summary`, `error`, `proposal`, and
the **session id**. `/schedule log <name>` prints all of it, and `/schedule list`
prints the last three one-liners.

```
nightly                  task     propose   every  1440m  next 2026-12-08T07:25:34Z  enabled
  2026-12-08T07:25:34.690Z proposed  proposal: add a `tests` row to the README …
```

- `status` is `ok`, `failed`, or `proposed`.
- A failure is recorded **before** the error is returned, so a crashed run is never
  left looking like a run that is still going.
- The session id is what makes an unattended run reviewable: `--resume <id>` opens
  its transcript. You can also find it in the TUI `/sessions` picker when launched
  from the job's working directory. A scheduled run is otherwise silent — nobody
  is watching stdout.
- A scheduled run is handed `handoff: ""` on purpose. An unattended job must never
  act on half-finished work described in a `HANDOFF.md`.

## The clock

`next_run_at` advances from the **previous** `next_run_at`, not from "now", so a daily
job keeps its time of day instead of drifting later by however long each run took.

`/schedule run` deliberately does **not** move the clock. Testing a job by hand must
not make the scheduled run skip, so a manual run records itself and leaves
`last_run_at`/`next_run_at` alone.

`disable` keeps the history and the rules; `remove` deletes the job and its runs.

---

## Driving it from cron or systemd

`--run-schedules` executes whatever is due and exits:

```cron
*/15 * * * *  /path/to/my-rust-harness --run-schedules
```

It prints one line per job it ran, and nothing at all when nothing is due. A job that
is not due is not touched, so the flag is safe to call as often as you like. This is
the only mode designed for an unattended caller: it uses no approver and no
interactive prompt, and an `ask` rule fails closed (`permissions::DenyApprover`).

`--schedules`, `--schedule-add`, `--schedule-enable`, `--schedule-disable`, and
`--schedule-delete` are the same operations as the slash command, for a shell.

---

## Gotchas

- **A scheduled job can both read the internet and write the repository.** Its own
  `bash` has network access and writes only inside the project and `/tmp`; it also
  keeps the normal command policy, while `web_fetch`/`web_search` use the harness
  network directly. `apply` still has to be asked for explicitly.
- **A propose job ignores a rule set you give it**, and says so rather than silently
  dropping the file you just named. Rules mean nothing to a job that cannot act.
- **A dream job ignores the mode.** The pass writes curated memory and never the
  working tree, so `apply` would be meaningless.
- **Names are exact.** `find` does not do prefix matching: a prefix match would only
  add a way to run the wrong job.
- **`every=<n>` is minutes.** `every=30m` is an error, not 30 minutes: quietly
  creating a *daily* job from a typo is the worst possible answer.
- **`timeout_secs`-style limits do not exist here.** A runaway job is bounded by the
  session's request timeout (`HARNESS_REQUEST_TIMEOUT_SECS`, default 600 s) and by the
  model's own turn loop, not by the scheduler.
- **A second process is not coordinated with the first.** `--run-schedules` reads
  `next_run_at` and advances it after the run; two copies starting in the same second
  could both see the job as due. Run the cron entry from one host.

## A note on what this is not

`/schedule` is a *trigger*, not a kind of memory. It decides when work happens, never
what is durable, and it lives in its own tables so a bad job cannot corrupt memory or
notes. And a scheduler that sleeps and recomputes its own next wake-up is a scheduler
that lies about what it did: everything here is a stored `next_run_at` a human can
read, plus a run row per attempt.