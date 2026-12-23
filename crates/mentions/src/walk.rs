//! Bounded, dependency-free filesystem walk for the `@` palette.

use std::fs;
use std::path::Path;

use crate::expand::{AgentInfo, SkillInfo, WorkflowInfo};
use crate::suggest::{MentionEntry, MentionKind};

/// Directories never walked: build output, VCS data, and dependency trees.
const SKIPPED_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "target",
    "node_modules",
    "dist",
    "build",
    ".venv",
    "__pycache__",
];

/// Largest file size the walk will suggest.
const MAX_FILE_BYTES: u64 = 512 * 1024;

/// Default cap on walked entries.
pub const DEFAULT_WALK_LIMIT: usize = 2_000;

/// Builds the palette list: agents, skills, workflows, then walked paths.
pub fn collect_entries(
    base: &Path,
    agents: &[AgentInfo],
    skills: &[SkillInfo],
    workflows: &[WorkflowInfo],
    limit: usize,
) -> Vec<MentionEntry> {
    let mut entries: Vec<MentionEntry> = agents
        .iter()
        .map(|agent| MentionEntry::agent(&agent.name, &agent.description))
        .collect();
    entries.extend(
        skills
            .iter()
            .map(|skill| MentionEntry::skill(&skill.name, &skill.description)),
    );
    entries.extend(
        workflows
            .iter()
            .map(|workflow| MentionEntry::workflow(&workflow.name, &workflow.description)),
    );
    entries.extend(walk(base, limit));
    entries
}

/// Lists mentionable paths under `base` as `/`-separated relative paths.
pub fn walk(base: &Path, limit: usize) -> Vec<MentionEntry> {
    let mut entries = Vec::new();
    let mut stack: Vec<std::path::PathBuf> = vec![base.to_path_buf()];

    while let Some(dir) = stack.pop() {
        if entries.len() >= limit {
            break;
        }
        let Ok(read) = fs::read_dir(&dir) else {
            continue;
        };

        // Keep filesystem order stable.
        let mut children: Vec<_> = read.flatten().collect();
        children.sort_by_key(|entry| entry.file_name());

        // Reverse push preserves sorted depth-first traversal.
        let mut subdirs = Vec::new();
        for child in children {
            if entries.len() >= limit {
                break;
            }
            let name = child.file_name();
            let name = name.to_string_lossy().to_string();
            if name.starts_with('.') || SKIPPED_DIRS.contains(&name.as_str()) {
                continue;
            }
            let path = child.path();
            let Ok(relative) = path.strip_prefix(base) else {
                continue;
            };
            let display = relative.to_string_lossy().replace('\\', "/");

            match child.file_type() {
                Ok(kind) if kind.is_dir() => {
                    entries.push(MentionEntry {
                        target: format!("{}/", display),
                        kind: MentionKind::Directory,
                        detail: display,
                    });
                    subdirs.push(path);
                }
                Ok(kind) if kind.is_file() => {
                    if child
                        .metadata()
                        .map(|meta| meta.len() > MAX_FILE_BYTES)
                        .unwrap_or(false)
                    {
                        continue;
                    }
                    entries.push(MentionEntry {
                        detail: display.clone(),
                        target: display,
                        kind: MentionKind::File,
                    });
                }
                _ => {}
            }
        }
        for path in subdirs.into_iter().rev() {
            stack.push(path);
        }
    }

    entries.truncate(limit);
    entries
}
