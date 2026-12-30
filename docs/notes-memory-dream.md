# Notes, Memory, and `/dream`

**Status: implemented.** A practical guide to the three knowledge layers. Read
this if you are unsure which one to use, what the commands actually do, or why
an agent "forgot" something.

## At a glance

| You want to… | Use | Who triggers it |
| --- | --- | --- |
| A fact available in **every** future session, automatically | **memory** (`memory_add`, `/memory`, or edit the file) | you or the model |
| Jot something down now and decide later whether it matters | **note** (`note_add`) | usually the model |
| Turn a pile of notes into a few durable memories | **`/dream`** | you |
| Shrink, merge, correct, or prune memory | **`/memorize <task>`** | you |
| Reset context but leave a file behind for the next session | **`/clear`** | you |
| Find what was said in a past conversation | `recall` | the model (or ask it) |
| Shrink the current conversation to fit the context window | `/compact` | you |

The one-sentence version:

> **Notes are the inbox, memory is the permanent record, `/dream` is the sorting
> pass that moves a few notes into the permanent record, and `recall` searches
> the raw conversations.**

A note is **not** shown to the model later unless it searches for it. Memory **is**
shown to the model in every session, automatically.

## Privacy, in one paragraph

Notes live in the `notes` table of the harness SQLite database
(`$MY_RUST_HARNESS_DB` > `$HOME/.agents/harness.db`) — per database, not per
project. Memory is per-launch-directory project memory
(`<launch-dir>/.agents/memory/*.md`) plus global memory
(`$HOME/.agents/memory/*.md`), both plain Markdown files. System memory is
installed by an administrator under `/etc/my-harness/memory/*.md` and is read
only.


## TL;DR

| You want… | Use | Who triggers it |
| --- | --- | --- |
| A fact available in **every** future session, automatically | **memory** (`memory_add`, `/memory`, or edit the file) | you or the model |
| To jot something down now and decide later whether it matters | **note** (`note_add`) | usually the model |
| To turn a pile of notes into a few durable memories | **`/dream`** | you |
| To shrink, merge, correct, or prune memory against what you just did | **`/memorize <task>`** | you |
| To reset context but leave a file behind for the next session | **`/clear`** | you |
| To find what was said in a past conversation | `recall` | the model (or ask it) |
| To shrink the current conversation to fit the context window | `/compact` | you |
| To run a prompt on a schedule, or see what a job did | `--schedule-add`, `/schedule` (see [`schedule.md`](schedule.md)) | you, or cron via `--run-schedules` |

The one-sentence version:

> **Notes are the inbox, memory is the permanent record, `/dream` is the
> sorting pass that moves a few notes into the permanent record, and `recall`
> searches the raw conversations.**

A note is **not** shown to the model later unless it searches for it.
Memory **is** shown to the model in every session, automatically.

## The mental model

```
 during a session
 ┌─────────────────────────────────────────────────────────────┐
 │  model writes a note with note_add                          │
 │            │                                                │
 │            ▼                                                │
 │   notes table  (inbox: cheap, uncurated, NOT in the prompt) │
 │            │                                                │
 │            │  /dream  (offline promotion pass)              │
 │            ▼                                                │
 │   .agents/memory/*.md  (permanent, IN the prompt)           │
 └─────────────────────────────────────────────────────────────┘
```

Two properties matter more than anything else:

1. **A note costs nothing until it is searched.** It is not in the prompt, so
   writing one cannot pollute a later session.
2. **A memory costs context in every session, forever.** It is injected into
   the system prompt each time the history is built, so the set is kept small
   (budget: 2,000 characters) and entries are deduplicated.

That cost difference is the entire reason both exist. Use notes freely; use
memory deliberately.

## Notes

### What a note is

One durable-ish fact, a gotcha, a decision, or a TODO. It has:

- `body` — the fact, one or two sentences (max 4,000 chars);
- `kind` — free-form label: `fact`, `gotcha`, `decision`, `todo`, …;
- `subject` — optional; the file path or symbol it is about, so it can be
  re-checked for staleness later.

### How a user gets a note written

There is **no `/note` command**. The only writer is the model's `note_add`
tool, so you cause a note by asking the agent:

```
Note that `cargo test -p store` needs no network but the full suite takes ~90s.
```

More reliable, name the tool explicitly:

```
Use note_add to record this as a gotcha: bwrap needs `--bind /tmp /tmp`,
otherwise `cargo test` fails on mktemp. subject: crates/tools/src/sandbox.rs
```

