-- Sub-agent runs. A child session records the session that spawned it and the
-- agent persona it was delegated to, so `--list` can point from a sub-agent's
-- transcript back at the conversation it was asked from, and so pruning can
-- tell the two apart.
--
-- No foreign key: a parent's deletion must not cascade away the child's work
-- (the child is a transcript a human may still want to read), and `parent_id`
-- is only a pointer for display. `''` means "not a sub-agent".
ALTER TABLE sessions ADD COLUMN parent_id TEXT NOT NULL DEFAULT '';
ALTER TABLE sessions ADD COLUMN agent TEXT NOT NULL DEFAULT '';

CREATE INDEX idx_sessions_parent ON sessions(parent_id);