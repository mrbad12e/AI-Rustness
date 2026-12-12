-- Administrative requests: what the model asked a human to do, and how it ended.
--
-- This is an audit trail, not an authorization record. Approving an admin request
-- grants nothing that is stored: no grant row is written, no rule is inserted, and
-- a resumed session starts with no administrative authority at all. The table
-- exists so a user can answer "why did the agent want apt to run?" a day later.
--
-- Nothing secret goes in here. The model supplies a package/service name and a
-- reason; credentials, terminal output and the user's own shell history never
-- reach this row, because the harness never sees them either.
--
-- `decision` is what the user chose (`reviewed`, `denied`, `cancelled`) and
-- `outcome` is what they then reported (`user_reported_completed`,
-- `user_reported_failed`, `denied`, `unavailable`). Both are plain strings so a
-- future outcome does not need a migration.
CREATE TABLE admin_requests (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id   TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    tool_call_id TEXT NOT NULL DEFAULT '',
    operation    TEXT NOT NULL,
    target       TEXT NOT NULL,
    reason       TEXT NOT NULL DEFAULT '',
    decision     TEXT NOT NULL,
    outcome      TEXT NOT NULL,
    created_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

-- `/admin` reads the newest rows and `/admin` with a session scope reads one
-- session's, so the index is on the ordering key the report uses.
CREATE INDEX idx_admin_requests_created ON admin_requests(created_at DESC);
CREATE INDEX idx_admin_requests_session ON admin_requests(session_id);
