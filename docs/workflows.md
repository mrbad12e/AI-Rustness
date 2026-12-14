# Reusable command workflows: `/workflow` and `@workflow:<name>`

A design plan for capturing repeatable command procedures from a conversation and invoking them later without bypassing the harness's normal controls.

**Status: Phases 1 and 2 are implemented** (`/workflow` and `@workflow:<name>`), as a
*workflow recipe* and not a deterministic runner. Phase 3 — the runner that replays
the saved steps itself — is the remaining work. The security section below is the
bar every phase is measured against, not a description of a future design.

## Decision

A workflow is a **user-owned, reviewed command recipe**, distinct from a skill:

- A **skill** is reusable instructions that guide an ordinary model turn.
- A **workflow** is a named sequence of command steps the user intends to replay.

The first implementation should make creation reviewable and invocation explicit. A saved workflow must never carry an old permission approval or grant itself new permissions. Every step is checked against the current session's command policy and run through the existing sandbox.

## User experience

### Create

`/workflow add <name>` examines command-tool calls in the current conversation, proposes a draft, and shows the user exactly what it intends to save. The proposal should identify commands that failed, depended on ephemeral state, or appear task-specific, and avoid including them by default. The user reviews and confirms the final recipe before it is persisted.

Do not silently turn the entire conversation's shell history into an executable workflow. Tool history can include exploratory commands, failed attempts, generated secrets, host-specific paths, and commands that were safe only under a prior approval. The model may prepare a draft, but the user should approve the saved content.

### Invoke

`Use @workflow:<name> then <task>` names a stored workflow and supplies context for its use. The task text is not shell input and must never be interpolated directly into a command. The initial version should make the task's role clear: it can describe the goal or fill declared parameters, but command execution still comes from the saved steps.

Management commands should make workflows inspectable and maintainable:

```text
/workflow                 # list workflows
/workflow add <name>      # propose, review, and save from this conversation
/workflow show <name>     # display exact saved steps and metadata
/workflow edit <name>     # edit the workflow
/workflow remove <name>   # ask for confirmation, then remove
```

The `@workflow:<name>` mention should resolve before filesystem-path mentions, like other namespaced mentions. Invalid, ambiguous, or missing names should return a clear error and must not fall through to an unintended path interpretation.

## Storage and format

Start with user-scoped files outside the repository, for example:

```text
~/.agents/workflows/<name>.toml
```

Validate names before constructing paths. Use an explicit format with versioning and a small, predictable schema. A conceptual example:

```toml
version = 1
name = "inspect-project"
description = "Collect basic project and host diagnostics."

[[steps]]
command = "uname -a"

[[steps]]
command = "df -h ."
```

Treat this as a schema illustration, not a decision to persist arbitrary shell strings forever. The first implementation should decide whether a step is a shell command string or a structured argv plus an explicitly supported working directory. Structured argv is easier to reason about and avoids accidental shell interpolation; shell strings are more expressive but inherit the full complexity of shell parsing. Whichever shape is chosen, it must execute using the same sandboxed command path and policy enforcement as `bash`.

Store user-created workflows in the user's configuration directory for the MVP. Defer project-local workflows until trust semantics, review affordances, and how repository-provided recipes are surfaced have been designed. A checked-in workflow must be treated as untrusted input, not as user consent.

## Execution model

The user's stated goal is that the saved commands run automatically after invocation. Therefore the eventual target is a **deterministic workflow runner**:

1. Load and validate the selected workflow.
2. Show or otherwise make the exact steps visible to the user/model before execution; do not conceal what will run.
3. Execute steps in declared order through the existing policy and sandbox path.
4. Stop at the first failed step by default and return the failing step and its output.
5. Bound each step by the existing command timeout and output limits; avoid unlimited output accumulation across the entire workflow.
6. Preserve the normal permission experience. A step that asks still asks; non-interactive runs fail closed when no approver is available.
7. Do not reuse prior one-turn approvals. Each invocation is a new execution, subject to the current policy and current grants.

A prompt-only prototype can be used to test the authoring UX: attach the workflow steps as instruction/context and let the model call `bash` normally. However, it is not deterministic replay: the model may omit, reorder, or alter commands. If that prototype is used, label it a **workflow recipe** and do not claim it automatically executes the saved commands. Move to the deterministic runner when exact replay is required.

