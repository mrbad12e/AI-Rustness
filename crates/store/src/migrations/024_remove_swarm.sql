-- Remove Swarm-only persisted state while preserving append-only migration history.
DROP TABLE IF EXISTS swarm_budget_reservations;
DROP TABLE IF EXISTS swarm_decisions;
DROP TABLE IF EXISTS swarm_evidence;
DROP TABLE IF EXISTS swarm_provider_slots;
DROP TABLE IF EXISTS swarm_attempts;
DROP TABLE IF EXISTS swarm_tasks;
DROP TABLE IF EXISTS swarm_workers;
DROP TABLE IF EXISTS swarm_mailbox_cursors;
DROP TABLE IF EXISTS swarm_messages;
DROP TABLE IF EXISTS swarm_events;
DROP TABLE IF EXISTS swarm_runs;
