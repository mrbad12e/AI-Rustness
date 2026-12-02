-- Initial schema for session history. Applied by store::migrate().
-- Keep this file immutable once shipped; add new numbered migrations instead.

CREATE TABLE sessions (
    id             TEXT PRIMARY KEY,
    title          TEXT NOT NULL DEFAULT '',
    provider       TEXT NOT NULL,
    base_url       TEXT NOT NULL,
    model          TEXT NOT NULL,
    cwd            TEXT NOT NULL,
    system_prompt  TEXT NOT NULL,
    -- JSON, e.g. {"thinking":false,"stream":false,"tool_choice":"auto"}
    options_json   TEXT NOT NULL DEFAULT '{}',
    created_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

CREATE INDEX idx_sessions_updated ON sessions(updated_at DESC);

CREATE TABLE messages (
    id                 INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id         TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    seq                INTEGER NOT NULL,
    role               TEXT NOT NULL CHECK (role IN ('system', 'user', 'assistant', 'tool')),
    content            TEXT,
    reasoning_content  TEXT,
    tool_calls_json    TEXT,
    tool_call_id       TEXT,
    tool_name          TEXT,
    is_error           INTEGER NOT NULL DEFAULT 0 CHECK (is_error IN (0, 1)),
    created_at         TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    UNIQUE (session_id, seq),
    CHECK ((role = 'tool') = (tool_call_id IS NOT NULL)),
    CHECK (role <> 'tool' OR tool_name IS NOT NULL),
    CHECK (tool_calls_json IS NULL OR json_valid(tool_calls_json))
);