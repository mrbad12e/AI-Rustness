-- Indexes for listing sessions (`/sessions`, `--list`).
--
-- The old listing joined every message row and grouped, so it did work
-- proportional to the whole transcript history before applying its LIMIT. The
-- query now picks the newest sessions first and counts the messages of only
-- those rows, but each `EXISTS`/`COUNT(*)` still looks at that session's
-- messages. `(session_id, role)` makes both index-only instead of one table
-- lookup per message, and `(parent_id, updated_at DESC)` lets the "newest
-- sessions a human started" filter read the index rather than sorting every
-- session row.

CREATE INDEX IF NOT EXISTS idx_messages_session_role
    ON messages(session_id, role);

CREATE INDEX IF NOT EXISTS idx_sessions_parent_updated
    ON sessions(parent_id, updated_at DESC);
