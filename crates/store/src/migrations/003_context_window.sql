-- Context window detected from the provider's /models metadata.
--
-- 0 means unknown; consumers fall back to a conservative default. Storing it on
-- the session keeps resume offline and stops the TUI gauge from changing when a
-- provider starts or stops reporting the value.

ALTER TABLE sessions ADD COLUMN context_window INTEGER NOT NULL DEFAULT 0;
