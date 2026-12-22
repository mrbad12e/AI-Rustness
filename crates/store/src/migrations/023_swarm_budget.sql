-- Durable request reservations for swarm runs.
--
-- Every decision, planning round and worker attempt reserves its request budget
-- before provider I/O. The reservation is created in the same transaction as the
-- pending decision or attempt row, so a crash cannot leave a request that was
-- started without a charge. `pending` rows count conservatively after a restart
-- and are settled exactly once to `settled`, `unknown` or `released`.

CREATE TABLE swarm_budget_reservations (
    run_id          TEXT NOT NULL REFERENCES swarm_runs(id) ON DELETE CASCADE,
    reservation_id  TEXT NOT NULL,
    kind            TEXT NOT NULL,
    reference       TEXT NOT NULL,
    requests        INTEGER NOT NULL DEFAULT 1,
    status          TEXT NOT NULL DEFAULT 'pending',
    created_at      TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    settled_at      TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (run_id, reservation_id)
);

CREATE INDEX idx_swarm_budget_reservations_lookup
    ON swarm_budget_reservations(run_id, kind, reference, status);
