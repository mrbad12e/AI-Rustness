# `/skill` — installed skills

`/skill add <name>` creates a skill after choosing a scope. Project
skills live at `<project>/.agents/skills/<name>/SKILL.md`; global skills remain
at `~/.agents/skills/<name>/SKILL.md`. Invocation and mention resolution use
project-first precedence: a project skill shadows a same-named global skill.
`/skill list`, show, edit, remove, palettes and child-agent hints use the
 effective visible set.

`/skill add <name>` creates the chosen scope's skill directory and starter
`SKILL.md`, then opens it in the editor. The TUI uses a two-row picker like
`/provider`; the line REPL asks for `p` or `g`. Existing names in either scope
are not overwritten.

`/skill` runs a task under an installed skill, and lists, reads, edits, or
removes one. `/skill:<name> <task>` and `@skill:<name> <task>` share the same
name resolution: exact match, then a unique case-insensitive prefix, then a
unique case-insensitive substring. Missing or ambiguous `@skill:` references,
and turns that name multiple skills, are rejected before a model request instead
of silently running under only the first skill. A skill is a directory at `~/.agents/skills/<name>/` (or the
project-local path above) containing `SKILL.md`. The invocation puts that file
in front of the model and runs one ordinary turn, so the model follows the
procedure while it does the work.

Skills are directories a user creates — there is no `skill` tool in
`crates/tools` and no `/skill install` command — so nothing reaches a model
unless the user names a skill in a command.

## Command surface

`/skill` parses both the colon form (`/skill:name`) and the space form
(`/skill name`). Verbs are matched case-insensitively, and **only when they are
the last word on the line**.

| Form | Meaning |
| --- | --- |
| `/skill` or `/skill list` | List installed skills (name + `description:` front matter). |
| `/skill add <name>` | Choose Project or Global in the TUI picker (or enter `p`/`g` in the REPL), create `SKILL.md`, and open it in the editor. |
| `/skill:<name>` or `/skill <name>` | Read `SKILL.md` into the transcript. |
| `/skill:<name> <task>` | **Run one turn under the skill** with `task`. |
| `/skill:<name> show\|use\|load` | Aliases of reading the skill. |
| `/skill:<name> edit` | Open `SKILL.md` in `$VISUAL`, then `$EDITOR`, then `vi`. |
| `/skill:<name> remove` | Delete the skill directory after confirmation. |

Because a verb only wins as the last word, a task may start with one:
`/skill:design edit` edits, while `/skill:design edit the header` runs a turn
whose task is "edit the header". This is also why there is no longer an
"unknown option" error — an unrecognised trailing word *is* the task.

The single spec that drives `/help` and the palette is `CommandSpec { name:
"/skill", … }` at `crates/commands/src/lib.rs:87-91`; its description is the
task form first, then `list`, so this doc and that line must agree.

Parsing lives in `parse_skill` (`crates/commands/src/lib.rs:350`), which turns
the input into `SkillSubcommand` (`:237`). It slices the input after the command
word rather than re-joining split words, so a task keeps its own spacing and
line breaks — it becomes a prompt, and a model reads the line breaks.

## What the invocation actually sends

