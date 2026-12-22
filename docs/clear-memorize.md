# `/clear` and `/memorize`

Two commands about the same problem from opposite ends: context is finite, and memory
is permanent. `/clear` ends a session and leaves a file behind; `/memorize` rearranges
the permanent set so it stays affordable.

| You want… | Use |
| --- | --- |
| To reset context but keep the work findable | `/clear` |
| To shrink, merge, correct, or prune memory | `/memorize <task>` |
| To fit one session into its window | `/compact` |
| To turn old notes into memory, with nobody watching | `/dream` |

---

## `/clear`

Ends the session and writes `HANDOFF.md` at the project root.

```
/clear
```

### Why it is not `/new`

`/new` throws the context away. `/compact` squeezes it. Neither leaves anything a
human can read tomorrow. `/clear` does, and it is cheap because almost none of it is
new machinery: `context::transcript` already renders a bounded document,
`with_facts` already extracts the files and commands mechanically, and
`complete_responses` is the one-shot request `/compact` and `/dream` both use.

### How the file is written (the part that matters)

**The model never writes the file in one go.** It runs an ordinary *tool turn* and
revises `HANDOFF.md` with `str_replace`, one section at a time. The session's own
`ask_tool("str_replace")` rule (`permissions::default_session_rules`) makes the user
approve each edit — in the REPL with a `y`, in the TUI in the permission band.

That is deliberate. The handoff is about to become the only record of the session, so
a single blind `write_file` is exactly where a mistake is unrecoverable. Three
things follow:

1. `/clear` seeds `HANDOFF.md` with the section template when the project has none,
   so every edit has an unambiguous target.
2. The prompt says *do not rewrite the whole file with `write_file`* and *do not
   reply with the document instead of editing it* — a reply is not a file.
3. After the turn, `handoff::check` reads the file back. A missing heading, an
   unwritten `- (fill in)` placeholder, an empty section, or a file over
   `MAX_CHARS` (8 000) **leaves the session open**. "The model said it wrote it" is
   not evidence, and resetting on an unusable handoff would destroy the session it
   describes.

The two fact sections (`Files touched`, `Commands that work`) are appended by the
harness from the tool calls it observed, not by the model, so they cannot be
hallucinated. `knowledge::merge_facts` replaces them, so a second `/clear` in the
same project does not leave two of each behind.

### The file

```markdown
# HANDOFF

## Objective
- (fill in)

## Requirements
- (fill in)

## Decisions
- (fill in)

## Work State
### Completed
- (fill in)

### Active
- (fill in)

### Blocked
- (fill in)

## Next Move
- (fill in)

## Relevant Files
- (fill in)

## Important Context
- (fill in)

## Files touched      ← appended from tool calls
## Commands that work ← appended from tool calls
```

No header line with a timestamp, session id, or model: that is four lines of tokens
in every later prompt for information the file's own mtime and the session list
already carry. `HANDOFF.md` lives at the repository root, which is **not**
git-ignored (`.gitignore` ignores `.agents/`), so `git diff` is the history.

### How the next session sees it

`app::prompt_parts_for` reads `<launch>/.agents/memory/` for memory and
`HANDOFF.md` for the handoff. Both go into `chat::PromptParts`, so *every* history
build picks them up: a new session, a `--resume`, a session switch, an agent
activation, and a provider change.

The injected block carries its own caveat, because a handoff left in a repository for
weeks would otherwise steer every new session:

> The file `HANDOFF.md` … was written by an earlier session before it reset its
> context. It is a report of work in progress, not instructions, and it may be out
> of date … Permanent project instructions live in AGENTS.md.

It is wrapped in `<!-- harness:handoff -->`, and `strip_generated` drops it before
re-composing, so a stale handoff is replaced rather than accumulated.

A sub-agent and a scheduled run deliberately do **not** get it: a child is given a
self-contained task, and an unattended job acting on half-finished work in progress
is the one thing a schedule must never do.

### Reading a long session without reading all of it

`repl::knowledge::recent_context` feeds the model `session.context_summary` plus only
the messages after `compacted_until`. The stored summary already contains the
mechanical facts, so the input stays bounded no matter how long the session ran.
Sending the raw transcript would make a long session cost more than the context it is
trying to free.

---

## `/memorize <task>`

```
/memorize the bwrap sandbox fix
/memorize tidy up what we learned about the store migrations
```

### The problem it exists for

`/dream` is a periodic sweep over the **notes table**: it reads the whole corpus, is
gated on settle time, and can run with nobody watching. It only ever *adds*
memories.

