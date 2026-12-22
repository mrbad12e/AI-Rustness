//! Cross-session transcript search (episodic recall).
//!
//! The transcript is already the most valuable thing in the database and the
//! least reachable: `--resume` is the only way back into it, and that requires
//! knowing the session id up front. This module makes it searchable by content.
//!
//! Search is FTS5/BM25 rather than embeddings. At the size this database
//! reaches (a few thousand messages) keyword ranking is at least as good as
//! approximate nearest neighbours and needs no model call, no network, and no
//! extra dependency. If recall quality ever turns out to be the bottleneck, an
//! embedding column can be added beside this without changing the query path.

use anyhow::{Context, Result};
use rusqlite::params;

use crate::connection::Store;

/// One matched message, joined with enough session context to make it useful.
#[derive(Debug, Clone, PartialEq)]
pub struct RecallHit {
    pub session_id: String,
    pub title: String,
    pub role: String,
    pub seq: i64,
    pub created_at: String,
    /// The matched text, already clipped to a readable excerpt.
    pub excerpt: String,
    /// BM25 score from SQLite (lower/more negative is a better match).
    pub score: f64,
}

/// Excerpts are clipped for the same reason tool output is: a single long shell
/// result must not fill the window it is being recalled into.
const EXCERPT_CHARS: usize = 320;

impl Store {
    /// Search every stored message for `query`, newest session first among equal
    /// ranks.
    pub fn recall(&self, query: &str, limit: usize) -> Result<Vec<RecallHit>> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let limit = limit.clamp(1, 50) as i64;

        // FTS5 has its own expression syntax (`AND`, `OR`, `NEAR`, `*`, `-`, `:`),
        // and a bare user query like `fn main()` is a syntax error. Quoting each
        // term makes the search literal, which is what a code search wants: a
        // stray `-` or `(` must not turn into a query error or a negation.
        let expression = match to_fts_expression(query) {
            Some(expression) => expression,
            None => return Ok(Vec::new()),
        };

        // `rowid` on the contentless table is `messages.id`.
        let mut stmt = self
            .conn
            .prepare(
                "SELECT m.session_id, s.title, m.role, m.seq, m.created_at, m.content,
				        bm25(messages_fts) AS score
				 FROM messages_fts
				 JOIN messages m ON m.id = messages_fts.rowid
				 JOIN sessions s ON s.id = m.session_id
				 WHERE messages_fts MATCH ?1
				 ORDER BY score
				 LIMIT ?2",
            )
            .context("preparing recall query")?;

        let rows = stmt
            .query_map(params![expression, limit], |row| {
                let content: Option<String> = row.get(5)?;
                Ok(RecallHit {
                    session_id: row.get(0)?,
                    title: row.get(1)?,
                    role: row.get(2)?,
                    seq: row.get(3)?,
                    created_at: row.get(4)?,
                    excerpt: excerpt(content.as_deref().unwrap_or_default()),
                    score: row.get(6)?,
                })
            })
            .context("running recall query")?;

        let mut hits = Vec::new();
        for row in rows {
            hits.push(row?);
        }
        Ok(hits)
    }

    /// How many messages the index covers. `recall` returning nothing for text
    /// that visibly exists in a session is otherwise indistinguishable from the
    /// index being empty or stale.
    pub fn message_index_count(&self) -> Result<i64> {
        let count = self
            .conn
            .query_row("SELECT count(*) FROM messages_fts", [], |row| row.get(0))?;
        Ok(count)
    }
}

/// Turn a literal query into an FTS5 expression that matches every term.
///
/// Each whitespace-separated term is double-quoted so FTS5 treats it as text:
/// `"fn" "main"`. Inside a quoted phrase a `"` is escaped by doubling it.
/// Returns `None` when the query holds nothing searchable (only punctuation).
pub(crate) fn to_fts_expression(query: &str) -> Option<String> {
    to_fts_expression_or(query, false)
}

/// Like [`to_fts_expression`], but joins terms with `OR` instead of relying on
/// FTS5's implicit AND.
///
/// Used for clustering, where "mentioned anywhere nearby" is the goal, rather than
/// for a search where the user typed terms they expect to co-occur.
pub(crate) fn to_fts_expression_or(query: &str, any: bool) -> Option<String> {
    let terms: Vec<String> = query
        .split_whitespace()
        .filter(|term| term.chars().any(|c| c.is_alphanumeric()))
        .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
        .collect();
    if terms.is_empty() {
        return None;
    }
    let joiner = if any { " OR " } else { " " };
    Some(terms.join(joiner))
}

/// Collapse a matched message to a bounded, single-line excerpt.
///
/// Tool results and assistant turns can be enormous; a recall hit that returns
/// the whole of one is worse than no hit at all, so this keeps the head and
/// reports that it clipped.
fn excerpt(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= EXCERPT_CHARS {
        return flat;
    }
    let head: String = flat.chars().take(EXCERPT_CHARS).collect();
    format!("{}… ({} chars)", head, flat.chars().count())
}

#[cfg(test)]
#[path = "../test/recall.rs"]
mod tests;