`skill_report` resolves the name and reads the file into a `SkillInvocation`
(name, task, absolute `SKILL.md` path, and the file's text), and
`SkillInvocation::prompt` composes the user message:

```
The user invoked the skill `review` with the task below. … they take precedence
over your general habits for it. They do not grant any capability — this
session's permission rules and the project's AGENTS.md still apply …

<skill name="review" path="/home/x/.agents/skills/review/SKILL.md">
…SKILL.md, front matter included…
</skill>

Task:
…the task, verbatim…

The skill's directory is `/home/x/.agents/skills/review`; read files beside it
with `read_file` …
```

Four decisions in that text are deliberate:

- **Instructions first, task last**, because the task is the thing that varies
  per invocation and should be the last thing read.
- **Scoped explicitly.** A skill is a procedure, not a permission grant. Saying
  so in the block is what keeps a `SKILL.md` from reading like an authority that
  can override this session's rules or `AGENTS.md`. Nothing in the code widens a
  permission for a skill, and the tool axis is unchanged.
- **The absolute path is included** because a skill may ship sibling files
  (scripts, references) and `read_file` already reaches them via the
  `skill_read_rules` grant.
- **`</skill>` inside the file is defused** to `&lt;/skill>`, the same way
  `mentions::expand` defuses an attached agent prompt: otherwise a `SKILL.md`
  containing that tag would end the block early and the rest of the file would
  read as prose from the harness.

The turn is then run by `crates/repl::submit_turn` (a composed-prompt entry
point) or, in the TUI, `Submission::Composed`. `run_once_report` is deliberately
*not* used for this: its job is to `@`-expand the whole line, and a `SKILL.md`
containing `@media` is not a mention. The front ends expand only the task
(`SkillInvocation::with_task`).

## Name matching and storage

A skill's name must pass `agents::validate_name` (reused by agent names): only
`[A-Za-z0-9_-]`, no `/`, `\`, `.`, `..`, NUL, and no more than 64 characters.
That check runs in `skill_path` (`crates/commands/src/lib.rs:752`) before
anything touches the filesystem, which is what stops `../etc` escaping
`~/.agents/skills`. Storage is `skill_dir()` (`:744`, `~/.agents/skills/`) and
`skill_path()` (`:752`, `<dir>/<name>/SKILL.md`); `read_skill` (`:759`) just
reads that file.

Loose matching is deliberate because skill names are long: `resolve_invocation`
(`:512`) calls `resolve_skill` (`:530`) and `match_skills` (`:891`), which tries
exact name first, then a unique case-insensitive prefix, then a
case-insensitive substring. Ambiguous input lists candidates instead of guessing;
a miss points at `/skill list`. `list_skills` (`:775`) skips directories without
a readable `SKILL.md`, so only usable skills appear.

Resolution happens in `commands`, before any request has been made, so
`/skill:reviw fix it` costs no model call — it returns
`No skill named 'reviw'. Run /skill list to see what is installed.` (or the
loose match, if unique).

## What each verb does and who runs it

`skill_report` (`crates/commands/src/lib.rs:563`) never prints — it returns
`SkillReport::{Info, Error, Edit, Remove, Invoke}` (`:553`) so each front end
presents results its own way:

| Report | REPL (`commands::handle`, `:1137`) | TUI (`src/chat_tui/slash.rs:139`) |
| --- | --- | --- |
| `Info(text)` | `println!` to stdout | `Update::Info(text)` into the visible transcript |
| `Error(text)` | `println!` to stdout | `Update::Error(text)` |
| `Edit(name)` | runs `edit_skill`, prints the path | `CommandOutcome::SkillEdit(name)` — editor opens after the TUI releases the terminal |
| `Remove(name)` | asks on stdin via `confirm`, then `remove_skill` | `CommandOutcome::SkillRemove(name)` — asks for a `y` in the normal input |
| `Invoke(invocation)` | returns `Handled::SkillInvoke`, run by `src/repl/skill.rs::run_skill` | `CommandOutcome::SkillInvoke(invocation)`, run through `run_ui_turn` with a `Submission::Composed` |

`Invoke` is the only variant that needs a chat client, which is why it is handed
back rather than rendered: `crates/commands` owns no HTTP. The TUI runs it
through the same live loop as a typed message, so streaming, Esc cancellation,
and the permission band behave identically.

`edit` runs `$VISUAL` → `$EDITOR` → `vi` (`editor_command`, `:841`); the TUI must
release raw mode and the alternate screen first, which it does through
`Terminal::run_external` (`crates/tui/src/terminal.rs:77`, called at
`src/chat_tui/mod.rs:272`). `remove` never deletes silently: confirmation is
required in both front ends.

## `--prompt` and schedules

A `--prompt` whose whole text is one `/skill:<name> <task>` line runs that
invocation (`src/repl/mod.rs::skill_invocation_from_line`), so a skill is usable
from a script or a schedule. The spelling is strict on purpose — one command
line, and `/skill` only — because `--prompt` sends everything else as ordinary
text and quietly changing that for some inputs would be worse than not
supporting it. `list`/`show`/`edit`/`remove` are refused there with a message
instead of being sent to the model as prose.

## Permissions

Reading `SKILL.md` is a permission question because the file lives outside the
launch directory. `default_session_rules`
(`crates/permissions/src/rules/defaults.rs:29`) grants read on
`<home>/.agents/skills` and its subtree via `skill_read_rules` (`:235`),
read-only, and deliberately stops below `~/.agents` because
`config.json` there holds provider API keys. See
[`docs/permissions.md`](permissions.md#the-default-profile) for the full profile.

Two things are worth being explicit about now that an invocation runs a turn:

- **A skill grants nothing.** There is no code path that changes the session's
  rules for a `/skill` turn. The block's "they do not grant any capability"
  sentence is documentation of a structural fact, not a request to the model.
- **Write is never granted.** A skill is an input, and only the user's editor
  writes one (`commands::edit_skill_command`). A `/skill` turn that decides to
  *improve* a skill is refused like any other write outside the project, and
  must use `request_access` like anything else.

## Sub-agents

`SubagentTarget::skills` carries one line from `commands::skills_hint()`
(`crates/commands/src/lib.rs:952`) into the child's prompt via
`chat::subagent::compose_subagent_prompt`, so a child knows the absolute
directory and installed names and can `read_file` a named skill. It cannot run
`/skill`. This exists because the read grant would otherwise be a capability
nothing knows how to use: a skill path is absolute and unguessable. Cross-link:
[`docs/subagents.md`](subagents.md).

A leader that wants a skill followed by a child puts the instructions in the
`subagent` call's `task` — the invocation prompt says so, because that is the
only channel a child has.

## TUI palette

Typing `/skill:` or `/skill ` switches the completer from commands to installed
skills; Tab/Enter inserts `/skill:<name> ` — **with a trailing space**, so the
task can be typed straight away. The list is seeded at startup by
`set_skill_entries` (`src/chat_tui/session.rs`), so a skill installed
mid-session needs a restart to appear. Palette code:
`crates/tui/src/app/access.rs` — `skill_query` (:489) extracts the partial name,
`skill_menu` (:539) ranks the matches, `complete_skill` (:654) inserts the
choice; `keys.rs:260-320` binds Tab/Enter/Esc. The trailing space also ends the
name query, so the palette dismisses as soon as the task starts — which is the
intended behaviour, since a space after the name means the argument phase.

## Where the code lives

- `crates/commands/src/lib.rs` — `COMMANDS` spec (:87-91), `parse_skill` (:350),
  `SkillSubcommand` (:237), `SkillInvocation` (:407) with `prompt`/`display`/
  `with_task`, `resolve_invocation` (:512), `resolve_skill` (:530),
  `skill_report` (:563), `skill_dir`/`skill_path`/`read_skill` (:744-764),
  `list_skills`/`skill_description`/`remove_skill` (:775-838),
  `editor_command`/`edit_skill_command`/`edit_skill` (:841-888),
  `match_skills` (:891), `skills_text` (:913), `skills_hint` (:952), `handle`
  Skill arm (:1137).
- `src/repl/skill.rs` — `run_skill`: expands the task, composes the prompt, and
  runs the turn.
- `src/repl/mod.rs` — `submit_turn` (composed prompts), `skill_invocation_from_line`
  (`--prompt`), `Handled::SkillInvoke` arm.
- `src/chat_tui/slash.rs` — TUI handling of `SkillReport` (:139),
  `CommandOutcome::SkillInvoke` (:294).
- `src/chat_tui/turn.rs` — `Submission::{Typed, Composed}` and `run_ui_turn`.
- `src/chat_tui/mod.rs` — the `CommandOutcome::SkillInvoke` arm (expands the
  task, then runs a live turn).
- `crates/tui/src/app/access.rs` — skill palette query/menu/completion.
- `crates/tui/src/app/keys.rs` — Tab/Enter/Esc for the skill palette (:260-320).
- `crates/permissions/src/rules/defaults.rs` — `default_session_rules` (:30-31),
  `skill_read_rules` (:235).
- `src/chat_tui/session.rs` — `set_skill_entries`, seeding the palette at startup.
- `crates/agents/src/lib.rs` — `validate_name`, reused for skill names.