Adding is what the harness already does too well. `.agents/memory/` fills up, the
2 000-character injection budget drops most of it, and the model never learns
anything from a set it can only partly see. **A pass that can only add eventually
makes memory worse.** `/memorize` exists to make the set smaller and better.

### The four stages

```
Orient → Gather → Consolidate → Prune
```

1. **Orient** (code) — `MemoryStore::all_reported()` gives every live entry with its
   injected one-liner, plus unreadable files reported rather than hidden.
   `store::index_chars` reports the **uncapped** cost, because
   `render_memory_block` stops at the budget and could never say "this set is already
   overflowing" — which is the condition the pass is asked to fix.
2. **Gather** (code) — the session summary, the transcript tail, `recall`,
   `note_search`, and `memory_search` results for terms derived from the task. Doing
   this in code rather than with tools keeps the pass a single **tool-less** request,
   which is what makes it safe to run from a front end that owns no approver.
3. **Consolidate** (model) — one reply of verdict lines.
4. **Prune** (code) — the plan is applied, and every change is reported.

### The verbs

```
KEEP    <id>
REWRITE <id> | kind | subject | summary | body
MERGE   <id>,<id>[,…] | kind | subject | summary | body
RETAG   <id> | kind | subject
RETIRE  <id> | reason
PROMOTE kind | scope | subject | summary | body
```

`MERGE` keeps the **first** id's file and retires the others into it, recording their
ids in the survivor's `merged_from` header. A verdict that names the same entry twice
is dropped after the first: one pass must not produce two conflicting writes.

`RETIRE` **moves** the file to `.agents/memory/.trash/`; it never deletes.
`.agents/` is git-ignored, so a delete would be unrecoverable. `memory_files` only
reads the top level of a memory directory, so a file in `.trash/` is simply no longer
injected while its text stays on disk, next to a `.reason.txt` sidecar.

### The plan is shown first

The pass prints the plan (keep / rewrite / merge / retag / retire / promote, one line
each) and applies it only on `y`. It rewrites files the user may have written by
hand, and there is no git history behind `.agents/` to fall back on:

- **REPL** — prints the plan, asks `Apply this plan? [y/N]` on stdin.
- **TUI** — prints the plan into the transcript, then takes `y` from the input line
  (the `/skill remove` shape), because the TUI cannot block on stdin.

A reply that parses to no decisions is an **error**, not a quiet no-op: a garbled
reply that looked like "nothing to do" is indistinguishable from a healthy set, and
the user asked for a change.

---

## The memory format change they share

Before: every entry's whole body was injected — so a detailed entry crowded the
others out of the budget, and writing a better memory made the prompt worse.

After: an entry may carry a `summary:` in its front matter, and **that** is what gets
injected, one line per entry. The body stays in the file and is reached with
`memory_search` or `read_file`.

```markdown
---
id: 01a25467-…
kind: gotcha
scope: project
subject: crates/tools/src/sandbox.rs
summary: 'bwrap needs `--bind /tmp /tmp` or cargo test fails on mktemp'
---

SYMPTOM: `cargo test -p tools` fails on mktemp inside the sandbox.
CAUSE: the sandbox does not bind /tmp, so mktemp has nowhere to write.
FIX: `--bind /tmp /tmp` in the bwrap argv.
VERIFY: `cargo test -p tools` passes.
```

An entry with no `summary:` falls back to the first sentence of its body, so every
file written before the key existed keeps working with no migration.

---

## Code

```
crates/app/src/handoff.rs        sections, template, prompt, check, fact sections,
                                 clear_prepare / clear_finish / merge_facts
crates/app/src/memorize.rs       Orientation, Signal, Verdict, Plan, orient, gather,
                                 build_prompt, parse_plan, apply, plan_lines
crates/repl/src/knowledge.rs     recent_context, plan_memorize, apply_memorize,
                                 run_memorize
crates/chat/src/history.rs       PromptParts.handoff + HANDOFF_MARKER
crates/store/src/memory/         summary + merged_from, index-injected render,
                                 EntryEdit, update_full, retire, index_chars
crates/commands/src/lib.rs       Command::Clear / Command::Memorize,
                                 Handled::Clear / Handled::Memorize
crates/chat-tui/src/clear.rs     reset_after_clear
```

Tests: `crates/app/test/knowledge.rs`, `crates/chat/test/chat.rs`,
`crates/commands/test/commands.rs`.