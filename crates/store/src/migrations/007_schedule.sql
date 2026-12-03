-- Scheduled jobs. Applied by store::migrate().
--
-- `schedule` is a trigger, not a kind of memory: its job is to decide *when* a
-- task runs, never *what* is durable. Keeping it in its own tables means a
-- misconfigured job cannot corrupt memory.
--
-- The safety property lives in the schema where possible: `mode` has no default,
-- so a job must state whether it may touch the working tree. `propose` is the
-- only mode a scheduled run is allowed to use without an explicit rule set, and
-- the runner refuses to combine `mode = 'apply'` with an empty permission set
-- (an empty set means "unrestricted" everywhere else in this harness, which is
-- exactly wrong for an unattended 3am run).

CREATE TABLE schedules (
    id             TEXT PRIMARY KEY,
    name           TEXT NOT NULL,
    -- The task handed to the model. Kept as prose: a job is a prompt, not a script.
    task           TEXT NOT NULL,
    -- 'dream' is built in; 'task' is a free-form prompt.
    kind           TEXT NOT NULL DEFAULT 'task' CHECK (kind IN ('task', 'dream')),
    -- 'propose' may only write a proposal; 'apply' may change the working tree.
    mode           TEXT NOT NULL CHECK (mode IN ('propose', 'apply')),
    -- Working directory the job runs in; empty means "the harness launch dir".
    cwd            TEXT NOT NULL DEFAULT '',
    -- Fixed interval in minutes. A cron expression was deliberately not used: the
    -- timezone/DST edge cases need a library and are not worth it for a local tool.
    every_minutes  INTEGER NOT NULL CHECK (every_minutes >= 1),
    enabled        INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    -- Permission rules copied verbatim at creation, so a job cannot silently
    -- acquire rules by being edited later.
    rules_json     TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(rules_json)),
    last_run_at    TEXT,
    next_run_at    TEXT NOT NULL,
    created_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

CREATE INDEX idx_schedules_next ON schedules(enabled, next_run_at);

-- One row per run. Proposals live here rather than in the working tree, so an
-- unattended run can never leave a surprise edit behind.
CREATE TABLE schedule_runs (
    id           TEXT PRIMARY KEY,
    schedule_id  TEXT NOT NULL REFERENCES schedules(id) ON DELETE CASCADE,
    started_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    finished_at  TEXT,
    -- 'running', 'ok', 'failed', 'proposed'
    status       TEXT NOT NULL DEFAULT 'running'
                 CHECK (status IN ('running', 'ok', 'failed', 'proposed')),
    -- Model output, or the proposal body in propose mode.
    summary      TEXT NOT NULL DEFAULT '',
    error        TEXT NOT NULL DEFAULT '',
    -- Commands the run wanted to execute but did not. Empty in apply mode, where
    -- the work is done rather than described.
    proposal     TEXT NOT NULL DEFAULT '',
    session_id   TEXT
);

CREATE INDEX idx_runs_schedule ON schedule_runs(schedule_id, started_at DESC);
CREATE INDEX idx_runs_status ON schedule_runs(status);