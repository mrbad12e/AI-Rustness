-- Swarm decision engine ledger: run revision, bounded evidence and decision rounds.
--
-- A decision-enabled run records every model decision (including rejected and
-- failed proposals) before its effect is applied. `revision` advances whenever a
-- decision action is applied, so a stale snapshot reply is rejected instead of
-- being applied twice. Evidence is kept separately from chat transcripts and can
-- be clipped; superseded evidence stays readable for audit.

ALTER TABLE swarm_runs ADD COLUMN revision INTEGER NOT NULL DEFAULT 0;

CREATE TABLE swarm_evidence (
    id            TEXT NOT NULL,
    run_id        TEXT NOT NULL REFERENCES swarm_runs(id) ON DELETE CASCADE,
    task_id       TEXT NOT NULL,
    attempt_id    TEXT NOT NULL,
    status        TEXT NOT NULL,
    content       TEXT NOT NULL,
    output_chars  INTEGER NOT NULL DEFAULT 0,
    clipped       INTEGER NOT NULL DEFAULT 0,
    accepted      INTEGER NOT NULL DEFAULT 0,
    superseded    INTEGER NOT NULL DEFAULT 0,
    created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    PRIMARY KEY (run_id, id)
);

CREATE INDEX idx_swarm_evidence_run_task ON swarm_evidence(run_id, task_id);

CREATE TABLE swarm_decisions (
    run_id        TEXT NOT NULL REFERENCES swarm_runs(id) ON DELETE CASCADE,
    round         INTEGER NOT NULL,
    trigger       TEXT NOT NULL,
    snapshot_id   TEXT NOT NULL,
    provider      TEXT NOT NULL,
    model         TEXT NOT NULL,
    status        TEXT NOT NULL DEFAULT 'pending',
    proposal_json TEXT NOT NULL DEFAULT '',
    parse_error   TEXT NOT NULL DEFAULT '',
    verdict       TEXT NOT NULL DEFAULT '',
    reason        TEXT NOT NULL DEFAULT '',
    applied_event TEXT NOT NULL DEFAULT '',
    usage_input   INTEGER NOT NULL DEFAULT 0,
    usage_output  INTEGER NOT NULL DEFAULT 0,
    created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    PRIMARY KEY (run_id, round)
);
