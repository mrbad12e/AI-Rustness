-- A task remembers the provider and model its plan named.
--
-- The plan schema has carried `provider` and `model` since Slice B, and the validator
-- checked both against `Candidates`, but no column held them: the scheduler therefore
-- built every worker on the orchestrator's own endpoint, so a plan that chose a
-- cheaper model per task had that choice silently dropped before the first attempt.
-- `''` keeps the historical meaning of "the plan named none", which is what every
-- row written before this migration holds; a worker created for such a task keeps the
-- orchestrator's endpoint as before.
ALTER TABLE swarm_tasks ADD COLUMN provider TEXT NOT NULL DEFAULT '';
ALTER TABLE swarm_tasks ADD COLUMN model TEXT NOT NULL DEFAULT '';
