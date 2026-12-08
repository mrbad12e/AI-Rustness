-- Provider-reported token usage, one row per *request*.
--
-- Deliberately not a column on `messages`: one turn is one or more requests
-- (every tool round is another request), and a request has no message row of
-- its own — the assistant message it produces may carry several tool calls, and
-- a cancelled turn produces a request with no reply at all. Storing it per
-- message would either lose the counts or attach them to a row that does not
-- describe the request.
--
-- `input`/`output` are the provider's own numbers (`prompt_tokens` /
-- `completion_tokens`, `input_tokens` / `output_tokens` on the Responses API).
-- `total_tokens` is not stored: providers disagree about whether it counts
-- reasoning tokens, and summing the two parts keeps `/cost` self-consistent.
--
-- `session_id` cascades with the session, so deleting a session removes its
-- cost record too — unlike a child session's transcript, a bill for a
-- conversation nobody kept is just noise. `request_kind` distinguishes an
-- ordinary chat turn from the one-shot work (`compact`, `dream`, `memorize`,
-- `schedule`) so a cost report can attribute the input-only requests that are
-- easy to forget.
CREATE TABLE usage_events (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id   TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    -- What the request was for. Kept as a plain string so a future kind does
    -- not need a migration; the code owns the vocabulary.
    request_kind TEXT NOT NULL DEFAULT 'chat',
    model        TEXT NOT NULL DEFAULT '',
    input        INTEGER NOT NULL DEFAULT 0 CHECK (input >= 0),
    output       INTEGER NOT NULL DEFAULT 0 CHECK (output >= 0),
    created_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

-- Both readers are "the totals for this session" and "the totals here", so the
-- index is on the grouping key with the summed columns available from it.
CREATE INDEX idx_usage_events_session ON usage_events(session_id);