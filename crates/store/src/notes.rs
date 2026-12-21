//! Uncurated, append-only notes: the inbox that curated memory is promoted from.
//!
//! A note is cheap to write and is never injected into the prompt. The point of
//! having it at all is to keep the *write* path free (the model can jot a fact
//! mid-task without a curation decision) while keeping the *read* path clean (only
//! reviewed, deduplicated memory reaches the context). Free-form memory writes
//! without this staging layer are the classic way an agent poisons itself: one
//! wrong turn becomes permanent context in every later session.
//!
//! Notes are also the only place a "dreaming" pass can work: it reads notes plus
//! transcripts and promotes a few of them, so the curation decision is made once,
//! offline, with the whole corpus in view. See [`crate::dream`].

use anyhow::{Context, Result};
use rusqlite::{OptionalExtension, params};

use crate::connection::Store;

/// One stored note.
#[derive(Debug, Clone, PartialEq)]
pub struct Note {
    pub id: String,
    /// The delegation run the note belongs to, or `None` when it was written
    /// outside a turn. The value is the *root* session id: a child's note carries
    /// the leader's id, so the whole delegation tree shares one tag and
    /// `note_search` scope `run` can return a sibling's findings. It is not a
    /// foreign key, so a note outlives the session (or run) that produced it.
    pub session_id: Option<String>,
    pub kind: String,
    pub body: String,
    pub subject: String,
    pub created_at: String,
    pub hits: i64,
    /// Set when a later note supersedes this one. Superseded notes are hidden from
    /// search but kept: a wrong promotion must stay auditable.
    pub superseded_by: Option<String>,
}

/// A note plus the rank it matched at.
#[derive(Debug, Clone, PartialEq)]
pub struct NoteHit {
    pub note: Note,
    pub score: f64,
}

/// Bounded so a runaway loop of `note_add` calls cannot fill the store.
pub const NOTE_MAX_CHARS: usize = 4_000;

