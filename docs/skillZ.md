# `/skill` — installed skills

`/skill` lists, reads, edits, or removes an installed skill. A skill is a
directory at `~/.agents/skills/<name>/` containing `SKILL.md`, and `/skill`
brings that file into the user's visible transcript. Skills are directories a
user creates — there is no `skill` tool in `crates/tools` and no `/skill
install` command — so `/skill` is file management, not a model capability.

## Command surface

`/skill` parses both the colon form (`/skill:name`) and the old space form
(`/skill name`), and the name may be followed by a verb. Verbs are matched
case-insensitively.

| Form | Meaning |
| --- | --- |
| `/skill` or `/skill list` | List installed skills (name + `description:` front matter). |
| `/skill:<name>` or `/skill <name>` | Read `SKILL.md` into the transcript. |
| `/skill:<name> show\|use\|load` | Aliases of reading the skill. |
| `/skill:<name> edit` | Open `SKILL.md` in `$VISUAL`, then `$EDITOR`, then `vi`. |
| `/skill:<name> remove` | Delete the skill directory after confirmation. |

The single spec that drives `/help` and the palette is `CommandSpec { name: "/skill", … }` at `crates/commands/src/lib.rs:82-86`. Its description is `<skill-name>|list` plus the verb list, so this doc and that line must agree.

Parsing lives in `parse_skill` (`crates/commands/src/lib.rs:323-355`), which turns the input into `SkillSubcommand` (`:225-238`). `show`, `use`, and `load` are aliases of `Show` — `show` mirrors `/agents show <name>`, and `use`/`load` match the natural "load a skill" wording used in AGENTS.md — so `/skill:design show` reads instead of erroring. Any other trailing word becomes `Unknown { name, verb }`, and the error message names the offending word: `Unknown /skill option '<verb>' for skill '<name>'. Usage: /skill:<name> [show|edit|remove], /skill list`. That message is a fix for the earlier bug where the skill name was blamed instead of the bad verb.

A bare `/skill` with no name lists skills; a mistyped name that resolves to zero or many skills never reaches a verb, so the unknown-option error only happens after a name resolved and a real verb followed it.

## Name matching and storage

A skill's name must pass `agents::validate_name` (reused by agent names): only `[A-Za-z0-9_-]`, no `/`, `\`, `.`, `..`, NUL, and no more than 64 characters. That check runs in `skill_path` (`crates/commands/src/lib.rs:578-582`) before anything touches the filesystem, which is what stops `../etc` escaping `~/.agents/skills`. Storage is `skill_dir()` (`:569-574`, `~/.agents/skills/`) and `skill_path()` (`:576-582`, `<dir>/<name>/SKILL.md`); `read_skill` (`:584-589`) just reads that file.

Loose matching is deliberate because skill names are long: `resolve_skill` (`:368-386`) calls `match_skills` (`:714-736`), which tries exact name first, then a unique case-insensitive prefix, then a case-insensitive substring. Ambiguous input lists candidates instead of guessing; a miss points at `/skill list`. `list_skills` (`:600-629`) skips directories without a readable `SKILL.md`, so only usable skills appear.

## What each verb does and who runs it

`skill_report` (`crates/commands/src/lib.rs:390-417`) never prints — it returns `SkillReport::{Info, Error, Edit, Remove}` (`:360-366`) so each front end presents results its own way:

| Report | REPL (`commands::handle`, `:934-955`) | TUI (`src/chat_tui/slash.rs:148-159`) |
| --- | --- | --- |
| `Info(text)` | `println!` to stdout | `Update::Info(text)` into the visible transcript |
| `Error(text)` | `println!` to stdout | `Update::Error(text)` |
| `Edit(name)` | runs `edit_skill`, prints the path | `CommandOutcome::SkillEdit(name)` — editor opens after the TUI releases the terminal |
| `Remove(name)` | asks on stdin via `confirm`, then `remove_skill` | `CommandOutcome::SkillRemove(name)` — asks for a `y` in the normal input |

