//! `@`-mentions in user prompts.
//!
//! Today only filesystem targets are attached: `@src/main.rs` appends the file
//! contents to the user message, and `@src` appends a directory listing. Other
//! mention kinds (for example a future `@reviewer` agent) can be added in
//! [`resolve_mention`] without touching the tokenizer.
//!
//! Expansion happens once, before the message is sent and persisted, so a resumed
//! session replays exactly the content the model originally saw.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Per-file cap; larger files are attached with a truncation marker.
const MAX_FILE_BYTES: usize = 256 * 1024;
/// Total attachment budget per user message.
const MAX_TOTAL_BYTES: usize = 1024 * 1024;
/// Sentence punctuation commonly typed right after a mention.
const TRAILING_PUNCTUATION: &[char] = &['.', ',', ';', ':', '!', '?', ')', ']', '}'];

pub struct Expanded {
    pub text: String,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Mention {
    /// Raw token as typed, e.g. `@src/main.rs` or `@"notes file.md"`.
    raw: String,
    /// Path text without the `@`, quotes, or trailing punctuation.
    target: String,
}

/// Expands mentions relative to the current working directory.
pub fn expand_mentions(text: &str) -> Expanded {
    let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    expand_mentions_in(text, &base)
}

/// Expands mentions relative to `base`. Split out for tests.
pub fn expand_mentions_in(text: &str, base: &Path) -> Expanded {
    let mut expanded = text.to_string();
    let mut warnings = Vec::new();
    let mut seen = HashSet::new();
    let mut remaining = MAX_TOTAL_BYTES;

    for mention in parse_mentions(text) {
        if let Some(block) = resolve_mention(&mention, base, &mut seen, &mut remaining, &mut warnings)
        {
            expanded.push_str("\n\n");
            expanded.push_str(&block);
        }
    }

    Expanded {
        text: expanded,
        warnings,
    }
}

/// Finds `@...` tokens. A mention may start the line or follow whitespace or an
/// opening bracket, so `dev@example.com` and `a@b` are never treated as mentions.
fn parse_mentions(text: &str) -> Vec<Mention> {
    let mut mentions = Vec::new();
    let mut offset = 0;

    while let Some(found) = text[offset..].find('@') {
        let at = offset + found;
        let previous = text[..at].chars().next_back();
        offset = at + 1;
        if !can_start_mention(previous) {
            continue;
        }

        let rest = &text[offset..];
        if let Some(quoted) = rest.strip_prefix('"') {
            if let Some(end) = quoted.find('"') {
                let target = quoted[..end].trim();
                if !target.is_empty() {
                    mentions.push(Mention {
                        raw: format!("@\"{}\"", target),
                        target: target.to_string(),
                    });
                }
                offset += 1 + end + 1;
                continue;
            }
        }

        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let target = rest[..end].trim_end_matches(TRAILING_PUNCTUATION);
        if !target.is_empty() {
            mentions.push(Mention {
                raw: format!("@{}", &rest[..end]),
                target: target.to_string(),
            });
        }
        offset += end;
    }

    mentions
}

fn can_start_mention(previous: Option<char>) -> bool {
    match previous {
        None => true,
        Some(ch) => ch.is_whitespace() || matches!(ch, '(' | '[' | '{' | '<'),
    }
}

/// Resolves one mention to an attachment block. This is the extension point for
/// non-filesystem mentions such as a future `@<agent>`.
fn resolve_mention(
    mention: &Mention,
    base: &Path,
    seen: &mut HashSet<PathBuf>,
    remaining: &mut usize,
    warnings: &mut Vec<String>,
) -> Option<String> {
    let path = resolve_path(&mention.target, base);
    let Some(path) = path else {
        warnings.push(format!(
            "no file or directory at '{}' (from {})",
            mention.target, mention.raw
        ));
        return None;
    };

    let identity = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
    if !seen.insert(identity) {
        return None;
    }

    if path.is_dir() {
        return attach_directory(&path, &mention.target, warnings);
    }
    attach_file(&path, &mention.target, remaining, warnings)
}

fn resolve_path(target: &str, base: &Path) -> Option<PathBuf> {
    let mut candidate = if let Some(rest) = target.strip_prefix("~/") {
        std::env::var("HOME")
            .map(|home| PathBuf::from(home).join(rest))
            .unwrap_or_else(|_| PathBuf::from(target))
    } else {
        PathBuf::from(target)
    };
    if !candidate.is_absolute() {
        candidate = base.join(candidate);
    }
    candidate.exists().then_some(candidate)
}

fn attach_file(
    path: &Path,
    display: &str,
    remaining: &mut usize,
    warnings: &mut Vec<String>,
) -> Option<String> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => {
            warnings.push(format!("could not read '{}': {}", display, error));
            return None;
        }
    };
    if bytes.contains(&0) {
        warnings.push(format!("'{}' looks like a binary file; skipped", display));
        return None;
    }
    if *remaining == 0 {
        warnings.push(format!(
            "attachment budget exhausted; skipped '{}'",
            display
        ));
        return None;
    }

    let limit = MAX_FILE_BYTES.min(*remaining);
    let truncated = bytes.len() > limit;
    let slice = &bytes[..bytes.len().min(limit)];
    *remaining -= slice.len();

    let mut block = format!("<file path=\"{}\">\n", display);
    block.push_str(&String::from_utf8_lossy(slice));
    if !block.ends_with('\n') {
        block.push('\n');
    }
    if truncated {
        block.push_str(&format!("[truncated after {} bytes]\n", slice.len()));
    }
    block.push_str("</file>");
    Some(block)
}

fn attach_directory(
    path: &Path,
    display: &str,
    warnings: &mut Vec<String>,
) -> Option<String> {
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) => {
            warnings.push(format!("could not list '{}': {}", display, error));
            return None;
        }
    };

    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
            if is_dir {
                format!("{}/", name)
            } else {
                name
            }
        })
        .collect();
    names.sort();

    let mut block = format!("<directory path=\"{}\">\n", display);
    if !names.is_empty() {
        block.push_str(&names.join("\n"));
        block.push('\n');
    }
    block.push_str("</directory>");
    Some(block)
}

#[cfg(test)]
#[path = "../test/mentions.rs"]
mod tests;