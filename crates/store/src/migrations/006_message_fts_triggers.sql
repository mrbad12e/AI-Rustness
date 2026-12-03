-- Keep the transcript full-text index in step with `messages`.
--
-- Triggers rather than calls inside `messages.rs`: appends happen in one place
-- today but a plain `INSERT`/`DELETE` anywhere (repair, rewind, cascade delete)
-- must not silently desynchronise the index. A trigger cannot be bypassed.
--
-- `messages_fts` is declared `content=''` with `contentless_delete=1`, so rows
-- are removed with a plain `DELETE ... WHERE rowid = ?`. The older contentless
-- form (`INSERT INTO fts(fts, rowid, content) VALUES ('delete', ...)`) is
-- rejected by such a table: "'delete' may not be used with a
-- contentless_delete=1 table". That is why the delete triggers below do not
-- need to carry the original text.
--
-- Only rows with text are indexed: a `tool_calls`-only assistant message has
-- nothing to search. System rows are excluded on purpose even though the `seq = 0`
-- prompt does have text: that boilerplate is identical in every session, so
-- indexing it only ever adds noise to a search for words like "tools" or "bash".

CREATE TRIGGER messages_ai AFTER INSERT ON messages
WHEN new.role <> 'system' AND new.content IS NOT NULL AND new.content <> ''
BEGIN
    INSERT INTO messages_fts(rowid, content) VALUES (new.id, new.content);
END;

-- Rewinding deletes rows by range and a session delete cascades, so this has to
-- cope with rows that were never indexed (the WHEN guard above).
CREATE TRIGGER messages_ad AFTER DELETE ON messages
WHEN old.role <> 'system' AND old.content IS NOT NULL AND old.content <> ''
BEGIN
    DELETE FROM messages_fts WHERE rowid = old.id;
END;

CREATE TRIGGER messages_au BEFORE UPDATE OF content ON messages
WHEN old.role <> 'system' AND old.content IS NOT NULL AND old.content <> ''
BEGIN
    DELETE FROM messages_fts WHERE rowid = old.id;
END;

CREATE TRIGGER messages_au_insert AFTER UPDATE OF content ON messages
WHEN new.role <> 'system' AND new.content IS NOT NULL AND new.content <> ''
BEGIN
    INSERT INTO messages_fts(rowid, content) VALUES (new.id, new.content);
END;