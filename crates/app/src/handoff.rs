//! `/clear`: hand the current session off to `HANDOFF.md`, then reset.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

pub const HANDOFF_FILE: &str = "HANDOFF.md";
pub const SECTIONS: &[&str] = &[
    "Objective",
    "Requirements",
    "Decisions",
    "Work State",
    "Next Move",
    "Relevant Files",
    "Important Context",
];
pub const WORK_STATE_SECTIONS: &[&str] = &["Completed", "Active", "Blocked"];
pub const FACT_SECTIONS: &[&str] = &["Files touched", "Commands that work"];
pub const MAX_CHARS: usize = 8_000;
pub const MAX_TRANSCRIPT_CHARS: usize = 48_000;

pub fn template() -> String {
    let mut out = String::from("# HANDOFF\n\n");
    for section in SECTIONS {
        out.push_str(&format!("## {section}\n"));
        if *section == "Work State" {
            for nested in WORK_STATE_SECTIONS {
                out.push_str(&format!("### {nested}\n- (fill in)\n\n"));
            }
        } else {
            out.push_str("- (fill in)\n\n");
        }
    }
    out
}

pub fn path_for(launch_dir: &str) -> PathBuf {
    Path::new(launch_dir).join(HANDOFF_FILE)
}
pub fn read(launch_dir: &str) -> String {
    let text = std::fs::read_to_string(path_for(launch_dir)).unwrap_or_default();
    if is_unwritten(&text) {
        String::new()
    } else {
        text
    }
}
pub fn is_unwritten(text: &str) -> bool {
    !text.lines().any(|line| {
        let line = line.trim();
        !line.is_empty()
            && !line.starts_with('#')
            && line.trim_start_matches('-').trim() != "(fill in)"
    })
}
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffCheck {
    pub problems: Vec<String>,
    pub ok: bool,
    pub chars: usize,
}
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
        let body = match body.find("\n## ") {
            Some(end) => &body[..end],
            None => body,
        };
        if *section == "Work State" {
            for nested in WORK_STATE_SECTIONS {
                let heading = format!("### {nested}");
                let Some(start) = body.find(&heading) else {
                    problems.push(format!(
                        "Work State/{nested}: missing the `{heading}` heading"
                    ));
                    continue;
                };
                let nested_body = &body[start + heading.len()..];
                let nested_body = match nested_body.find("\n### ") {
                    Some(end) => &nested_body[..end],
                    None => nested_body,
                };
                check_section_body(&mut problems, &format!("Work State/{nested}"), nested_body);
            }
        } else {
            check_section_body(&mut problems, section, body);
        }
    }
    HandoffCheck {
        ok: problems.is_empty(),
        problems,
        chars,
    }
}
fn check_section_body(problems: &mut Vec<String>, section: &str, body: &str) {
    let body = body.trim();
    if body.contains("(fill in)") {
        problems.push(format!(
            "{section}: still holds the `(fill in)` placeholder"
        ));
    } else if body.is_empty() {
        problems.push(format!("{section}: the heading has no content"));
    }
}

pub fn fact_sections(messages: &[chat_protocol::ChatMessage]) -> String {
    let facts = context::with_facts("", messages);
    if facts.trim().is_empty() {
        return String::new();
    }
    let mut out = String::new();
    for line in facts.lines() {
        if let Some(rest) = line
            .strip_prefix("- Observed files: ")
            .or_else(|| line.strip_prefix("FILES TOUCHED: "))
        {
            out.push_str(&format!(
                "\n## {}\n- {}\n",
                FACT_SECTIONS[0],
                rest.replace(", ", "\n- ")
            ));
        } else if let Some(rest) = line
            .strip_prefix("- Observed commands: ")
            .or_else(|| line.strip_prefix("COMMANDS RUN: "))
        {
            out.push_str(&format!(
                "\n## {}\n- {}\n",
                FACT_SECTIONS[1],
                rest.replace("; ", "\n- ")
            ));
        }
    }
    out
}
pub fn clear_prepare(launch_dir: &str) -> Result<(String, bool)> {
    let path = path_for(launch_dir);
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    if !existing.trim().is_empty() {
        return Ok((existing, false));
    }
    let template = template();
    write(&path, &template)?;
    Ok((template, true))
}
pub fn clear_prompt(existing: &str, has_template: bool) -> String {
    let mut out = String::from(
        "Prepare this session's handoff before its context is reset.\n\nEdit `HANDOFF.md` in the launch directory in place, using `str_replace` one section at a time. Do not rewrite the whole file with `write_file`, and do not reply with the document instead of editing it: the file is what the next session reads.\n\nUse the exact Markdown template already in `HANDOFF.md`. Keep every heading, replace each placeholder with concise, factual content, and use `(none)` when a section does not apply. Do not add headings outside this template.\n",
    );
    if has_template {
        out.push_str("\nThe template was just seeded, so every heading is present and empty.\n");
    }
    out.push_str("\nTemplate and content rules:\n- `## Objective`: state the user's remaining objective in one or two brief sentences.\n- `## Requirements`: preserve explicit constraints, preferences, acceptance criteria, and scope boundaries.\n- `## Decisions`: record consequential choices already made and why.\n- `## Work State`: keep the `### Completed`, `### Active`, and `### Blocked` headings; move finished goals to Completed, current work to Active, and unresolved obstacles to Blocked.\n- `## Next Move`: give an ordered list of concrete next actions, naming files, symbols, or commands where useful.\n- `## Relevant Files`: list at most 15 important files or directories another agent must open to continue, with a brief reason. Do not list everything that was merely read.\n- `## Important Context`: preserve facts the next session cannot easily recover, including exact errors, identifiers, URLs, commands, and workflow state.\n- Report only what this session actually did; never infer progress.\n- Keep each item terse and factual. This is a resume brief, not a transcript.\n- Do not add `## Files touched` or `## Commands that work` sections; the harness appends `Observed files` and `Observed commands` under Important Context from tool calls.\n- If the handoff already has content, keep what remains true and update stale or completed work rather than blindly appending.\n");
    if !existing.trim().is_empty() {
        out.push_str("\nCurrent contents:\n\n");
        let clipped: String = existing.chars().take(MAX_CHARS).collect();
        out.push_str(clipped.trim());
        out.push('\n');
    }
    out
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClearOutcome {
    pub path: String,
    pub chars: usize,
    pub facts_appended: bool,
}
pub fn clear_finish(launch_dir: &str, facts: &str) -> Result<ClearOutcome> {
    let path = path_for(launch_dir);
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let verified = check(&text);
    if !verified.ok {
        anyhow::bail!(
            "{} is not a usable handoff yet, so this session was kept:\n  - {}\nFix the file (or run /clear again) and it will be checked the same way.",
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
