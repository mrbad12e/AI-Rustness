-- Permission rules for tools run in this session, stored as a JSON array.
-- Consumers build a `permissions::Policy` from these rules and check every
-- tool action before it runs. An empty array means no policy is stored, which
-- keeps tool calls unrestricted (sessions created before this migration, and
-- sessions without an active agent, behave exactly as they did before).
-- A non-empty array is evaluated deny-by-default.

ALTER TABLE sessions ADD COLUMN permissions TEXT NOT NULL DEFAULT '[]';