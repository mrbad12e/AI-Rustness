//! The optional embedding index: which rows have a vector, which are stale, and how
//! a query is answered by cosine similarity.
//!
//! This module stores and compares. It never *asks* a provider for an embedding:
//! `store` has no HTTP and no `tokio`, and keeping it that way is what lets the
//! knowledge tools and the whole test suite run offline. The caller with a network
//! client — `app::semantic` — fetches the vectors and hands them here to be stored.
//!
//! The three searchable layers are covered because they fail in the same way:
//! `recall` matches a transcript by BM25, `note_search` a note body, `memory_search`
//! a substring. All three miss a paraphrase, and none of them can be repaired by
//! tuning, because the words are simply different. What is deliberately *not* here:
//! any change to those paths. A session with no `[embedding]` section stores no
//! vectors and every existing query answers exactly as it did.

use std::collections::HashMap;

use anyhow::{Context, Result};
use rusqlite::{OptionalExtension, params};

use crate::connection::Store;
use crate::vector;

/// Which table a vector describes.
///
/// The spelling is the `row_kind` column's CHECK constraint, so it is also what a
/// hand-run SQL query sees.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EmbeddingKind {
    #[default]
    Message,
    Note,
    Memory,
}

impl EmbeddingKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::Note => "note",
            Self::Memory => "memory",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "message" | "transcript" | "recall" => Some(Self::Message),
            "note" => Some(Self::Note),
            "memory" => Some(Self::Memory),
            _ => None,
        }
    }

    /// The three kinds, for a sweep that has no caller to name one.
    pub const ALL: [Self; 3] = [Self::Message, Self::Note, Self::Memory];
}

/// The endpoint and model a vector came from, as one comparable value.
///
/// A model name alone is not enough: the same model served by two endpoints is not
/// guaranteed to be the same weights, and two vectors from different spaces are not
/// comparable — their dimensions may not even match. Storing the pair is what makes
/// "this corpus was built by something else" a checkable question instead of a
/// source of nonsense scores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddingSource(String);

impl EmbeddingSource {
    /// `base_url` is trimmed of its trailing slash so `…/v1` and `…/v1/` cannot
    /// split one source into two.
    pub fn new(base_url: &str, model: &str) -> Self {
        Self(format!(
            "{}|{}",
            base_url.trim().trim_end_matches('/'),
            model.trim()
        ))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One text waiting to be embedded.
///
/// The id is what a vector is stored against, so the caller must have written the
/// row (or be about to): a vector for a row that never existed is an orphan the
/// reader can never join back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddingTarget {
    pub kind: EmbeddingKind,
    pub row_id: String,
    pub text: String,
}

/// A row's stored vector, with the source and freshness that produced it.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredEmbedding {
    pub kind: EmbeddingKind,
    pub row_id: String,
    /// `None` is the explicit stale marker a trigger writes when the text changed.
    pub text_sha256: Option<String>,
    pub source: String,
    pub dims: usize,
    pub created_at: String,
}

/// One semantic hit: a row id and its similarity to the query.
#[derive(Debug, Clone, PartialEq)]
pub struct VectorHit {
    pub kind: EmbeddingKind,
    pub row_id: String,
    /// Cosine similarity in `-1.0..=1.0`; higher is closer.
    pub score: f32,
}

/// The row behind a vector, resolved back to the text a model can act on.
///
/// A vector is a number and a row id is not an answer; whoever reports a hit has to
/// join back to the row, and doing it here means the three kinds resolve through one
/// query each rather than through SQL copied into `tools`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddingRow {
    /// The text that was embedded, so an excerpt shows what matched.
    pub text: String,
    /// For a message: its session id, title, role, seq and timestamp.
    pub session_id: String,
    pub title: String,
    pub role: String,
    pub seq: i64,
    pub created_at: String,
    /// For a note: its kind and subject.
    pub kind: String,
    pub subject: String,
}

/// What one indexing pass needs to know about a row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexCandidate {
    pub kind: EmbeddingKind,
    pub row_id: String,
    pub text: String,
    /// The hash of `text` right now, compared against the stored one.
    pub text_sha256: String,
}

/// The hash an embedded text is keyed by.
///
/// Reuses the asset store's SHA-256 rather than adding a second hash: it is already
/// hand-written for exactly this reason (no dependency to discover missing in an
/// offline registry), and one implementation cannot disagree with itself about a
/// row being stale.
pub fn text_sha256(text: &str) -> String {
    crate::assets::content_id(text.as_bytes())
}

