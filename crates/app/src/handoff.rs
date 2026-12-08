//! `/clear`: hand the current session off to `HANDOFF.md`, then reset.
//!
//! The command exists because `/new` throws the context away and `/compact`
//! squeezes it: neither leaves behind anything a *human* can read tomorrow. A
//! handoff does, and it is cheap because almost none of it is new —
//! `context::transcript` already renders a bounded document, `with_facts` already
//! extracts the files and commands mechanically, and `complete_responses` is the
//! one-shot request `/compact` and `/dream` both use.
//!
//! The one design rule that matters: **the model writes the file with
//! `str_replace`, never a whole-file `write_file`.** A single blind write of a
//! file that is about to become the only record of a session is exactly where a
//! mistake is unrecoverable, so the section-by-section edit plus the approval
//! prompt (and [`check`] afterwards) is the whole safety story.
//!
//! This module owns the prompt, the template, the verification, and the path. The
//! front ends own the turn and the session reset, because those need their own
//! client, observer and history.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// The file the handoff is written to, relative to the launch directory.
///
/// At the repository root on purpose: `.gitignore` ignores `.agents/`, so a
/// handoff put there would have no history to diff against. The root is also
/// where a human looks, and where a teammate or a fresh clone can find it.
pub const HANDOFF_FILE: &str = "HANDOFF.md";

/// The section headings, in order. One list, used by the prompt, the template and
/// the verifier, so the three cannot drift: a heading the model is not asked for
/// would fail every check, and one the checker does not know would let an empty
/// section through.
pub const SECTIONS: &[&str] = &[
    "Goal",
    "Where things stand",
    "Next steps",
    "Decisions and why",
    "Gotchas",
    "Open questions",
];

/// The two mechanically extracted sections. They are appended by the harness from
/// observed tool calls, not written by the model, so they cannot be hallucinated
/// and a wrong list is impossible rather than merely unlikely.
pub const FACT_SECTIONS: &[&str] = &["Files touched", "Commands that work"];

/// Hard cap on the file. A handoff is an index, not a transcript: it is injected
/// into every later session in this directory, and an unbounded one would spend
/// the context it exists to save.
pub const MAX_CHARS: usize = 8_000;

/// Cap on the transcript handed to the model, so a long session still fits one
/// request. The transcript is already clipped per message by `context`.
pub const MAX_TRANSCRIPT_CHARS: usize = 48_000;

/// The instructions sent with the transcript.
///
/// Written as a *rewrite* brief rather than a summary brief: the file is the
/// deliverable, and a diff of it is what a human reads next. It is explicit about
/// the two things models get wrong — inventing progress, and turning a handoff
/// into a diary.
pub const HANDOFF_SYSTEM_PROMPT: &str = "\
You are handing a coding session over to the next assistant, which will start with \
no memory of this conversation. You are given the session's summary and its recent \
transcript.

Write `HANDOFF.md` for that next assistant. It is an index, not a diary: short \
enough to read in a minute, specific enough to act on.

Rules:
- Report only what the transcript shows. If something is unknown, write that it is \
unknown; never infer progress that did not happen.
- No preamble, no \"I\", no meta-commentary. Bullets and file paths, not prose.
- Every item under Next steps must be actionable on its own: a command to run or a \
file and symbol to change.
- Leave a section out entirely when it does not apply. Do not write \"none\".
- Never restate the transcript, and never explain how a tool works.
- Do not list files or commands yourself: those two sections are filled in \
mechanically from what the tools actually touched.

Use exactly these headings, spelled this way, in this order:

## Goal
One or two sentences: what the user is trying to achieve.

## Where things stand
What is done and verified, and what is half-done.

## Next steps
Ordered, most important first.

## Decisions and why
A choice that was made and the reason, so it is not relitigated.

## Gotchas
A non-obvious constraint or failure that will bite again.

## Open questions
Something that needs the user to decide.
";

/// The skeleton a fresh handoff starts from.
///
/// The model is told to `str_replace` inside these sections, so the file starts
/// with every heading present and no content. That is what makes the checker
/// meaningful: a section still holding `- (fill in)` was not written, which is a
/// different failure from a section that legitimately does not apply (the model
/// removed the heading, as instructed).
pub fn template() -> String {
    let mut out = String::from("# HANDOFF\n\n");
    for section in SECTIONS {
        out.push_str(&format!("## {section}\n- (fill in)\n\n"));
    }
    out
}

/// The path of the handoff for a launch directory.
pub fn path_for(launch_dir: &str) -> PathBuf {
    Path::new(launch_dir).join(HANDOFF_FILE)
}

/// Read the handoff that applies in `launch_dir`, or an empty string.
///
/// A missing file is the normal case, not an error: most directories never run
/// `/clear`. A file that cannot be read is also treated as absent, because a
/// handoff is an enhancement to the prompt and must never be able to fail a
/// session.
pub fn read(launch_dir: &str) -> String {
    std::fs::read_to_string(path_for(launch_dir)).unwrap_or_default()
}

