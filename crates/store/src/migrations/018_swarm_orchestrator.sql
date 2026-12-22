-- A run names the session that speaks for it.
--
-- `owner_session_id` is the human's session: it is what a report is asked for
-- ("what did my run do?"). The orchestrator's session is a *different* row — it
-- carries the code-owned prompt and the agent's rules, and it is the session the
-- turn loop is looking at when it intercepts `spawn`. Without this column the
-- mapping from a running turn back to its run would have to travel through a tool
-- argument or a thread-local scope; a run that cannot be found from its own
-- session is a run whose mailbox tools cannot be scoped at all.
--
-- Pre-existing rows keep the empty default: nothing could have bound them, since
-- no coordinator existed when they were written.
ALTER TABLE swarm_runs ADD COLUMN orchestrator_session_id TEXT NOT NULL DEFAULT '';

CREATE INDEX idx_swarm_runs_orchestrator ON swarm_runs(orchestrator_session_id);
