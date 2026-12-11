-- Binary attachments for one message.
--
-- The bytes live in a content-addressed directory beside the database
-- (`<db dir>/assets/<sha256>`), never in this table: a 2 MB screenshot is ~2.7 MB
-- as base64, and a TEXT column would carry that into the WAL, every `.db` backup
-- and every `/export`. The row is the link, so `content` stays the caption the
-- transcript shows and the FTS index keeps indexing words.
--
-- `ON DELETE CASCADE` on the session is the whole lifecycle: deleting a session
-- stops protecting its images, and `Store::gc_assets` reclaims the files no row
-- names. There is deliberately no foreign key on `(session_id, seq)`: a rewind
-- deletes message rows, and a cascade there would drop the link for an image the
-- same turn may still reference.
CREATE TABLE message_assets (
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    seq        INTEGER NOT NULL,
    sha256     TEXT NOT NULL,
    mime       TEXT NOT NULL,
    name       TEXT NOT NULL DEFAULT '',
    bytes      INTEGER NOT NULL CHECK (bytes >= 0),
    PRIMARY KEY (session_id, seq, sha256)
);

-- The garbage collector's only query is "is this hash still referenced?", and
-- a rewind/deletion cascade looks rows up by session.
CREATE INDEX idx_message_assets_sha ON message_assets(sha256);
