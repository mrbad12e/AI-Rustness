-- Directories the user approved for sandboxed commands in this session.
-- A JSON array of {"path": "...", "write": true|false}; empty means the sandbox
-- keeps its defaults (the launch directory and /tmp writable).
ALTER TABLE sessions ADD COLUMN sandbox_grants TEXT NOT NULL DEFAULT '[]';