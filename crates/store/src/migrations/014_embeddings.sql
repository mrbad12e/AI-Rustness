-- Optional embedding index: one vector beside a row that FTS5 or a substring scan
-- already searches.
--
-- Nothing here replaces those. `messages_fts`, `notes_fts` and the memory scan are
-- the default and keep working with no provider configured; with no `[embedding]`
-- section in `.agents/config.toml` the tables below stay empty and no query path
-- reads them. This is the paraphrase layer BM25 cannot reach, and it is optional by
-- construction rather than by a feature flag.
--
-- Storage is a BLOB, not JSON text. A 1024-dimension float32 vector is 4 kB stored
-- this way and roughly 20 kB as a JSON array of decimal strings, and the text form
-- would be parsed again on every comparison. There is no vector extension in the
-- bundled SQLite (`sqlite-vec` is not in the offline registry either), so
-- similarity is a Rust-side cosine over rows joined against the existing tables: at
-- the size this database reaches — a few thousand messages — that beats opening a
-- table whose index has to be kept in step with a corpus that grows one row per
-- request.
--
-- Two columns carry the whole freshness story:
--   * `text_sha256` is the hash of the string that was embedded, so "does this
--     vector still describe the text?" is answerable without re-embedding. NULL is
--     an explicit marker written by a trigger when the text changes: stale, to be
--     re-embedded lazily. A *missing row* is a different state — never offered to
--     the indexer — and conflating the two is what makes a half-finished index look
--     like a complete one.
--   * `source`/`model` name the endpoint and model that produced the vector. Two
--     different embedding models produce vectors that are not comparable; the
--     dimensions may not even match. Storing them means a model change invalidates
--     the corpus instead of quietly mixing it.

CREATE TABLE embeddings (
    row_kind    TEXT NOT NULL CHECK (row_kind IN ('message', 'note', 'memory')),
    -- The id of the row in its own table: `messages.id` as text, `notes.id`, and
    -- the memory file stem. TEXT for all three so one table serves them.
    row_id      TEXT NOT NULL,
    text_sha256 TEXT,
    -- The embedding endpoint, as `<base_url>|<model>`. A model name alone is not
    -- enough: the same model served by two endpoints is not guaranteed to be the
    -- same weights.
    source      TEXT NOT NULL,
    dims        INTEGER NOT NULL CHECK (dims > 0),
    -- dims * 4 bytes, little-endian f32. Checked against `dims` on read, so a
    -- truncated blob is skipped rather than read as garbage numbers.
    vector      BLOB NOT NULL,
    created_at  TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    PRIMARY KEY (row_kind, row_id)
);

-- Covers both questions the reader asks: which vectors are stale (a scan ordered by
-- nothing) and "is this corpus all from one source" for `/doctor`.
CREATE INDEX idx_embeddings_source ON embeddings(row_kind, source);

-- A note's body changing must not leave its vector trusted. The trigger marks it
-- stale rather than deleting the row, so `/doctor` can report how much of the index
-- needs work instead of "this corpus was never indexed".
--
-- Only `body` is watched: `kind`, `subject` and `hits` do not reach the embedded
-- text, and `bump_note_hits` updates every matched note on every search — marking
-- those stale would invalidate vectors for notes nobody edited.
CREATE TRIGGER notes_embeddings_stale
AFTER UPDATE OF body ON notes
BEGIN
    UPDATE embeddings SET text_sha256 = NULL
     WHERE row_kind = 'note' AND row_id = new.id;
END;

CREATE TRIGGER notes_embeddings_delete
AFTER DELETE ON notes
BEGIN
    DELETE FROM embeddings WHERE row_kind = 'note' AND row_id = old.id;
END;

-- Messages are append-only, but a rewind deletes a range and deleting a session
-- cascades, so the vector has to go with the row it describes.
CREATE TRIGGER messages_embeddings_delete
AFTER DELETE ON messages
BEGIN
    DELETE FROM embeddings
     WHERE row_kind = 'message' AND row_id = CAST(old.id AS TEXT);
END;

CREATE TRIGGER messages_embeddings_stale
AFTER UPDATE OF content ON messages
BEGIN
    UPDATE embeddings SET text_sha256 = NULL
     WHERE row_kind = 'message' AND row_id = CAST(new.id AS TEXT);
END;