/// Write `text` to `path` through a temporary file and a rename.
///
/// The same shape as `store::memory::write_memory`: an interrupted write leaves
/// the previous handoff intact rather than a half-file, which matters because this
/// file is written immediately before the context that produced it is destroyed.
pub fn write(path: &Path, text: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let temporary = path.with_extension("md.tmp");
    std::fs::write(&temporary, text)
        .with_context(|| format!("writing {}", temporary.display()))?;
    std::fs::rename(&temporary, path)
        .with_context(|| format!("renaming into {}", path.display()))?;
    Ok(())
}

/// What [`check`] found wrong with a handoff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffCheck {
    /// Content the model never filled in, as `Section: reason`.
    pub problems: Vec<String>,
    /// Whether every non-fact section holds real content.
    pub ok: bool,
    pub chars: usize,
}

/// Verify a handoff before the session it describes is thrown away.
///
/// This is the guard that a single `write_file` cannot give. Four failures are
/// worth catching, and all four are ones a model actually produces:
///
/// 1. **Missing heading** — the model dropped a section it was asked to keep.
/// 2. **Placeholder still present** — `- (fill in)` survived, so nothing was said.
/// 3. **Empty section** — a heading with no bullets under it.
/// 4. **Over the cap** — the file is a transcript, not an index.
///
/// The mechanical sections (`Files touched`, `Commands that work`) are exempt from
/// the missing-heading rule: they are appended from observed tool calls, and a
/// session that touched nothing legitimately has neither.
pub fn check(text: &str) -> HandoffCheck {
    let mut problems = Vec::new();
    let chars = text.chars().count();
    if chars > MAX_CHARS {
        problems.push(format!(
            "the file is {chars} chars; the limit is {MAX_CHARS} — cut it down to an index"
        ));
    }
    for section in SECTIONS {
        let heading = format!("## {section}");
        let Some(start) = text.find(&heading) else {
            problems.push(format!("{section}: missing the `{heading}` heading"));
            continue;
        };
        let body = &text[start + heading.len()..];
        // The section ends at the next `## ` heading, if any.
        let body = match body.find("\n## ") {
            Some(end) => &body[..end],
            None => body,
        };
        let body = body.trim();
        if body.contains("(fill in)") {
            problems.push(format!("{section}: still holds the `(fill in)` placeholder"));
        } else if body.is_empty() {
            problems.push(format!("{section}: the heading has no content"));
        }
    }
    HandoffCheck {
        ok: problems.is_empty(),
        problems,
        chars,
    }
}

/// Render the fact sections from the session's tool calls.
///
/// Reuses `context::with_facts`, so the file and command lists are the same
/// mechanically-derived ones a compaction summary carries. Returns an empty string
/// when no tools ran, so a section with no evidence is omitted rather than shown
/// empty.
pub fn fact_sections(messages: &[chat_protocol::ChatMessage]) -> String {
    let facts = context::with_facts("", messages);
    if facts.trim().is_empty() {
        return String::new();
    }
    let mut out = String::new();
    for line in facts.lines() {
        // `context` renders `FILES TOUCHED: …` / `COMMANDS RUN: …`; a handoff reads
        // better as headings, and the checker's section names have to match.
        if let Some(rest) = line.strip_prefix("FILES TOUCHED: ") {
            out.push_str(&format!("\n## {}\n- {}\n", FACT_SECTIONS[0], rest.replace(", ", "\n- ")));
        } else if let Some(rest) = line.strip_prefix("COMMANDS RUN: ") {
            out.push_str(&format!("\n## {}\n- {}\n", FACT_SECTIONS[1], rest.replace("; ", "\n- ")));
        }
    }
    out
}

/// The message the model receives: the instructions plus a bounded transcript.
///
/// An existing handoff is included when there is one, because `/clear` can run
/// twice in a project and the second run should *update* the handoff rather than
/// overwrite what is still true.
pub fn prompt(transcript: &str, existing: &str) -> String {
    let mut out = String::from(HANDOFF_SYSTEM_PROMPT);
    if !existing.trim().is_empty() {
        out.push_str(
            "\n\nAn earlier handoff for this project already exists. Keep what is still true, \
             drop what is finished, and add what is new:\n\n",
        );
        let clipped: String = existing.chars().take(MAX_CHARS).collect();
        out.push_str(clipped.trim());
    }
    let transcript: String = transcript.chars().take(MAX_TRANSCRIPT_CHARS).collect();
    out.push_str("\n\nSession summary and transcript:\n\n");
    out.push_str(transcript.trim());
    out
}

/// Turn the model's reply into a file body plus the fact sections.
///
/// The reply is expected to be the Markdown document itself. A reply wrapped in a
/// fenced block is unwrapped, because that is the common shape and the fence would
/// otherwise become the first line of the file.
pub fn assemble(reply: &str, facts: &str) -> String {
    let body = unwrap_fence(reply).trim();
    let body = if body.starts_with("# HANDOFF") || body.starts_with("## ") {
        body.to_string()
    } else {
        // A model that answered with sections but no title still produced a usable
        // document; adding the title keeps the shape stable.
        format!("# HANDOFF\n\n{body}")
    };
    if facts.trim().is_empty() {
        return format!("{body}\n");
    }
    format!("{body}\n{facts}")
}