impl Store {
    /// Cheap readiness check for search suggestions; never fetch vector blobs.
    pub fn has_current_vector(
        &self,
        kind: EmbeddingKind,
        source: &EmbeddingSource,
    ) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM searchable_embeddings WHERE row_kind = ?1
			 AND source = ?2 AND text_sha256 IS NOT NULL)",
            params![kind.as_str(), source.as_str()],
            |row| row.get(0),
        )?)
    }

    /// The number of stored vectors, and how many of them are stale.
    ///
    /// Two numbers, not one: "nothing is indexed" and "everything is stale" have
    /// different fixes (configure a provider, or run `/embed`), and a single count
    /// leaves the user guessing which one they have.
    pub fn embedding_stats(&self, kind: EmbeddingKind) -> Result<(i64, i64)> {
        Ok(self.conn.query_row(
            "SELECT count(*), count(*) - count(text_sha256)
			 FROM searchable_embeddings WHERE row_kind = ?1",
            params![kind.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    }

    /// Every vector recorded for `kind`, newest first.
    ///
    /// Exposed for `/doctor` and the index report, which need to say *which* model
    /// produced the corpus — a vector from a different model is not comparable, and
    /// answering "no match" to every query because half the corpus is from another
    /// space is the failure this reporting exists to prevent.
    pub fn stored_embeddings(&self, kind: EmbeddingKind) -> Result<Vec<StoredEmbedding>> {
        let mut stmt = self.conn.prepare(
            "SELECT row_id, text_sha256, source, dims, created_at
			 FROM searchable_embeddings WHERE row_kind = ?1 ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map(params![kind.as_str()], |row| {
            Ok(StoredEmbedding {
                kind,
                row_id: row.get(0)?,
                text_sha256: row.get(1)?,
                source: row.get(2)?,
                dims: row.get::<_, i64>(3)? as usize,
                created_at: row.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Links one vector to its row. Re-embedding the same text is a no-op, so a
    /// retried pass cannot fail on the primary key.
    pub fn put_embedding(
        &self,
        target: &EmbeddingTarget,
        source: &EmbeddingSource,
        values: &[f32],
    ) -> Result<()> {
        let Some(blob) = vector::encode(values) else {
            anyhow::bail!(
                "cannot store a {} embedding for {}: dimensions must be 1..={} and every \
				 component finite",
                values.len(),
                target.row_id,
                vector::MAX_DIMS
            );
        };
        let hash = text_sha256(&target.text);
        self.conn
            .execute(
                "INSERT INTO embeddings (row_kind, row_id, text_sha256, source, dims, vector)
				 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
				 ON CONFLICT(row_kind, row_id) DO UPDATE SET
				     text_sha256 = excluded.text_sha256,
				     source      = excluded.source,
				     dims        = excluded.dims,
				     vector      = excluded.vector,
				     created_at  = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
                params![
                    target.kind.as_str(),
                    target.row_id,
                    hash,
                    source.as_str(),
                    values.len() as i64,
                    blob
                ],
            )
            .with_context(|| {
                format!(
                    "storing the {} embedding for {}",
                    target.kind.as_str(),
                    target.row_id
                )
            })?;
        Ok(())
    }

    /// Drops a row's vector. Used when a row is retired, and by a rebuild.
    pub fn delete_embedding(&self, kind: EmbeddingKind, row_id: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM embeddings WHERE row_kind = ?1 AND row_id = ?2",
            params![kind.as_str(), row_id],
        )?;
        Ok(())
    }

    /// Forgets every vector of one kind, so the corpus can be rebuilt from scratch.
    ///
    /// Needed because the alternative after a wrong model or a bad index is per-row
    /// surgery: "rebuild" is the operation a user actually wants, and it has to be
    /// one statement rather than a scan.
    pub fn clear_embeddings(&self, kind: Option<EmbeddingKind>) -> Result<usize> {
        let removed = match kind {
            Some(kind) => self.conn.execute(
                "DELETE FROM embeddings WHERE row_kind = ?1",
                params![kind.as_str()],
            )?,
            None => self.conn.execute("DELETE FROM embeddings", [])?,
        };
        Ok(removed)
    }

    /// The rows that still need a vector: never indexed, or marked stale by a
    /// trigger because their text changed.
    ///
    /// `semantic_messages` limits transcript candidates to requests and answers.
    /// The broader FTS index remains available for raw tool evidence.
    pub fn embedding_candidates(
        &self,
        kind: EmbeddingKind,
        source: &EmbeddingSource,
        limit: usize,
    ) -> Result<Vec<IndexCandidate>> {
        let limit = limit.clamp(1, 1000) as i64;
        let mut out = Vec::new();
        match kind {
            EmbeddingKind::Message => {
                let mut stmt = self.conn.prepare(
                    "SELECT CAST(m.id AS TEXT), m.content
					 FROM semantic_messages m
					 LEFT JOIN embeddings e
					        ON e.row_kind = 'message' AND e.row_id = CAST(m.id AS TEXT)
					 WHERE e.row_id IS NULL OR e.text_sha256 IS NULL OR e.source <> ?1
					 ORDER BY m.id
					 LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![source.as_str(), limit], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?;
                for row in rows {
                    let (row_id, text) = row?;
                    out.push(candidate(kind, row_id, text));
                }
            }
            EmbeddingKind::Note => {
                let mut stmt = self.conn.prepare(
                    "SELECT CAST(n.id AS TEXT), n.body, n.subject
					 FROM notes n
					 LEFT JOIN embeddings e
					        ON e.row_kind = 'note' AND e.row_id = CAST(n.id AS TEXT)
					 WHERE n.superseded_by IS NULL
					   AND (e.row_id IS NULL OR e.text_sha256 IS NULL OR e.source <> ?1)
					 ORDER BY n.created_at DESC
					 LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![source.as_str(), limit], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })?;
                for row in rows {
                    let (row_id, body, subject) = row?;
                    // The subject is the "what is this about" half of a note, and a
                    // query naming a path should reach it: `note_search` searches the
                    // body only, so including the subject here is a deliberate gain
                    // rather than an accident.
                    out.push(candidate(kind, row_id, embeddable_note(&subject, &body)));
                }
            }
            EmbeddingKind::Memory => {
                // Memory is files, so there is nothing to join against: the caller
                // supplies the entries and this compares them. Kept as an empty list
                // so the dispatcher has one shape for all three kinds.
            }
        }
        Ok(out)
    }

    /// The memory entries that need a vector, given the entries on disk.
    ///
    /// Not a database query like the other two: curated memory lives in Markdown
    /// files under `.agents/memory/`, so the *set* comes from the filesystem and the
    /// database only answers "does this id already have a current vector". That is
    /// also why a hand-edited file is picked up: its text no longer hashes to the
    /// stored one.
    pub fn missing_memory_embeddings(
        &self,
        entries: &[crate::Memory],
        source: &EmbeddingSource,
    ) -> Result<Vec<IndexCandidate>> {
        let mut stmt = self.conn.prepare(
            "SELECT text_sha256, source FROM embeddings
			 WHERE row_kind = 'memory' AND row_id = ?1",
        )?;
        let mut out = Vec::new();
        for memory in entries {
            if memory.body.trim().is_empty() {
                continue;
            }
            let existing = stmt
                .query_row(params![memory.id], |row| {
                    Ok((row.get::<_, Option<String>>(0)?, row.get::<_, String>(1)?))
                })
                .ok();
            let text = embeddable_memory(memory);
            let hash = text_sha256(&text);
            let current = match &existing {
                Some((stored, stored_source)) => {
                    stored.as_deref() == Some(hash.as_str()) && stored_source == source.as_str()
                }
                None => false,
            };
            if !current {
                out.push(candidate(EmbeddingKind::Memory, memory.id.clone(), text));
            }
        }
        Ok(out)
    }

    /// Ranks stored vectors against a query vector.
    ///
    /// Two filters are applied before any arithmetic, because both are far cheaper
    /// than a comparison and produce a wrong answer if skipped:
    ///
    /// - **the source must match**, since two models' vectors are not comparable;
    /// - **stale rows are skipped**, since their text is no longer what the vector
    ///   was computed from. Reporting a stale hit as the best match is worse than
    ///   reporting nothing: the excerpt shown to the model would contradict the
    ///   score that found it.
    ///
    /// `limit` is applied after sorting, so the ranking is over the whole corpus
    /// rather than the first `limit` rows the database happened to return.
    pub fn search_embeddings(
        &self,
        kind: EmbeddingKind,
        source: &EmbeddingSource,
        query: &[f32],
        limit: usize,
    ) -> Result<Vec<VectorHit>> {
        let mut stmt = self.conn.prepare(
            "SELECT row_id, dims, vector FROM searchable_embeddings
			 WHERE row_kind = ?1 AND source = ?2 AND text_sha256 IS NOT NULL",
        )?;
        let rows = stmt.query_map(params![kind.as_str(), source.as_str()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)? as usize,
                row.get::<_, Vec<u8>>(2)?,
            ))
        })?;
        let mut hits = Vec::new();
        for row in rows {
            let (row_id, dims, blob) = row?;
            // A row whose blob and dimension disagree is corrupt; skipping it keeps
            // one bad write from failing the whole search.
            let Some(values) = vector::decode(&blob, dims) else {
                continue;
            };
            let Some(score) = vector::cosine(query, &values) else {
                continue;
            };
            hits.push(VectorHit {
                kind,
                row_id,
                score,
            });
        }
        // Descending score, ties broken by row id so a repeated query cannot
        // reorder itself between calls (`sort_by` is stable, but the database's
        // row order is not part of its contract).
        hits.sort_by(|left, right| {
            right
                .score
                .partial_cmp(&left.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| left.row_id.cmp(&right.row_id))
        });
        hits.truncate(limit.clamp(1, 100));
        Ok(hits)
    }

    /// The stored vectors for `kind`, as `row id -> similarity`, ranked.
    ///
    /// A convenience for the memory path, where the entries come from the
    /// filesystem and there is nothing to join against on the way back out.
    pub fn search_embeddings_scored(
        &self,
        kind: EmbeddingKind,
        source: &EmbeddingSource,
        query: &[f32],
    ) -> Result<HashMap<String, f32>> {
        Ok(self
            .search_embeddings(kind, source, query, 100)?
            .into_iter()
            .map(|hit| (hit.row_id, hit.score))
            .collect())
    }
    /// The row behind a vector, resolved back to the text a model can act on.
    pub fn embedding_row_text(&self, kind: EmbeddingKind, row_id: &str) -> Option<EmbeddingRow> {
        match kind {
            EmbeddingKind::Message => self
                .conn
                .query_row(
                    "SELECT m.content, m.session_id, s.title, m.role, m.seq, m.created_at
					 FROM semantic_messages m JOIN sessions s ON s.id = m.session_id
					 WHERE m.id = CAST(?1 AS INTEGER)",
                    params![row_id],
                    |row| {
                        Ok(EmbeddingRow {
                            text: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                            session_id: row.get(1)?,
                            title: row.get(2)?,
                            role: row.get(3)?,
                            seq: row.get(4)?,
                            created_at: row.get(5)?,
                            kind: String::new(),
                            subject: String::new(),
                        })
                    },
                )
                .optional()
                .ok()
                .flatten(),
            EmbeddingKind::Note => self
                .conn
                .query_row(
                    "SELECT body, subject, kind FROM notes WHERE id = ?1",
                    params![row_id],
                    |row| {
                        Ok(EmbeddingRow {
                            text: row.get(0)?,
                            subject: row.get(1)?,
                            kind: row.get(2)?,
                            session_id: String::new(),
                            title: String::new(),
                            role: String::new(),
                            seq: 0,
                            created_at: String::new(),
                        })
                    },
                )
                .optional()
                .ok()
                .flatten(),
            // Memory is files, so there is no row to join back to: the caller holds the
            // `MemoryStore` and resolves the id itself.
            EmbeddingKind::Memory => None,
        }
    }
}

/// A candidate with its current hash computed once.
fn candidate(kind: EmbeddingKind, row_id: String, text: String) -> IndexCandidate {
    let text_sha256 = text_sha256(&text);
    IndexCandidate {
        kind,
        row_id,
        text,
        text_sha256,
    }
}

/// The text a note is embedded as: its subject, then its body.
///
/// The subject is included because it is the note's "what is this about" field and
/// `note_search` searches the body only — a query naming a path would otherwise
/// never reach a note filed under it.
pub(crate) fn embeddable_note(subject: &str, body: &str) -> String {
    if subject.trim().is_empty() {
        body.trim().to_string()
    } else {
        format!("{}\n\n{}", subject.trim(), body.trim())
    }
}

/// The text a memory entry is embedded as: subject, kind, then body.
///
/// `kind` is included because `gotcha` and `decision` are the words a user searches
/// by, and neither reliably appears in the body.
pub(crate) fn embeddable_memory(memory: &crate::Memory) -> String {
    let mut text = String::new();
    if !memory.subject.trim().is_empty() {
        text.push_str(memory.subject.trim());
        text.push('\n');
    }
    if !memory.kind.trim().is_empty() {
        text.push_str(&format!("[{}]\n", memory.kind.trim()));
    }
    text.push_str(memory.body.trim());
    text
}
