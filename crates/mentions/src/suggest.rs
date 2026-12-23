//! Case-insensitive subsequence ranking for `@` palette candidates.

use crate::token::MentionQuery;

/// Maximum number of suggestions shown at once.
pub const SUGGESTION_LIMIT: usize = 50;

/// What kind of thing a mention refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MentionKind {
    Agent,
    File,
    Directory,
    /// `@mcp:<name>`.
    Mcp,
    /// `@skill:<name>`.
    Skill,
    /// `@workflow:<name>`.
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

    /// An MCP server, addressed as `@mcp:<name>`.
    pub fn mcp(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            target: format!("mcp:{}", name.into()),
            kind: MentionKind::Mcp,
            detail: detail.into(),
        }
    }

    /// An installed skill, addressed as `@skill:<name>`.
    pub fn skill(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            target: format!("skill:{}", name.into()),
            kind: MentionKind::Skill,
            detail: detail.into(),
        }
    }

    /// An installed workflow, addressed as `@workflow:<name>`.
    pub fn workflow(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            target: format!("workflow:{}", name.into()),
            kind: MentionKind::Workflow,
            detail: detail.into(),
        }
    }
}

/// Rank entries for the typed fragment, preserving input order for ties.
pub fn suggest<'a>(query: &MentionQuery, entries: &'a [MentionEntry]) -> Vec<&'a MentionEntry> {
    let needle = query.target.to_ascii_lowercase();
    let mut scored: Vec<(i32, &MentionEntry)> = entries
        .iter()
        .filter_map(|entry| {
            score(&entry.target, &needle).map(|score| {
                // Agents beat skills and workflows on near ties.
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

/// Scores a case-insensitive subsequence match, or `None` when the needle does not
/// fit. Exact and prefix matches dominate; consecutive characters help the rest.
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