To make it habitual, put an instruction in `AGENTS.md` (the model is told to
read it first) or in an agent persona via `/agents`:

```markdown
## Memory hygiene
After fixing a non-obvious bug, record the cause and the fix with `note_add`
(kind: gotcha, subject: the file). Do not call `memory_add` unless I say so.
```

Under the default session rules `note_add` is allowed without a permission
prompt, so this happens silently.

### How notes are read

- The model calls `note_search` — again, **you have to ask**:
  `search your notes for bwrap`.
- There is no `/notes` browser command. `/memory` lists only memory.
- Notes are **never** injected automatically.

### Where notes live

The `notes` table in the harness SQLite database:

```
--db  >  $MY_RUST_HARNESS_DB  >  $HOME/.agents/harness.db
```

So notes are **per database, not per project**. A note written in one repo is
visible from any directory that uses the same database, and invisible from a
run that points `MY_RUST_HARNESS_DB` somewhere else.

To inspect them by hand (no `sqlite3` CLI required):

```bash
python3 - <<'PY'
import sqlite3, os
db = os.path.expanduser("~/.agents/harness.db")
con = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
for row in con.execute("""
    select created_at, kind, subject, body
    from notes where superseded_by is null
    order by created_at desc
"""):
    print(row)
PY
```

### Superseded notes are hidden, not deleted

When a note is promoted or merged by `/dream`, it gets `superseded_by` set.
It then disappears from `note_search` and from future `/dream` passes, but the
row stays in the table as an audit trail. `DISCARD` does **not** supersede a
note; it merely declines it, leaving it available to a later pass.

This matters in practice: **promotion is one-way from the note's point of
view.** After `/dream` promotes a note, do not rely on the note surviving as
searchable — the durable copy is now the memory entry.

## Memory

### What memory is

A small set of reviewed facts, each stored as its own Markdown file with YAML
front matter:

| scope | directory | writable from a session |
| --- | --- | --- |
| `system` | `/etc/my-harness/memory/*.md` | no |
| `project` | `<launch-dir>/.agents/memory/*.md` | yes |
| `global` | `$HOME/.agents/memory/*.md` | yes |

- The body is plain Markdown, so you can read and edit it in any editor.
- The header is optional. A file containing only prose is read as a plain fact.
- Older `.json` files are still read; editing one rewrites it as Markdown.
- The **directory decides the scope**, so moving a file changes its scope.
- The readable file is the source of truth; there is no index to get stale.

### Machine-wide knowledge (the `system` scope)

System entries are installed for the whole machine by an administrator, under
`/etc/my-harness/memory/`. Every session reads them, and they are injected
**before** project and global entries, with a `[system:<kind>]` label so the
model can tell an administrator's fact from one the user recorded.

- A session never writes them. `memory_add` does not accept `system`, and
  `/memory edit` or `/memory remove` refuses a system entry with a message that
  names its file. Install or change them as an administrator: create a Markdown
  file in that directory in the same format as any other entry.
- `HARNESS_SYSTEM_MEMORY_DIR` sets a different directory, so an installer or a
  test can stage the files without touching `/etc`.
- A missing or unreadable directory means "no system memory". It does not stop
  a session and does not hide the project's own entries.
- `memory_search` and semantic search include system entries, because they are
  read-only reads of the same corpus.
- `/memorize` leaves system entries out of the set it proposes changes to, but
  counts their size against the prompt budget.

### Machine-wide instructions

`/etc/my-harness/AGENTS.md` is injected into every session's system prompt by
`app::prompt_parts_for`, the same way memory is rebuilt on each history build.
Sub-agents and unattended schedules receive it too; project
memory and `HANDOFF.md` remain scoped to their directory. It is instructions,
unlike memory (which is framed as data), so use it for administrator policy such
as "use the memory tools before searching files". Missing or unreadable files
degrade to no instructions. `HARNESS_SYSTEM_INSTRUCTIONS` overrides the path
for installers and tests.

### Why it is short

Memory is injected into the system prompt of *every* session, competing with
the conversation for the context window. The total is capped at 2,000
characters. A "memory" is therefore one durable fact, not a session summary and
not a detailed article. If you want a condensed conversation, that is
`/compact`, not memory.

### How to add memory

Three equivalent routes:

1. **Ask the model** (it calls `memory_add`):

   ```
   Remember permanently that this repo runs `cargo test` on the whole
   workspace and needs no network. Use memory_add, scope project.
   ```

