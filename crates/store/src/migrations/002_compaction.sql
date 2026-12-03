-- Compaction state for long sessions.
--
-- `context_summary` replaces every message with `seq <= compacted_until` when a
-- session is resumed, so `/compact` stays effective across runs instead of
-- reloading the raw history it already summarized.

ALTER TABLE sessions ADD COLUMN context_summary TEXT NOT NULL DEFAULT '';
ALTER TABLE sessions ADD COLUMN compacted_until INTEGER NOT NULL DEFAULT -1;
