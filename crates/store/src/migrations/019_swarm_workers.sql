-- Slice C: workers, tasks, attempts and the per-provider in-flight cap.
--
-- Four tables, no rewrites: migrations are append-only. `swarm_workers`,
-- `swarm_tasks` and `swarm_attempts` are the durable objects the scheduler moves;
-- `swarm_provider_slots` exists so a queued worker can be reasoned about without a
-- scan. Every slot count is *recomputed* from `swarm_attempts` on open, because a
-- counter that outlives a crash is a counter that lies.
--
-- `swarm_workers.session_id` names a real `sessions` row. It is empty only between
-- `spawn` (the orchestrator asking for a role) and the scheduler materialising the
-- session, which is why it is `NOT NULL DEFAULT ''` rather than a foreign key: the
-- scheduler, not the tool, owns session creation.

CREATE TABLE swarm_workers (
    id                 TEXT PRIMARY KEY,
    run_id             TEXT NOT NULL REFERENCES swarm_runs(id) ON DELETE CASCADE,
    role               TEXT NOT NULL,
    agent              TEXT NOT NULL DEFAULT '',
    provider           TEXT NOT NULL,
    model              TEXT NOT NULL DEFAULT '',
    session_id         TEXT NOT NULL DEFAULT '',
    status             TEXT NOT NULL,
    queued_for         TEXT NOT NULL DEFAULT '',
    last_cursor        INTEGER NOT NULL DEFAULT 0,
    created_at         TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at         TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

CREATE INDEX idx_swarm_workers_run_role ON swarm_workers(run_id, role);

CREATE TABLE swarm_tasks (
    id                 TEXT NOT NULL,
    run_id             TEXT NOT NULL REFERENCES swarm_runs(id) ON DELETE CASCADE,
    plan_index         INTEGER NOT NULL,
    title              TEXT NOT NULL,
    brief              TEXT NOT NULL,
    acceptance_json    TEXT NOT NULL DEFAULT '[]',
    role               TEXT NOT NULL DEFAULT '',
    capability         TEXT NOT NULL,
    write_scopes_json  TEXT NOT NULL DEFAULT '[]',
    depends_on_json    TEXT NOT NULL DEFAULT '[]',
    exclusive          INTEGER NOT NULL DEFAULT 0,
    status             TEXT NOT NULL,
    worker_id          TEXT NOT NULL DEFAULT '',
    created_at         TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at         TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    PRIMARY KEY (run_id, id)
);

CREATE TABLE swarm_attempts (
    id                 TEXT PRIMARY KEY,
    run_id             TEXT NOT NULL REFERENCES swarm_runs(id) ON DELETE CASCADE,
    task_id            TEXT NOT NULL,
    worker_id          TEXT NOT NULL,
    session_id         TEXT NOT NULL DEFAULT '',
    status             TEXT NOT NULL,
    wake_on_json       TEXT NOT NULL DEFAULT '[]',
    reason             TEXT NOT NULL DEFAULT '',
    output_chars       INTEGER NOT NULL DEFAULT 0,
    started_at         TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    ended_at           TEXT NOT NULL DEFAULT '',
    FOREIGN KEY (run_id, task_id) REFERENCES swarm_tasks(run_id, id) ON DELETE CASCADE
);

CREATE INDEX idx_swarm_attempts_run_status ON swarm_attempts(run_id, status);
CREATE INDEX idx_swarm_attempts_task ON swarm_attempts(run_id, task_id);

CREATE TABLE swarm_provider_slots (
    run_id             TEXT NOT NULL REFERENCES swarm_runs(id) ON DELETE CASCADE,
    provider           TEXT NOT NULL,
    in_flight          INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (run_id, provider)
);
