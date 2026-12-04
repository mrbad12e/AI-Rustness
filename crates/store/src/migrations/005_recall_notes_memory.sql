-- Cross-session knowledge: searchable transcript recall, uncurated notes, and
-- curated memory. Applied by store::migrate(); keep this file immutable.
--
-- All three are FTS5-backed. `rusqlite` is compiled with `bundled`, whose
-- SQLite ships FTS5, so this needs no extension loading and no vector store;
-- `store::tests::fts5_is_available_in_the_bundled_sqlite` pins that assumption.
--
-- The three differ only in curation level, which is why they share one shape:
--   * recall reads the existing `messages` table (episodic, never written here);
--   * `notes` is append-only and uncurated (memory's inbox);
--   * `memory` is curated and injected into the prompt.

-- 1. Full-text index over the transcript. `content=''` makes this a "contentless
--    delete" table: it stores no copy of the text (the `messages` table already
--    has it) but still needs the original column values on delete, unlike a plain
--    contentless table. Rebuilding is a plain INSERT ... SELECT.
CREATE VIRTUAL TABLE messages_fts USING fts5(
    content,
    content='',
    contentless_delete=1,
    tokenize='unicode61 remove_diacritics 2'
);

-- 2. Uncurated notes. `kind` is a free-form label ('fact', 'todo', 'gotcha', …)
--    so new kinds need no migration. `session_id` is nullable and deliberately
--    NOT a foreign key: notes must outlive the session that produced them.
CREATE TABLE notes (
    id          TEXT PRIMARY KEY,
    session_id  TEXT,
    kind        TEXT NOT NULL DEFAULT 'fact',
    body        TEXT NOT NULL,
    -- Paths or symbols the note is about, so staleness can be re-checked.
    subject     TEXT NOT NULL DEFAULT '',
    created_at  TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    last_used   TEXT,
    hits        INTEGER NOT NULL DEFAULT 0,
    -- Set when a later note or memory supersedes this one. Superseded notes are
    -- hidden from search but kept, so a wrong promotion stays auditable.
    superseded_by TEXT
);

CREATE INDEX idx_notes_created ON notes(created_at DESC);
CREATE INDEX idx_notes_session ON notes(session_id);
CREATE INDEX idx_notes_subject ON notes(subject);

CREATE VIRTUAL TABLE notes_fts USING fts5(
    body,
    content='notes',
    content_rowid='rowid',
    tokenize='unicode61 remove_diacritics 2'
);

CREATE TRIGGER notes_ai AFTER INSERT ON notes BEGIN
    INSERT INTO notes_fts(rowid, body) VALUES (new.rowid, new.body);
END;

CREATE TRIGGER notes_ad AFTER DELETE ON notes BEGIN
    INSERT INTO notes_fts(notes_fts, rowid, body) VALUES ('delete', old.rowid, old.body);
END;

CREATE TRIGGER notes_au AFTER UPDATE ON notes BEGIN
    INSERT INTO notes_fts(notes_fts, rowid, body) VALUES ('delete', old.rowid, old.body);
    INSERT INTO notes_fts(rowid, body) VALUES (new.rowid, new.body);
END;

-- 3. Curated memory. Small: this is injected into the system prompt, so every
--    row costs context in every session. `scope` separates knowledge that is
--    true anywhere from knowledge tied to one project directory.
CREATE TABLE memory (
    id          TEXT PRIMARY KEY,
    scope       TEXT NOT NULL DEFAULT 'global' CHECK (scope IN ('global', 'project')),
    -- Normalized project directory for scope = 'project'; empty for 'global'.
    project     TEXT NOT NULL DEFAULT '',
    kind        TEXT NOT NULL DEFAULT 'fact',
    body        TEXT NOT NULL,
    subject     TEXT NOT NULL DEFAULT '',
    -- Where it came from, for auditing a bad memory back to its session/note.
    source_note TEXT,
    session_id  TEXT,
    created_at  TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at  TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    last_used   TEXT,
    hits        INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX idx_memory_scope ON memory(scope, project);

CREATE VIRTUAL TABLE memory_fts USING fts5(
    body,
    content='memory',
    content_rowid='rowid',
    tokenize='unicode61 remove_diacritics 2'
);

CREATE TRIGGER memory_ai AFTER INSERT ON memory BEGIN
    INSERT INTO memory_fts(rowid, body) VALUES (new.rowid, new.body);
END;

CREATE TRIGGER memory_ad AFTER DELETE ON memory BEGIN
    INSERT INTO memory_fts(memory_fts, rowid, body) VALUES ('delete', old.rowid, old.body);
END;

CREATE TRIGGER memory_au AFTER UPDATE ON memory BEGIN
    INSERT INTO memory_fts(memory_fts, rowid, body) VALUES ('delete', old.rowid, old.body);
    INSERT INTO memory_fts(rowid, body) VALUES (new.rowid, new.body);
END;

-- Backfill the transcript index for databases that already hold sessions.
-- `messages_fts` is contentless with no external content, so this is the only
-- way its rows ever appear.
INSERT INTO messages_fts(rowid, content)
SELECT id, coalesce(content, '') FROM messages WHERE content IS NOT NULL AND content <> '';