/// Strip one ``` fence around the whole reply, if present.
fn unwrap_fence(reply: &str) -> &str {
    let trimmed = reply.trim();
    if !trimmed.starts_with("```") {
        return trimmed;
    }
    let after = &trimmed[3..];
    // Drop the language tag on the fence line.
    let after = match after.split_once('\n') {
        Some((first, rest)) if !first.contains("## ") => rest,
        _ => after,
    };
    let end = after.rfind("```").unwrap_or(after.len());
    after[..end].trim_end()
}
/// Seed the template when the project has no handoff yet, and report whether it
/// did.
///
/// A skeleton with every heading present is what makes the model's edits
/// unambiguous and [`check`] meaningful: a section still holding `- (fill in)` was
/// not written, which is a different failure from a section that legitimately does
/// not apply (the model removed the heading, as instructed).
pub fn clear_prepare(launch_dir: &str) -> Result<(String, bool)> {
    let path = path_for(launch_dir);
    let existing = read(launch_dir);
    if !existing.trim().is_empty() {
        return Ok((existing, false));
    }
    let template = template();
    write(&path, &template)?;
    Ok((template, true))
}

/// The user turn that makes the model write the handoff.
///
/// Phrased as a **document to edit**, not a document to return: the whole point is
/// that the model produces it through approved `str_replace` calls, so a reply that
/// merely contains Markdown is the failure mode this wording exists to avoid.
pub fn clear_prompt(existing: &str, has_template: bool) -> String {
    let mut out = String::from(
        "Prepare this session's handoff before its context is reset.\n\n\
         Edit `HANDOFF.md` in the launch directory in place, using `str_replace` one section at \
         a time. Do not rewrite the whole file with `write_file`, and do not reply with the \
         document instead of editing it: the file is what the next session reads.\n\n\
         The file already contains the section headings. Replace each `- (fill in)` with real \
         content, and delete a heading entirely when that section does not apply.\n",
    );
    if has_template {
        out.push_str("\nThe template was just seeded, so every heading is present and empty.\n");
    }
    out.push_str(
        "\nRules for the content:\n\
         - Report only what this session actually did; never infer progress.\n\
         - Next steps must be actionable on their own: a command, or a file and symbol.\n\
         - Keep it under 100 lines. It is an index, not a transcript.\n\
         - Do not add a `Files touched` or `Commands that work` section; the harness appends \
         those from the tool calls it observed.\n\
         - If the handoff already has content, keep what is still true and drop what is finished.\n",
    );
    if !existing.trim().is_empty() {
        out.push_str("\nCurrent contents:\n\n");
        let clipped: String = existing.chars().take(MAX_CHARS).collect();
        out.push_str(clipped.trim());
        out.push('\n');
    }
    out
}

/// What [`clear_finish`] decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClearOutcome {
    pub path: String,
    pub chars: usize,
    /// Whether the mechanical sections had to be appended.
    pub facts_appended: bool,
}

/// Verify the handoff and append the mechanically derived sections.
///
/// Called *after* the turn and *before* the session is reset: a handoff that does
/// not pass [`check`] must leave the session open, because resetting would destroy
/// the only record of a badly written report. "The model said it wrote it" is not
/// evidence, so this reads the file.
pub fn clear_finish(launch_dir: &str, facts: &str) -> Result<ClearOutcome> {
    let path = path_for(launch_dir);
    let text = read(launch_dir);
    let verified = check(&text);
    if !verified.ok {
        anyhow::bail!(
            "{} is not a usable handoff yet, so this session was kept:\n  - {}\n\
             Fix the file (or run /clear again) and it will be checked the same way.",
            path.display(),
            verified.problems.join("\n  - ")
        );
    }
    let facts_appended = !facts.trim().is_empty();
    if facts_appended {
        write(&path, &merge_facts(&text, facts))?;
    }
    let chars = check(&read(launch_dir)).chars;
    Ok(ClearOutcome {
        path: path.display().to_string(),
        chars,
        facts_appended,
    })
}

/// Replace the mechanical sections in `text` with `facts`, keeping everything else.
///
/// The model is told not to write these sections, so they are appended when absent
/// and replaced when a previous `/clear` left an older list behind. Without the
/// replace case a second `/clear` in the same project would accumulate two
/// `## Files touched` sections and the checker would still call the file valid.
pub fn merge_facts(text: &str, facts: &str) -> String {
    let mut out = String::new();
    let mut skipping = false;
    for line in text.lines() {
        if let Some(heading) = line.strip_prefix("## ") {
            skipping = FACT_SECTIONS.contains(&heading.trim());
            if skipping {
                continue;
            }
        }
        if skipping {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    format!("{}\n{}", out.trim_end(), facts.trim_end())
}