impl Store {
    /// Record a note. `kind` is a free-form label so new kinds need no migration.
    pub fn add_note(
        &self,
        session_id: Option<&str>,
        kind: &str,
        body: &str,
        subject: &str,
    ) -> Result<Note> {
        let body = body.trim();
        if body.is_empty() {
            anyhow::bail!("note body must not be empty");
        }
        if body.chars().count() > NOTE_MAX_CHARS {
            anyhow::bail!(
                "note body is {} chars; the limit is {} — store the durable fact, not a transcript",
                body.chars().count(),
                NOTE_MAX_CHARS
            );
        }
        let kind = if kind.trim().is_empty() {
            "fact"
        } else {
            kind.trim()
        };
        let id = uuid::Uuid::now_v7().to_string();
        self.conn
            .execute(
                "INSERT INTO notes (id, session_id, kind, body, subject)
				 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, session_id, kind, body, subject.trim()],
            )
            .context("inserting note")?;
        self.get_note(&id)?
            .ok_or_else(|| anyhow::anyhow!("note vanished after insert"))
    }

    pub fn get_note(&self, id: &str) -> Result<Option<Note>> {
        let note = self
            .conn
            .query_row(
                "SELECT id, session_id, kind, body, subject, created_at, hits, superseded_by
				 FROM notes WHERE id = ?1",
                params![id],
                row_to_note,
            )
            .optional()?;
        Ok(note)
    }

    /// Search note bodies. Superseded notes are excluded: they were replaced on
    /// purpose.
    pub fn search_notes(&self, query: &str, limit: usize) -> Result<Vec<NoteHit>> {
        self.search_notes_scoped(query, limit, None)
    }

    /// Like [`Store::search_notes`], but with an optional delegation-run filter.
    ///
    /// A delegation tags every note with the *root* session id, so the leader and
    /// all of its sub-agents share one "run" and can read each other's findings.
    /// When `run` is `Some`, only notes tagged with that id plus untagged notes
    /// are returned. Untagged notes are included because they predate the tag (or
    /// were written by a caller with no run context); hiding them from `run`
    /// would make a scope that is meant to be a superset of the old behaviour
    /// silently lose knowledge the user can still see with `all`.
    pub fn search_notes_scoped(
        &self,
        query: &str,
        limit: usize,
        run: Option<&str>,
    ) -> Result<Vec<NoteHit>> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let limit = limit.clamp(1, 50) as i64;
        let Some(expression) = crate::recall::to_fts_expression(query) else {
            return Ok(Vec::new());
        };
        let mut stmt = self.conn.prepare(
            "SELECT n.id, n.session_id, n.kind, n.body, n.subject, n.created_at, n.hits,
			        n.superseded_by, bm25(notes_fts) AS score
			 FROM notes_fts
			 JOIN notes n ON n.rowid = notes_fts.rowid
			 WHERE notes_fts MATCH ?1 AND n.superseded_by IS NULL
			   AND (?3 IS NULL OR n.session_id IS NULL OR n.session_id = ?3)
			 ORDER BY score, n.created_at DESC
			 LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![expression, limit, run], |row| {
            Ok(NoteHit {
                note: row_to_note(row)?,
                score: row.get(8)?,
            })
        })?;
        let mut hits = Vec::new();
        for row in rows {
            hits.push(row?);
        }
        Ok(hits)
    }

    /// The newest live notes for one run: its own notes plus untagged ones,
    /// ordered `created_at DESC`, superseded notes excluded. `limit` is clamped
    /// to 1..=50. No FTS — `created_at DESC` only.
    pub fn notes_in_run(&self, run: &str, limit: usize) -> Result<Vec<NoteHit>> {
        let limit = limit.clamp(1, 50) as i64;
        let mut stmt = self.conn.prepare(
            "SELECT id, session_id, kind, body, subject, created_at, hits, superseded_by
			 FROM notes
			 WHERE superseded_by IS NULL
			   AND (session_id IS NULL OR session_id = ?1)
			 ORDER BY created_at DESC
			 LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![run, limit], row_to_note)?;
        let mut hits = Vec::new();
        for row in rows {
            let note = row?;
            hits.push(NoteHit { note, score: 0.0 });
        }
        Ok(hits)
    }

    /// The newest live notes, for a human to review or for a promotion pass.
    pub fn list_notes(&self, limit: usize) -> Result<Vec<Note>> {
        let limit = limit.clamp(1, 500) as i64;
        let mut stmt = self.conn.prepare(
            "SELECT id, session_id, kind, body, subject, created_at, hits, superseded_by
			 FROM notes WHERE superseded_by IS NULL
			 ORDER BY created_at DESC, id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit], row_to_note)?;
        let mut notes = Vec::new();
        for row in rows {
            notes.push(row?);
        }
        Ok(notes)
    }

    /// Live notes old enough to be considered, oldest first.
    ///
    /// A promotion pass uses this so a note written seconds ago is not curated
    /// before the session that wrote it has finished; a note is evidence, and
    /// evidence needs to settle.
    pub fn list_promotable_notes(&self, older_than_iso: &str, limit: usize) -> Result<Vec<Note>> {
        let limit = limit.clamp(1, 200) as i64;
        let mut stmt = self.conn.prepare(
            "SELECT id, session_id, kind, body, subject, created_at, hits, superseded_by
			 FROM notes
			 WHERE superseded_by IS NULL AND created_at <= ?1
			 ORDER BY created_at ASC, id ASC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![older_than_iso, limit], row_to_note)?;
        let mut notes = Vec::new();
        for row in rows {
            notes.push(row?);
        }
        Ok(notes)
    }

    pub fn count_notes(&self) -> Result<i64> {
        let count = self.conn.query_row(
            "SELECT count(*) FROM notes WHERE superseded_by IS NULL",
            [],
            |row| row.get(0),
        )?;
        Ok(count)
    }

    /// Mark a note as replaced by a memory entry or a newer note.
    ///
    /// This is a soft delete on purpose: the note stays readable so a bad promotion
    /// can be traced, matching how `/skill remove` refuses to delete silently.
    pub fn supersede_note(&self, id: &str, superseded_by: &str) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE notes SET superseded_by = ?2 WHERE id = ?1",
            params![id, superseded_by],
        )?;
        if changed == 0 {
            anyhow::bail!("no note with id {id}");
        }
        Ok(())
    }

    /// Record that a note was actually used (shown to the model), so an unused one
    /// can later be retired on evidence rather than guesswork.
    pub fn bump_note_hits(&self, ids: &[String]) -> Result<()> {
        for id in ids {
            // Timestamped by SQLite rather than Rust so it matches the column
            // default exactly; this crate has no clock dependency.
            self.conn.execute(
                "UPDATE notes
				 SET hits = hits + 1, last_used = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
				 WHERE id = ?1",
                params![id],
            )?;
        }
        Ok(())
    }
}

fn row_to_note(row: &rusqlite::Row<'_>) -> rusqlite::Result<Note> {
    Ok(Note {
        id: row.get(0)?,
        session_id: row.get(1)?,
        kind: row.get(2)?,
        body: row.get(3)?,
        subject: row.get(4)?,
        created_at: row.get(5)?,
        hits: row.get(6)?,
        superseded_by: row.get(7)?,
    })
}
