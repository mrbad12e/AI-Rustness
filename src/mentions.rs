//! `@`-mention expansion and palette data for the binary.
//!
//! The tokenizer, the block formats, the suggestion ranking, and the project
//! walk live in the `mentions` crate. This module is the thin adapter that
//! supplies the installed agents and seeds the TUI's `@` palette, so `@reviewer`
//! attaches a persona while `@src/main.rs` still attaches a file.

use std::path::{Path, PathBuf};

use agents::AgentStore;

pub use mentions::{
    AgentInfo, Expanded, MentionEntry, collect_entries, expand_mentions, expand_mentions_with,
};

/// Expands mentions relative to `base`, resolving `@<name>` against the
/// installed agents first.
///
/// A missing or unreadable agent directory only disables `@<agent>`; file and
/// directory mentions keep working, so this never fails the turn.
pub fn expand_with_installed_agents(text: &str, base: &Path) -> Expanded {
    expand_mentions_with(text, base, &installed_agents())
}

/// Loads the agents a mention may point at. Ordering is the store's (most
/// recently updated first), which is also the order the TUI palette shows.
pub fn installed_agents() -> Vec<AgentInfo> {
    match AgentStore::open().and_then(|store| store.list()) {
        Ok(agents) => agents.iter().map(AgentInfo::from_agent).collect(),
        Err(_) => Vec::new(),
    }
}

/// Seeds the `@` palette: every installed agent, then a bounded walk of the
/// current project. Called once at TUI startup, like `set_skills`.
pub fn palette_entries(base: &Path) -> Vec<MentionEntry> {
    collect_entries(base, &installed_agents(), mentions::DEFAULT_WALK_LIMIT)
}

/// Like [`palette_entries`], but relative to the current working directory.
pub fn palette_entries_here() -> Vec<MentionEntry> {
    palette_entries(&std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}