2. **Use the tool's arguments explicitly** if you want control:
   `memory_add` takes `body` (required), `scope` (`project` / `global`,
   default `global`), `kind`, and `subject`. It does not accept `system`:
   machine-wide entries are administrator-installed.

3. **Edit the file yourself** — create `docs`-free Markdown at
   `.agents/memory/anything.md`:

   ```markdown
   ---
   kind: gotcha
   scope: project
   subject: crates/tools/src/sandbox.rs
   ---

   bwrap needs `--bind /tmp /tmp` or `cargo test` fails on mktemp.
   ```

   It applies on the next turn; no restart, no command.

### How to manage memory

```
/memory                    # list entries, budget usage, and file paths
/memory path               # print the system, project and global directories
/memory edit <id> <text>   # rewrite the body in place (keeps the file)
/memory edit <id>          # print the file path so you can edit it yourself
/memory remove <id>        # delete the entry
```

IDs may be given as any unique prefix or suffix of the id. `/memory` also
prints `! could not read …` for a file that fails to parse, so a typo does not
silently vanish.

### Why memory is injected, not stored in the prompt

It is appended at history-build time from the files, every time. That is why:

- editing a file takes effect on the next turn;
- a `git checkout` of committed memory is picked up immediately;
- a resumed session from a different directory sees the memory for the
  directory it is actually running in, not the one recorded at session start.

## `/dream`

### What it does

`/dream` is an **offline curation pass**, not a summary. It:

1. selects live notes that are old enough to have "settled" (a scheduled run
   waits 12 hours; a manual `/dream` waits 0, so everything is eligible),
   skipping notes already covered by memory;
2. sends them, with related existing memories, in a **single tool-less
   request** — so a scheduled run cannot act on the world;
3. asks for one verdict per note, as JSON:
   `{"verdicts": [{"note": "1", "action": "promote", "kind": "fact", "body": "…"}]}`;
4. applies the verdicts: promote creates a memory file and supersedes the
   note; merge rewrites an existing memory file; discard leaves the note
   alone.

It never hard-deletes anything, and a reply it cannot parse is an **error**,
not a silent no-op.

