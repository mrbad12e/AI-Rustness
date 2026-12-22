//! Restart recovery: what the ledger means when the process that wrote it is gone.
//!
//! A `running` attempt with no live process is **failed**, not retried. A retry can
//! repeat a non-idempotent write, and "without repeating non-idempotent effects
//! silently" is the property this slice is defined by — so an interrupted attempt is a
//! decision surfaced to the orchestrator, never a default.
//!
//! `queued` and `ready` rows are recomputed from the ledger, so a restart cannot leave
//! a phantom in-flight count. `sleeping` rows stay sleeping: a sleep is a row plus a
//! wake condition, and neither of those dies with a process.

use anyhow::{Context, Result};
use store::{AttemptStatus, Store, TaskStatus, WorkerStatus};

/// What a recovery pass changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recovery {
    /// Attempts that were interrupted, in the order they were found.
    pub interrupted: Vec<String>,
    /// Tasks that were running for those attempts and are now failed.
    pub failed_tasks: Vec<String>,
    /// Sleepers that were left alone.
    pub sleeping: usize,
}

impl Recovery {
    /// One line for the run's event log and for a caller that wants to report it.
    pub fn describe(&self) -> String {
        if self.interrupted.is_empty() {
            return format!(
                "recovered: no attempt was interrupted; {} sleeper(s) still waiting",
                self.sleeping
            );
        }
        format!(
            "recovered: {} attempt(s) interrupted before they finished ({}), {} task(s) \
             failed; {} sleeper(s) still waiting",
            self.interrupted.len(),
            self.interrupted.join(", "),
            self.failed_tasks.len(),
            self.sleeping
        )
    }
}

/// Brings a run's ledger back to a state the scheduler can drive.
///
/// Called on coordinator start, before the first pass. It is idempotent: a second pass
/// finds nothing running and changes nothing.
pub fn recover(store: &mut Store, run_id: &str) -> Result<Recovery> {
    let mut recovery = Recovery::default();
    let attempts = store
        .list_attempts(run_id)
        .context("listing attempts for recovery")?;

    for attempt in attempts {
        match attempt.status {
            AttemptStatus::Running => {
                store
                    .finish_attempt(
                        &attempt.id,
                        AttemptStatus::Failed,
                        "interrupted before this attempt finished; it was not retried, \
                         because a retry could repeat a write that already happened",
                        attempt.output_chars,
                        &[],
                    )
                    .with_context(|| format!("failing interrupted attempt {}", attempt.id))?;
                // The worker goes back to idle: it may take a *new* attempt, which is
                // the orchestrator's decision rather than a silent retry.
                if let Some(worker) = store.get_worker(&attempt.worker_id)? {
                    if worker.status == WorkerStatus::Running {
                        store
                            .set_worker_status(&worker.id, WorkerStatus::Idle, "")
                            .with_context(|| format!("releasing worker {}", worker.id))?;
                    }
                }
                if let Some(task) = store.get_task(run_id, &attempt.task_id)? {
                    if task.status == TaskStatus::Running {
                        store
                            .set_task_status(run_id, &task.id, TaskStatus::Failed)
                            .with_context(|| format!("failing task {}", task.id))?;
                        recovery.failed_tasks.push(task.id.clone());
                    }
                }
                recovery.interrupted.push(attempt.id.clone());
            }
            AttemptStatus::Sleeping => recovery.sleeping += 1,
            AttemptStatus::Completed | AttemptStatus::Failed | AttemptStatus::Cancelled => {}
        }
    }

    // Slots are a cache of a query, and the query just changed.
    store
        .recompute_provider_slots(run_id)
        .context("recomputing provider slots after recovery")?;

    if !recovery.interrupted.is_empty() {
        let payload = serde_json::json!({
            "attempts": recovery.interrupted,
            "tasks": recovery.failed_tasks,
            "reason": "the process that owned these attempts is gone",
        });
        store
            .append_event(
                run_id,
                "",
                "",
                "",
                "coordinator",
                "recover",
                "run_recovered",
                &payload,
            )
            .context("recording the recovery")?;
    }
    Ok(recovery)
}
