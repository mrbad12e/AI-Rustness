//! `@`-mentions in user prompts: finding, suggesting, and expanding them.
//!
//! Kinds: file (`@src/main.rs`), directory (`@src`), agent (`@reviewer`), MCP
//! server (`@mcp:fs`) and skill (`@skill:review`). Expansion happens once, before
//! the message is sent, so a resumed session replays what the model saw.
//!
//! - `expand`: a mention becomes a `<file>`/`<directory>`/`<agent>` block.
//! - `suggest`: the ranked candidates behind the TUI's `@` palette.
//! - `token`: finding mentions in a message and at the cursor.
//! - `walk`: a bounded project walk that feeds the palette.

mod expand;
mod suggest;
mod token;
mod walk;

pub use expand::{
    AgentInfo, Expanded, ImageRef, MAX_IMAGE_BYTES, McpInfo, SkillInfo, ToolInfo, WorkflowInfo,
    match_skill_names,
    expand_mentions, expand_mentions_all, expand_mentions_full, expand_mentions_in,
    expand_mentions_with, is_mention_start,
};
pub use suggest::{MentionEntry, MentionKind, SUGGESTION_LIMIT, score, suggest};
pub use token::{Mention, MentionQuery, mention_at, parse_mentions};
pub use walk::{DEFAULT_WALK_LIMIT, collect_entries, walk};

#[cfg(test)]
#[path = "../test/mentions/mod.rs"]
mod tests;