`edit` runs `$VISUAL` → `$EDITOR` → `vi` (`editor_command`, `:666-677`); the TUI must release raw mode and the alternate screen first, which it does through `Terminal::run_external` (`crates/tui/src/terminal.rs:77`, called at `src/chat_tui/mod.rs:272`). `remove` never deletes silently: confirmation is required in both front ends.

## The limitation — skills are not tools

This is the section that matters. `grep -i skill crates/tools` finds nothing: there is no skill entry in `tools()`, so a model cannot invoke a skill. And `/skill` output goes to the *user's* visible transcript — `Update::Info` → `push(Role::Info, …)` — never into `history`, so it never reaches the model. A model cannot see a skill the user loaded; content reaches a model only if the user pastes it, or an agent reads the file. Source: AGENTS.md:157 and `skill_report`'s own doc comment (`crates/commands/src/lib.rs:388-389`).

## Permissions

Reading `SKILL.md` is a permission question because the file lives outside the launch directory. `default_session_rules` (`crates/permissions/src/rules/defaults.rs:30-31`) grants read on `<home>/.agents/skills` and its subtree via `skill_read_rules` (`:177`), read-only, and deliberately stops below `~/.agents` because `config.json` there holds provider API keys. See [`docs/permissions.md`](permissions.md#the-default-profile) for the full profile; this doc only notes that the grant exists precisely so `/skill list` can name a skill a session is then allowed to read. Write is never granted — a skill is an input, and only the user's editor writes one (`commands::edit_skill_command`).

## Sub-agents

`SubagentTarget::skills` carries one line from `commands::skills_hint()` (`crates/commands/src/lib.rs:767-792`) into the child's prompt via `chat::subagent::compose_subagent_prompt`, so a child knows the absolute directory and installed names and can `read_file` a named skill. It cannot run `/skill`. This exists because the read grant would otherwise be a capability nothing knows how to use: a skill path is absolute and unguessable. Cross-link: [`docs/subagents.md`](subagents.md).

## TUI palette

Typing `/skill:` or `/skill ` switches the completer from commands to installed skills; Tab inserts `/skill:<name>` and Enter selects the highlighted one. The list is seeded at startup by `set_skill_entries` (`src/chat_tui/session.rs`), so a skill installed mid-session needs a restart to appear. Palette code: `crates/tui/src/app/access.rs` — `skill_query` (:532) extracts the partial name, `skill_menu` (:582) ranks the matches, `complete_skill` (:691) inserts the choice; `keys.rs:260-320` binds Tab/Enter/Esc. One honest gap: once the input contains a space (`/skill:design show`) the palette dismisses, because `skill_query` returns `None` on any whitespace. Acceptable, since the verb is short, but worth knowing.

## Where the code lives

- `crates/commands/src/lib.rs` — `COMMANDS` spec (:82-86), `parse_skill` (:323-355), `SkillSubcommand` (:225-238), `skill_report` (:390-417), `skill_dir`/:`skill_path`/:`read_skill` (:569-589), `list_skills`/:`skill_description`/:`remove_skill` (:600-663), `editor_command`/:`edit_skill_command`/:`edit_skill` (:666-712), `match_skills` (:714-736), `skills_hint` (:767-792), `handle` Skill arm (:934-955).
- `src/chat_tui/slash.rs` — TUI handling of `SkillReport` (:148-159).
- `crates/tui/src/app/access.rs` — skill palette query/menu/completion (:529-694).
- `crates/tui/src/app/keys.rs` — Tab/Enter/Esc for the skill palette (:260-320).
- `crates/permissions/src/rules/defaults.rs` — `default_session_rules` (:30-31), `skill_read_rules` (:177).
- `src/chat_tui/session.rs` — `set_skill_entries`, seeding the palette at startup.
- `crates/agents/src/lib.rs` — `validate_name`, reused for skill names.