The JSON shape is also declared to the provider as a **response schema**, so a
provider that honours them cannot return a valid-but-unreadable answer. Three
endpoints spell that three ways (OpenAI's `response_format`, Anthropic's
`output_config.format`, Gemini's `responseMimeType` + `responseSchema`); the call
site only knows `store::verdict_format()`, and
[`docs/providers.md`](providers.md#structured-output) covers the translation and
what happens when an endpoint refuses it.

The format is deliberately **lenient**, not OpenAI's `strict`: a promotion has no
`reason` and a discard has no `body`, so requiring every field would force the model
to invent values. Only `note` and `action` are required.

### How to run it

```
/dream
```

It reports `Dreamed over N note(s): X promoted, Y merged, Z discarded.` or
`Nothing to curate`.

### Why it might say "Nothing to curate"

- There are no live notes (all are superseded or none were ever written).
- Every live note is too new — only relevant for scheduled runs, since manual
  `/dream` uses a zero settle time.

### Why it might fail with a format error

The requested answer is the JSON object above, and it is declared to the provider as
a response schema where the endpoint supports one. Two fallbacks keep that from
being a hard dependency:

- An endpoint that rejects the schema (`400` naming `response_format`,
  `output_config`, `responseSchema`, …) is re-asked **once** without it, so the
  schema degrades instead of the feature breaking.
- The parser also accepts the line form `PROMOTE <n> | <kind> | <fact>`,
  `MERGE <n> INTO <id> | <kind> | <fact>`, `DISCARD <n> | <reason>`, which is what
  the prompt documents for a provider that refused the schema.

The JSON parser is likewise tolerant of what models actually send: an array, a
`{"verdicts": …}` wrapper, a fenced block, or a compact `{"1": "promote"}` map. If a
reply fits none of those, the pass fails with the reply printed. That is intentional:
guessing here would write wrong facts into permanent memory. Re-run it; a second
attempt usually conforms.

### Scope choice when promoting

A note with a `subject` is promoted as `project`; a note without one is
promoted as `global`. Give notes a subject if the fact is only true in this
repository.

## Choosing between them

Ask yourself:

- **"Should every future session know this without being asked?"**
  → memory. Keep it short.
- **"Might this matter later, but I am not sure yet?"**
  → note, and promote it with `/dream` if it proves durable.
- **"What exactly did we do last week?"**
  → `recall` (transcript search), not notes.
- **"This conversation is too long."**
  → `/compact`, not memory.

Rules of thumb:

- Prefer `note_add` while working. It is free.
- Prefer `memory_add` when you catch yourself repeating the same instruction
  every session.
- Keep memory under budget; prune with `/memory remove` when the list grows.
- Give notes a `subject` if the fact is repository-specific.

## Sharing knowledge between sessions

Models have no memory of their own; the harness supplies context. The reliable
channel is **memory**, because it reaches the prompt without the model
choosing to look. Notes and `recall` are pull-based: they help only if the
model calls `note_search` / `recall`.

| Channel | Automatic? | Stored in | Scope |
| --- | --- | --- | --- |
| System prompt / `AGENTS.md` / agent persona | yes | session row + repo | per repo/session |
| Memory | yes, every history build | `.agents/memory/*.md` | per launch dir + `$HOME` |
| Notes | no (needs `note_search`) | `notes` table | per database |
| Transcript recall | no (needs `recall`) | `messages` + FTS | per database |
| Semantic search | no (needs `semantic_search`, and `/embed`) | `embeddings` table | per database |

The last row is the optional one: it ranks by cosine similarity instead of by
term, so it reaches a paraphrase the three keyword paths miss. It is off unless
`.agents/config.toml` has an `[embedding]` section, and the three paths above are
unchanged whether it is on or not. See [`semantic.md`](semantic.md).

Caveats that break sharing:

1. **Project memory is keyed to the launch directory, not the repository.**
   Launch from `crates/tools` and you read `crates/tools/.agents/memory`, a
   different set. Launch from the repo root for consistent memory.
2. **Notes and `recall` are per database.** A run with a different
   `MY_RUST_HARNESS_DB` sees different notes and transcripts.
3. **Global memory is per `$HOME`.** It does not travel with the repository.
4. **Memory is model-agnostic.** It is plain Markdown on disk, so switching
   models or providers keeps it.

To share with teammates or a fresh clone, commit `.agents/memory/` to the
repository. Check with `git status` — the directory is often untracked.

## Troubleshooting

**The agent ignored a note I asked it to write.**
Check that it actually called `note_add`; vague "remember this" may not
trigger it. Ask explicitly, or add the instruction to `AGENTS.md`.

**The agent forgot a note in a later session.**
That is the design: notes are not injected. Ask it to `note_search`. If the
fact must always be present, it belongs in memory.

**`/memory` is empty even though I wrote a note.**
`/memory` lists memory files only. Notes are in the database and are not shown
there.

**My memory does not apply in a subdirectory.**
Project memory is per launch directory. Either launch from the root or use
`scope: global`.

**A note disappeared from `note_search`.**
It was superseded by `/dream`. The durable copy is the memory entry; query the
`notes` table directly if you need the audit row.

**`/dream` changed nothing.**
No live notes are eligible, or every eligible note was discarded. Check the
report line.

## Current state of this repository (worked example)

At the time this document was written:

- `notes`: 10 rows, all `superseded_by` set → **0 live**. Their promotion
  targets (`01a2406c…`, `01a24064…`) no longer exist on disk, so those facts
  are currently not in the active memory set.
- Project memory: 5 `.md` files under `.agents/memory/`, covering the memory
  format, schema migrations, vestigial memory tables, FTS shapes, and
  permissions semantics.
- The `memory` table in the DB still holds 6 older rows. Nothing reads it;
  it is left over from before memory became file-backed.

Because no live notes remain, `/dream` currently reports "Nothing to curate".
To recover the stranded facts, either clear their `superseded_by` (so a later
`/dream` can re-promote them) or re-record the useful ones with `note_add` /
`memory_add`.

## Where the code lives

- `crates/store/src/notes.rs` — the note inbox.
- `crates/store/src/memory/` — file-backed memory and its budget (`types.rs`,
  `file.rs`, `paths.rs`, `store.rs`, `time.rs`, `shim.rs`, `render.rs`).
- `crates/store/src/dream.rs` — candidate selection, prompt, verdict parsing,
  application.
- `src/dream.rs` — runs the one-shot model request for `/dream`.
- `crates/chat/src/history.rs` — injects memory into the system prompt.
- `crates/tools/src/knowledge.rs` — `note_add`, `note_search`, `recall`.
- `crates/tools/src/memory.rs` — `memory_add`, `memory_search`.
- `crates/commands/src/lib.rs` — `/memory` and `/dream` parsing.