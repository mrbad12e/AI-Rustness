-- Swarm runtime ledger: runs, events, mailbox messages, and mailbox cursors.
--
-- Added in schema version 17. Tasks, workers, attempts, and workspaces tables
-- are deferred to a later slice; swarm_events and swarm_messages carry their
-- ids as plain TEXT with DEFAULT '' so the store API can reference them before
-- the owner tables exist.

CREATE TABLE swarm_runs (
    id                  TEXT PRIMARY KEY,
    owner_session_id    TEXT NOT NULL DEFAULT '',
    project_root        TEXT NOT NULL,
    status              TEXT NOT NULL,
    protocol_version    INTEGER NOT NULL,
    created_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

CREATE INDEX idx_swarm_runs_status_updated ON swarm_runs(status, updated_at);

CREATE TABLE swarm_events (
    id            TEXT PRIMARY KEY,
    run_id        TEXT NOT NULL REFERENCES swarm_runs(id) ON DELETE CASCADE,
    seq           INTEGER NOT NULL,
    task_id       TEXT NOT NULL DEFAULT '',
    worker_id     TEXT NOT NULL DEFAULT '',
    attempt_id    TEXT NOT NULL DEFAULT '',
    actor_kind    TEXT NOT NULL,
    actor_id      TEXT NOT NULL DEFAULT '',
    event_type    TEXT NOT NULL,
    payload_json  TEXT NOT NULL,
    created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    UNIQUE (run_id, seq)
);

CREATE INDEX idx_swarm_events_run_seq ON swarm_events(run_id, seq);

CREATE TABLE swarm_messages (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    message_id       TEXT NOT NULL,
    run_id           TEXT NOT NULL REFERENCES swarm_runs(id) ON DELETE CASCADE,
    task_id          TEXT NOT NULL DEFAULT '',
    worker_id        TEXT NOT NULL DEFAULT '',
    attempt_id       TEXT NOT NULL DEFAULT '',
    sender_kind      TEXT NOT NULL,
    sender_id        TEXT NOT NULL DEFAULT '',
    recipient_kind   TEXT NOT NULL,
    recipient_id     TEXT NOT NULL DEFAULT '',
    correlation_id   TEXT NOT NULL DEFAULT '',
    kind             TEXT NOT NULL,
    payload_json     TEXT NOT NULL,
    recipient_seq    INTEGER NOT NULL,
    delivery_state   TEXT NOT NULL DEFAULT 'pending',
    created_at       TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    UNIQUE (run_id, message_id),
    UNIQUE (run_id, recipient_kind, recipient_id, recipient_seq)
);

CREATE INDEX idx_swarm_messages_recipient_delivery
    ON swarm_messages(run_id, recipient_kind, recipient_id, delivery_state, recipient_seq);

CREATE TABLE swarm_mailbox_cursors (
    run_id      TEXT NOT NULL REFERENCES swarm_runs(id) ON DELETE CASCADE,
    recipient_kind TEXT NOT NULL,
    recipient_id  TEXT NOT NULL,
    cursor_seq    INTEGER NOT NULL DEFAULT 0,
    updated_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    PRIMARY KEY (run_id, recipient_kind, recipient_id)
);
