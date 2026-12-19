//! A bounded, dependency-free walk that feeds the `@` palette with the files and
//! directories a user is likely to mention.
//!
//! The walk is deliberately shallow and capped: the palette only needs enough
//! candidates to make `@src/ma` findable, and a full tree walk of a large repo
//! on every keystroke (or at startup) would stall the UI. Build output, VCS
//! metadata, and dependency trees are skipped because they are noise.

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

/// Default cap on walked entries. Enough for a medium repository without making
/// startup or a refresh noticeable.
pub const DEFAULT_WALK_LIMIT: usize = 2_000;

/// Builds the palette's initial entry list: every agent, then every skill, then
/// every workflow, then up to `limit` files and directories under `base`.
///
/// Skills and workflows sit between the two for the same reason agents lead:
/// both are short, deliberate lists the user cannot find by guessing a path,
/// while the walked tree is long and deprioritised.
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

        // Sort each directory so the list is stable between runs and the
        // palette does not reshuffle when the filesystem order changes.
        let mut children: Vec<_> = read.flatten().collect();
        children.sort_by_key(|entry| entry.file_name());

        // Push directories in reverse so the depth-first walk visits them in
        // sorted order after the files at this level.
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
                    // Huge files are attachable but never useful to suggest.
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
