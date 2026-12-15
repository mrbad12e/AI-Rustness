-- A task remembers the agent its plan named.
--
-- The plan schema has carried `agent` since Slice B, and the coordinator echoed it
-- in the `plan_accepted` event, but no column held it: the scheduler therefore
-- created every worker with an empty agent and the installed profile's rules could
-- never be applied. `''` keeps the historical meaning of "no agent named", which is
-- also what every row written before this migration holds.
ALTER TABLE swarm_tasks ADD COLUMN agent TEXT NOT NULL DEFAULT '';
