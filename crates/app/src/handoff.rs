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
///
/// An *unwritten* handoff is treated as absent too. [`clear_prepare`] seeds the
/// template before the model has written anything, so a `/clear` that fails
/// verification leaves one behind — and injecting it would put a page of empty
/// headings into every later session in the directory, spending the context the
/// file exists to save. The template is the one body [`check`] can prove nobody
/// wrote, which is why it is exactly what gets filtered here.
pub fn read(launch_dir: &str) -> String {
    let text = std::fs::read_to_string(path_for(launch_dir)).unwrap_or_default();
    if is_unwritten(&text) {
        String::new()
    } else {
        text
    }
}

/// Whether nobody has written anything into the file yet.
///
/// Deliberately narrower than [`check`]: this asks "did anyone write here?" while
/// the checker asks "is this a usable handoff?". A body that fails the checker for
/// a real reason — a shrunken section, a file one line over the cap — is still
/// someone's work, and the reader must serve it and [`discard_unwritten`] must
/// keep it. Only a page of headings and `(fill in)` placeholders is nothing.
pub fn is_unwritten(text: &str) -> bool {
    !text.lines().any(|line| {
        let line = line.trim();
        !line.is_empty()
            && !line.starts_with('#')
            && line.trim_start_matches('-').trim() != "(fill in)"
    })
}

/// Remove the seeded template after a `/clear` that did not produce a usable
/// handoff, so the failed attempt leaves nothing behind to be injected.
pub fn discard_unwritten(launch_dir: &str) -> Result<bool> {
    let path = path_for(launch_dir);
    let current = std::fs::read_to_string(&path).unwrap_or_default();
    if !is_unwritten(&current) {
        return Ok(false);
    }
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("removing {}", path.display())),
    }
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
    std::fs::write(&temporary, text).with_context(|| format!("writing {}", temporary.display()))?;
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
            problems.push(format!(
                "{section}: still holds the `(fill in)` placeholder"
            ));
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
            out.push_str(&format!(
                "\n## {}\n- {}\n",
                FACT_SECTIONS[0],
                rest.replace(", ", "\n- ")
            ));
        } else if let Some(rest) = line.strip_prefix("COMMANDS RUN: ") {
            out.push_str(&format!(
                "\n## {}\n- {}\n",
                FACT_SECTIONS[1],
                rest.replace("; ", "\n- ")
            ));
        }
    }
    out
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
    // The raw file, not [`read`]: a leftover template from a `/clear` that failed
    // verification is still the file the model is about to edit, and re-seeding
    // identical bytes at it would only report "seeded" a second time.
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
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
    // The raw file, not [`read`]: this verifies what the model just wrote, and a
    // filtered view would report an empty file as a series of missing headings
    // instead of naming the surviving placeholders, which is the message a user
    // can act on.
    let text = std::fs::read_to_string(&path).unwrap_or_default();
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
    let chars = check(&std::fs::read_to_string(&path).unwrap_or_default()).chars;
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