The runner must not create a second, weaker path around the turn loop. It needs the same target action (`RunCommand`), permission evaluation, approval handling, grant installation and sandbox setup as an ordinary command. Reuse or factor the existing command-execution path rather than calling `Command::new` directly from workflow code.

## Security and trust requirements

- **No permission grants in workflow files.** A workflow describes procedure; it cannot add `allow` rules, sandbox grants, network access, or tool activation.
- **Check every step at invocation time.** Policy can change after a workflow is saved, and a saved artifact is not authorization.
- **Use the existing sandbox.** Do not execute workflow commands through the user's unsandboxed TUI shell (`crates/shells`) or spawn a plain process.
- **Keep approval scope honest.** A one-time approval must not become a durable workflow permission. Do not cache a `y` approval for future invocations.
- **Do not splice task text into shell syntax.** Parameters should be explicit and safely passed. If a shell string format is retained, the task remains context only unless the format has a separately validated parameter mechanism.
- **Do not allow project data to widen policy.** If project-local workflows are added later, they may describe commands, but they must not allow themselves or any other command. Consider requiring explicit user confirmation on first use of a project-supplied recipe.
- **Bound resource use.** A read-only sequence can still consume substantial CPU, memory, I/O, or output. Apply per-step and overall workflow limits, or clearly document if the first release only has per-step limits.
- **Handle partial execution explicitly.** If step 3 fails, steps 1 and 2 may already have run. Report that fact and do not silently retry the whole workflow.

## Implementation plan

### Phase 1 — format, parser, and review flow

**Implemented.** Storage is `~/.agents/workflows/<name>.toml`, one file per recipe,
written atomically (temp name then `hard_link`, so a second save of the same name
fails with "already exists" instead of overwriting a reviewed file). Names are
validated with `agents::validate_name` before a path is built, and
`Workflow::validate` additionally requires the file's own `name` to match its
filename, so a renamed copy cannot be read under the wrong name. The whole family
is `crates/commands/src/workflow.rs`; `Command::Workflow` and the
`Handled::Workflow{Draft,Edit,Remove,Invoke}` variants in `crates/commands/src/lib.rs`
parse it and hand the work to the front end, which is where the confirmation, the
editor and the turn live.

- `list` / `show` are read-only and print exactly what is stored.
- `add` drafts from the conversation's **successful** `bash` calls only. Failed
  commands, commands that depend on shell-local or temporary state (`cd`, `export`,
  `$()`, a `/tmp` path) and commands that look task-specific or secret-bearing are
  excluded **with the reason**, and every draft is printed — included and excluded
  — before a `y`. Nothing is written on any other answer, and an empty draft is
  refused rather than saved.
- `edit` opens the saved TOML in `$VISUAL`/`$EDITOR`/`vi` through
  `commands::editor_command()` and then re-reads and re-validates it. A rename
  inside the file is reported as a name/filename mismatch; the file is never moved
  or deleted on the user's behalf.
- `remove` asks first. Blank or anything but `y`/`yes` means no, so a stray Enter
  never deletes a recipe.
- both spellings parse: `/workflow add x` and `/workflow:x <task>`. A verb is
  recognised only as the **whole** trailing word, so `/workflow:x remove the
  header` is a task for the recipe, and the palette completes the verbs from
  `WORKFLOW_SUBCOMMANDS`.
- tests: `crates/commands/test/commands/workflows.rs` (name traversal, round trip,
  duplicate save, malformed TOML, name/filename mismatch, empty steps, every parse
  spelling, the prompt block, draft exclusion heuristics).

End-to-end: `run_workflow.py` in the `fake-model` fixture drives the real binary
against the scripted provider and checks the review, the write, the refusal, the
replay and both mention behaviours. It also pins that a step named by a recipe
runs as an ordinary `bash` call and that the task text reaches the model as prose.

### Phase 2 — mention resolution and recipe prototype

**Implemented.** `@workflow:<name>` resolves before the filesystem fallback (the
`workflow:` namespace is checked alongside `mcp:` and `skill:` in
`crates/mentions/src/expand.rs`, before anything touches the filesystem), so a
workflow can never be mistaken for a file named `workflow:x`. The token is
removed from the message text, and the expanded `Expanded.workflows` carries just
the name (in mention order).

