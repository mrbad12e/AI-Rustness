//! The ranked candidates behind the `@` palette.
//!
//! Suggestions mirror the slash-command palette: the caller supplies entries
//! (agent names, file paths, directory paths), the typed fragment is matched as
//! a case-insensitive subsequence, and exact/prefix matches rank first. The
//! crate owns the ranking so the order is the same everywhere it is used.

use crate::token::MentionQuery;

/// Most suggestions the palette offers at once; longer lists scroll around the
/// selection in the UI.
pub const SUGGESTION_LIMIT: usize = 50;

/// What kind of thing a mention refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MentionKind {
    Agent,
    File,
    Directory,
    /// An MCP server, addressed as `@mcp:<name>`.
    Mcp,
    /// An installed skill, addressed as `@skill:<name>`.
    Skill,
    /// An installed workflow recipe, addressed as `@workflow:<name>`.
    Workflow,
}

impl MentionKind {
    /// The label shown on a palette row.
    pub fn label(self) -> &'static str {
        match self {
            MentionKind::Agent => "agent",
            MentionKind::File => "file",
            MentionKind::Directory => "dir",
            MentionKind::Mcp => "mcp",
            MentionKind::Skill => "skill",
            MentionKind::Workflow => "workflow",
        }
    }
}

/// One thing the user can mention.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionEntry {
    /// The text placed after `@`, e.g. `reviewer` or `src/main.rs`.
    pub target: String,
    pub kind: MentionKind,
    /// Extra context shown next to the target, usually a description or a path.
    pub detail: String,
}

impl MentionEntry {
    pub fn agent(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            target: name.into(),
            kind: MentionKind::Agent,
            detail: description.into(),
        }
    }

    pub fn file(target: impl Into<String>) -> Self {
        let target = target.into();
        Self {
            detail: target.clone(),
            target,
            kind: MentionKind::File,
        }
    }

    pub fn directory(target: impl Into<String>) -> Self {
        let target = target.into();
        Self {
            detail: target.clone(),
            target,
            kind: MentionKind::Directory,
        }
    }

    /// An MCP server. The `mcp:` prefix is part of the target because that is
    /// exactly what the user types, so the palette row can be selected without
    /// rewriting the token.
    pub fn mcp(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            target: format!("mcp:{}", name.into()),
            kind: MentionKind::Mcp,
            detail: detail.into(),
        }
    }

    /// An installed skill, addressed as `@skill:<name>`.
    ///
    /// The `skill:` prefix is part of the target for the same reason as `mcp:`:
    /// it is what the user types, and it keeps a skill from colliding with an
    /// agent or a file that happens to share its name.
    pub fn skill(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            target: format!("skill:{}", name.into()),
            kind: MentionKind::Skill,
            detail: detail.into(),
        }
    }

    /// An installed workflow recipe, addressed as `@workflow:<name>`.
    ///
    /// The `workflow:` prefix is part of the target for the same reason as `mcp:`
    /// and `skill:`: it is what the user types, and it keeps a workflow from
    /// colliding with an agent or file that happens to share its name.
    pub fn workflow(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            target: format!("workflow:{}", name.into()),
            kind: MentionKind::Workflow,
            detail: detail.into(),
        }
    }
}

/// Ranks `entries` for the fragment typed at the cursor.
///
/// Agents are listed first so `@` alone reveals the personas, then skills, then
/// files and directories by score. The input order is the tie-breaker, keeping
/// the list stable between frames.
pub fn suggest<'a>(query: &MentionQuery, entries: &'a [MentionEntry]) -> Vec<&'a MentionEntry> {
    let needle = query.target.to_ascii_lowercase();
    let mut scored: Vec<(i32, &MentionEntry)> = entries
        .iter()
        .filter_map(|entry| {
            score(&entry.target, &needle).map(|score| {
                // A small, bounded nudge keeps agents above equal-scoring paths
                // without letting a weak agent match beat a strong path match.
                // Skills are nudged less: they are a short, deliberate list, but
                // a persona is still the more common thing to reach for. Workflows
                // get the same small nudge as skills.
                let bump = match entry.kind {
                    MentionKind::Agent => 5,
                    MentionKind::Skill => 3,
                    MentionKind::Workflow => 3,
                    _ => 0,
                };
                (score + bump, entry)
            })
        })
        .collect();
    scored.sort_by(|(left_score, left), (right_score, right)| {
        right_score
            .cmp(left_score)
            .then_with(|| left.target.cmp(&right.target))
    });
    scored
        .into_iter()
        .take(SUGGESTION_LIMIT)
        .map(|(_, entry)| entry)
        .collect()
}

/// Scores a case-insensitive subsequence match, or `None` when the needle does
/// not fit. Exact and prefix matches dominate; consecutive characters and an
/// early first match improve the rest.
pub fn score(haystack: &str, needle: &str) -> Option<i32> {
    if needle.is_empty() {
        return Some(0);
    }
    let hay: Vec<char> = haystack.to_ascii_lowercase().chars().collect();
    let needle: Vec<char> = needle.to_ascii_lowercase().chars().collect();
    let mut positions = Vec::with_capacity(needle.len());
    let mut from = 0;
    for ch in &needle {
        let pos = from + hay.get(from..)?.iter().position(|c| c == ch)?;
        positions.push(pos);
        from = pos + 1;
    }

    let mut score = 0;
    let mut previous = None;
    for (index, pos) in positions.iter().enumerate() {
        score += if *pos == index { 8 } else { 2 };
        if let Some(previous) = previous {
            if *pos == previous + 1 {
                score += 6;
            } else {
                score -= (*pos - previous - 1) as i32;
            }
        }
        previous = Some(*pos);
    }
    if hay.starts_with(&needle) {
        score += 40;
    }
    if hay == needle {
        score += 100;
    }
    score -= positions.first().copied().unwrap_or(0) as i32;
    Some(score)
}
