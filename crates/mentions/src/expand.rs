//! Turning mentions into the attachment blocks the model sees.
//!
//! `@file` appends `<file path="…">…</file>`, `@dir` appends a sorted
//! `<directory path="…">` listing, and `@agent` appends the agent's definition as
//! `<agent name="…">…</agent>` so the model can adopt that persona for the turn.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::token::{Mention, can_start_mention, parse_mentions, trim_punctuation};

/// Per-file cap; larger files are attached with a truncation marker.
const MAX_FILE_BYTES: usize = 256 * 1024;
/// Total attachment budget per user message.
const MAX_TOTAL_BYTES: usize = 1024 * 1024;

/// An agent the tokenizer may resolve `@<name>` to. Carries only what an
/// attachment needs, so this crate stays independent of the agent store's file
/// layout and of any transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentInfo {
    pub name: String,
    pub description: String,
    pub system_prompt: String,
}

impl AgentInfo {
    pub fn new(name: impl Into<String>, description: impl Into<String>, system_prompt: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            system_prompt: system_prompt.into(),
        }
    }

    /// Copies the fields a mention needs out of an agent definition.
    pub fn from_agent(agent: &agents::Agent) -> Self {
        Self {
            name: agent.name.clone(),
            description: agent.description.clone(),
            system_prompt: agent.system_prompt.clone(),
        }
    }
}

/// The result of expanding every mention in one user message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expanded {
    /// The message with attachment blocks appended after the original text.
    pub text: String,
    /// Problems worth telling the user about. The raw token is never dropped, so
    /// the model still sees what was typed.
    pub warnings: Vec<String>,
}

/// Expands mentions relative to the current working directory, without agents.
pub fn expand_mentions(text: &str) -> Expanded {
    let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    expand_mentions_with(text, &base, &[])
}

/// Expands mentions relative to `base`, resolving `@<name>` against `agents`
/// before falling back to the filesystem.
pub fn expand_mentions_in(text: &str, base: &Path) -> Expanded {
    expand_mentions_with(text, base, &[])
}

/// Expands mentions relative to `base` with an agent list.
///
/// An agent is resolved before a path so a bare `@reviewer` reaches the persona;
/// agent names cannot contain `/` or `.`, so a real path never looks like one.
/// When both exist the file is still reachable as `@./reviewer`, and a warning
/// says so.
pub fn expand_mentions_with(text: &str, base: &Path, agents: &[AgentInfo]) -> Expanded {
    let mut expanded = text.to_string();
    let mut warnings = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut remaining = MAX_TOTAL_BYTES;

    for mention in parse_mentions(text) {
        if let Some(block) =
            resolve_mention(&mention, base, agents, &mut seen, &mut remaining, &mut warnings)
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

/// Resolves one mention to an attachment block.
fn resolve_mention(
    mention: &Mention,
    base: &Path,
    agents: &[AgentInfo],
    seen: &mut HashSet<String>,
    remaining: &mut usize,
    warnings: &mut Vec<String>,
) -> Option<String> {
    let path = resolve_path(&mention.target, base);

    if let Some(agent) = match_agent(&mention.target, agents) {
        if path.is_some() {
            warnings.push(format!(
                "attached agent '{}' for {}; a file with that name also exists (use @./{} for the file)",
                agent.name, mention.raw, mention.target
            ));
        }
        let identity = format!("agent:{}", agent.name);
        if !seen.insert(identity) {
            return None;
        }
        return attach_agent(agent, remaining, warnings);
    }

    let Some(path) = path else {
        warnings.push(format!(
            "no file, directory, or agent at '{}' (from {})",
            mention.target, mention.raw
        ));
        return None;
    };

    let identity = format!(
        "path:{}",
        fs::canonicalize(&path)
            .unwrap_or_else(|_| path.clone())
            .display()
    );
    if !seen.insert(identity) {
        return None;
    }

    if path.is_dir() {
        return attach_directory(&path, &mention.target, warnings);
    }
    attach_file(&path, &mention.target, remaining, warnings)
}

/// Finds an agent by exact name, then by a case-insensitive match.
fn match_agent<'a>(target: &str, agents: &'a [AgentInfo]) -> Option<&'a AgentInfo> {
    let target = trim_punctuation(target);
    if target.is_empty() {
        return None;
    }
    agents
        .iter()
        .find(|agent| agent.name == target)
        .or_else(|| {
            agents
                .iter()
                .find(|agent| agent.name.eq_ignore_ascii_case(target))
        })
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

fn attach_agent(
    agent: &AgentInfo,
    remaining: &mut usize,
    warnings: &mut Vec<String>,
) -> Option<String> {
    if *remaining == 0 {
        warnings.push(format!(
            "attachment budget exhausted; skipped agent '{}'",
            agent.name
        ));
        return None;
    }
    let prompt = agent.system_prompt.trim();
    if prompt.is_empty() {
        warnings.push(format!(
            "agent '{}' has an empty system prompt; skipped",
            agent.name
        ));
        return None;
    }

    let limit = MAX_FILE_BYTES.min(*remaining);
    let truncated = prompt.len() > limit;
    let mut block = format!(
        "<agent name=\"{}\" description=\"{}\">\n",
        agent.name,
        escape_attribute(&agent.description)
    );
    block.push_str(&prompt[..prompt.len().min(limit)]);
    block.push('\n');
    if truncated {
        block.push_str(&format!("[truncated after {} bytes]\n", limit));
    }
    block.push_str("</agent>");
    *remaining -= prompt.len().min(limit);
    Some(block)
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

    let mut block = format!("<file path=\"{}\">\n", escape_attribute(display));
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

    let mut block = format!("<directory path=\"{}\">\n", escape_attribute(display));
    if !names.is_empty() {
        block.push_str(&names.join("\n"));
        block.push('\n');
    }
    block.push_str("</directory>");
    Some(block)
}

/// Keeps a path or description from closing the tag attribute early.
fn escape_attribute(value: &str) -> String {
    value.replace('&', "&amp;").replace('"', "&quot;")
}

/// Whether `text` may start a mention at `index`. Exposed so callers highlight
/// exactly what the tokenizer would expand.
pub fn is_mention_start(text: &str, index: usize) -> bool {
    can_start_mention(text[..index].chars().next_back())
}