`mentions` deliberately carries only names and descriptions: it cannot depend on
`commands`, where `WorkflowStore` and the `~/.agents/workflows/<name>.toml`
live, so it cannot load the workflow or compose the recipe. The app's mention
adapter (`crates/app/src/mentions.rs`) loads installed workflows via
`WorkflowStore::default().list()` and hands them to `expand_mentions_all`. The
turn path (`crates/repl/src/lib.rs`, `run_once_report`) then loads the workflow
from `WorkflowStore` and composes
`WorkflowInvocation { workflow, task: expanded.text }.prompt()`, which is the
single place the recipe block wording lives (and already defuses `</workflow>`).
The trailing task is context only: it is appended raw after `Task context:` and
is never interpolated into a command, so it cannot close the block. The block is
never composed here, so `BLOCK_CLOSERS` is unchanged.

Precedence: if a message names both a skill and a workflow, the skill wins and
the workflow mention is reported but ignored with a warning.

Palette candidates are offered via `MentionEntry::workflow`, ordered agents then
skills then workflows then walked paths.

Tests: `crates/mentions/test/mentions/workflows.rs` (the token is removed and the
rest becomes the task; an unknown name warns and leaves the token; a same-named
file is never attached instead; empty and slash-bearing names are not a namespace)
and `crates/app/test/mention_adapter.rs` (palette rows and resolution through the
adapter).

### Phase 3 — deterministic runner **(not implemented)**

This is the one part of the design still missing. `@workflow:<name>` and
`/workflow invoke` deliberately run the steps as **reviewed context for one
ordinary turn**, not as a replay: the model may omit, reorder or alter them, and
every command it does run is an ordinary `bash` call subject to the current policy,
approvals and sandbox. Do not describe either surface as executing the saved
commands.

- Add an invocation route that loads the named workflow and executes steps through the existing turn permission and sandbox path.
- Decide whether all steps are checked individually and approved individually (recommended for MVP) or whether a grouped approval is presented with every exact command visible. Never translate one approval into a wildcard or reusable grant.
- Return a structured summary with each completed step, the failing step (if any), exit status, and bounded output.
- Add integration tests proving that a denied step does not run, an asked step uses the regular approver, a failing step stops subsequent steps, and sandbox/network/filesystem rules are respected.

## Open decisions

Settled so far (kept here so the reasoning is not lost): steps are shell command
strings, and the task is descriptive context only. Still open: approval UX for a
future runner, sub-agent access, and project-local workflows.

1. **Step representation:** *settled for now —* a step is a shell command **string**
   (`WorkflowStep { command }`). It is exactly what the user typed at the `bash`
   tool, so a future runner can hand it to the same `bash -c` path
   (`crates/tools`: `SandboxedCommand`) with no translation. Structured argv stays
   available later without changing the storage wrapper, and is the option to
   revisit if a runner needs stricter validation or declared parameters.
2. **Approval UX:** one approval per command versus a single approval showing the entire fixed sequence. Per-step checks are simpler and consistent with current behavior; grouped approval must still preserve explicit policy denies and must not become a stored allow.
3. **Task semantics:** *settled for now —* the task is **descriptive context
   only**. It is appended after `Task context:` in the prompt and is never
   interpolated into a command, so no parameter mechanism exists yet. Declared
   parameters that feed specific steps would be a new format field and a new
   validation surface; they are out of scope until the deterministic runner needs
   them.
4. **Sub-agent access:** whether `@workflow` may be used by sub-agents. Start with leader-only unless there is a concrete need and a safe, bounded execution model; children cannot answer interactive approvals.
5. **Project workflows:** defer until the trust and first-use review model is specified.

## Acceptance criteria

- `/workflow add` never silently saves unreviewed executable commands.
- Workflow names cannot escape the configured workflow directory.
- A workflow cannot grant permissions or sandbox access, and old approvals are never replayed.
- Every executed step is checked under the current session policy and uses the same sandbox as `bash`.
- Non-interactive runs fail closed on a permission ask.
- A failure is reported with partial-completion information and stops later steps by default.
- `@workflow:<name>` cannot be confused with a filesystem path, and task text is never directly interpolated into a shell command.
