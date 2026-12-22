//! `@`-mentions in user prompts: finding them, suggesting them, and expanding
//! them into attachment blocks.
//!
//! Three kinds are supported: a file (`@src/main.rs`), a directory (`@src`), and
//! an agent (`@reviewer`). Two namespaced kinds are added on top of those: an MCP
//! server (`@mcp:fs`) and a skill (`@skill:swarm`). The tokenizer, the suggestion
//! ranking, and the block formats live here so the REPL, the `/review` command, and
//! the TUI palette all agree on what a mention is and what it becomes.
//!
//! Expansion happens once, before the message is sent and persisted, so a
//! resumed session replays exactly the content the model originally saw.
//!
//! Layout:
//! - `expand`: turning a mention into a `<file>`/`<directory>`/`<agent>` block.
//! - `suggest`: the ranked candidates behind the TUI's `@` palette.
//! - `token`: finding mentions in a message and at the cursor.
//! - `walk`: a bounded project walk that feeds the palette.

mod expand;
mod suggest;
mod token;
mod walk;

pub use expand::{
    AgentInfo, Expanded, ImageRef, MAX_IMAGE_BYTES, McpInfo, SkillInfo, ToolInfo, WorkflowInfo,
    expand_mentions, expand_mentions_all, expand_mentions_full, expand_mentions_in,
    expand_mentions_with, is_mention_start,
};
pub use suggest::{MentionEntry, MentionKind, SUGGESTION_LIMIT, score, suggest};
pub use token::{Mention, MentionQuery, mention_at, parse_mentions};
pub use walk::{DEFAULT_WALK_LIMIT, collect_entries, walk};

#[cfg(test)]
#[path = "../test/mentions/mod.rs"]
mod tests;
