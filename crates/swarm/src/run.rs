//! The run driver: the loop that turns [`crate::scheduler::decide`] into executed work.
//!
//! It contains no policy. Every transition is the scheduler's; every turn is
//! [`crate::worker::run_attempt`]'s. What is here is the order — decide, execute, mark
//! — and the two facts a restart needs: the ledger already says what was running, and
//! [`crate::recover`] is what makes it true again.
//!
//! Attempts run **one at a time** in this build. The decision layer already returns the
//! whole batch the plan allows, and the per-provider cap is what will bound the overlap
//! when the driver gains a concurrent executor; running them in plan order today keeps
//! the exclusive marker trivially true and the transcript readable. That is a
//! limitation of the driver, not of the scheduler or the schema.

use anyhow::{Context, Result};
use chat::ChatObserver;
use store::{AttemptStatus, Store, SwarmStatus, TaskStatus, WorkerStatus};

use crate::limits::Limits;
use crate::recover::recover;
use crate::scheduler::{RunOutcome, decide};
use crate::worker::run_attempt;

/// How a driven run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finished {
    pub outcome: RunOutcome,
    /// The ids of tasks that finished (completed, failed or cancelled), in
    /// execution order. A caller that renders one report per task uses this to
    /// match reports back to tasks, and to show which tasks never ran.
    pub task_ids: Vec<String>,
    /// One entry per task ID, including empty output or a failure reason.
    pub reports: Vec<String>,
    /// The synthesized final answer from the decision layer, when one was produced.
    /// Empty on the legacy path and for runs that did not reach synthesis.
    pub answer: String,
}

/// Drives a run to its end, starting with a recovery pass.
///
/// Returns `Err` for a run whose ledger is blocked — a ready task whose provider has no
/// slot that can ever free, for instance — rather than looping: a driver that spins is
/// indistinguishable from one that is working.
pub async fn drive(
    client: &reqwest::Client,
    store: &mut Store,
    run_id: &str,
    project_root: &str,
    limits: &Limits,
    observer: &mut dyn ChatObserver,
    cancel: &chat::CancelToken,
) -> Result<Finished> {
    let recovery = recover(store, run_id).context("recovering the run")?;
    store
        .append_event(
            run_id,
            "",
            "",
            "",
            "coordinator",
            "driver",
            "run_recovered",
            &serde_json::json!({ "summary": recovery.describe() }),
        )
        .context("recording the recovery")?;

    // A stable handle per planned task, built from the whole plan rather than from
    // what has run so far: "task 2/5" must be a position the user can count against,
    // so it cannot shift when an attempt retries or sleeps.
    let plan: Vec<(String, String)> = {
        let tasks = store.list_tasks(run_id)?;
        let total = tasks.len();
        tasks
            .into_iter()
            .enumerate()
            .map(|(index, task)| (task.id, task_label(index + 1, total, &task.title)))
            .collect()
    };

    let mut reports = Vec::new();
    let mut task_ids = Vec::new();
    // One pass per state change, and each pass either starts something or ends the
    // run. The bound makes a bug a failure instead of a hang.
    for _ in 0..10_000 {
        if cancel.is_cancelled() {
            cancel_run(store, run_id)?;
            return Ok(Finished {
                outcome: RunOutcome::Cancelled,
                reports,
                task_ids,
                answer: String::new(),
            });
        }
        let decision = decide(store, run_id, limits).context("deciding the next step")?;

        let had_starts = !decision.starts.is_empty();
        for start in decision.starts {
            task_ids.push(start.task.id.clone());
            // Bracket the attempt so the transcript says whose output this is. The
            // worker's own turn would otherwise stream into the orchestrator's view
            // unlabelled, which is what made a run unreadable at length.
            let label = label_for(&plan, &start.task.id, &start.task.title);
            begin_task(observer, &label);
            let outcome = run_attempt(
                client,
                store,
                run_id,
                project_root,
                &start.task,
                &start.worker.id,
                &start.attempt.id,
                None,
                None,
                limits,
                observer,
                cancel,
            )
            .await;
            // Closed before the `?`: an error must not leave the next entry stamped
            // with a task that has already stopped running.
            observer.attribution_end();
            let outcome =
                outcome.with_context(|| format!("running task {}", start.task.id))?;

            record_outcome(
                store,
                run_id,
                &start.task.id,
                &start.worker.id,
                outcome.status,
                &outcome.reason,
                &outcome.report,
            )?;
            reports.push(if outcome.report.is_empty() {
                outcome.reason
            } else {
                outcome.report
            });
        }

        let had_wakes = !decision.wakes.is_empty();
        for wake in decision.wakes {
            task_ids.push(wake.task.id.clone());
            // A wake is the same task continuing, so it keeps the same handle and
            // only says why it resumed.
            let label = format!(
                "{} (resuming: {})",
                label_for(&plan, &wake.task.id, &wake.task.title),
                wake.reason
            );
            begin_task(observer, &label);
            let outcome = run_attempt(
                client,
                store,
                run_id,
                project_root,
                &wake.task,
                &wake.worker.id,
                &wake.attempt.id,
                Some(&wake.reason),
                None,
                limits,
                observer,
                cancel,
            )
            .await;
            observer.attribution_end();
            let outcome =
                outcome.with_context(|| format!("resuming task {}", wake.task.id))?;

            record_outcome(
                store,
                run_id,
                &wake.task.id,
                &wake.worker.id,
                outcome.status,
                &outcome.reason,
                &outcome.report,
            )?;
            reports.push(if outcome.report.is_empty() {
                outcome.reason
            } else {
                outcome.report
            });
        }

        if let Some(outcome) = decision.finished {
            finish(store, run_id, outcome)?;
            return Ok(Finished {
                outcome,
                reports,
                task_ids,
                answer: String::new(),
            });
        }
        if !had_starts && !had_wakes {
            // Nothing ran and nothing is runnable. If a sleeper exists, the run waits
            // for its wake condition and this driver has nothing to do; otherwise the
            // ledger is blocked, which is an error rather than a spin.
            let sleeping = !store
                .attempts_with_status(run_id, AttemptStatus::Sleeping)?
                .is_empty();
            if sleeping {
                return Ok(Finished {
                    outcome: RunOutcome::Waiting,
                    reports,
                    task_ids,
                    answer: String::new(),
                });
            }
            let blocked: Vec<String> = decision
                .blocked
                .iter()
                .map(|(task, reason)| format!("{task}: {reason}"))
                .collect();
            anyhow::bail!(
                "run {run_id} is blocked: nothing started and nothing finished ({})",
                blocked.join("; ")
            );
        }
    }
    anyhow::bail!("run {run_id} did not settle within its scheduler budget")
}

/// How a task announces itself in the transcript: its position in the plan, then
/// the title. Truncated because a plan title can be a whole sentence, and a label
/// that wraps is worse than no label.
fn task_label(index: usize, total: usize, title: &str) -> String {
    const MAX_TITLE_CHARS: usize = 60;
    let title = title.trim();
    let mut short: String = title.chars().take(MAX_TITLE_CHARS).collect();
    if short.chars().count() < title.chars().count() {
        short.push('\u{2026}');
    }
    format!("task {index}/{total} \u{b7} {short}")
}

/// The label for `task_id`, or a title-only fallback for a task the plan snapshot
/// missed, which would mean the ledger changed under the loop.
fn label_for(plan: &[(String, String)], task_id: &str, title: &str) -> String {
    plan.iter()
        .find(|(id, _)| id == task_id)
        .map(|(_, label)| label.clone())
        .unwrap_or_else(|| format!("task \u{b7} {title}"))
}

/// Opens a labelled block: the transcript entry that says which task is running.
///
/// `info` is what a non-TUI front end reads; `attribution` is what makes every
/// following line in the TUI carry that task's name. Both are emitted so the two
/// front ends agree on the narrative instead of only one of them showing it.
fn begin_task(observer: &mut dyn ChatObserver, label: &str) {
    observer.info(label);
    observer.attribution(label);
}

/// Applies one attempt's outcome to its task and worker.
fn record_outcome(
    store: &mut Store,
    run_id: &str,
    task_id: &str,
    worker_id: &str,
    status: AttemptStatus,
    reason: &str,
    report: &str,
) -> Result<()> {
    let (task_status, event_type) = match status {
        AttemptStatus::Completed => (TaskStatus::Completed, "attempt_completed"),
        AttemptStatus::Cancelled => (TaskStatus::Cancelled, "attempt_cancelled"),
        AttemptStatus::Sleeping => (TaskStatus::Running, "attempt_sleeping"),
        AttemptStatus::Failed | AttemptStatus::Running => (TaskStatus::Failed, "attempt_failed"),
    };
    store
        .set_task_status(run_id, task_id, task_status)
        .with_context(|| format!("recording {task_id} as {}", task_status.as_str()))?;
    store.append_event(
        run_id,
        task_id,
        worker_id,
        "",
        "coordinator",
        "driver",
        event_type,
        &serde_json::json!({
            "reason": reason,
            "report": crate::coordinator::clip(report, 2_000),
        }),
    )?;

    // A worker may take another task for its role, so it goes idle; a role with no
    // further work is retired when the run finishes.
    if let Some(worker) = store.get_worker(worker_id)? {
        if worker.status == WorkerStatus::Running {
            store
                .set_worker_status(worker_id, WorkerStatus::Idle, "")
                .with_context(|| format!("releasing worker {worker_id}"))?;
        }
    }
    Ok(())
}

/// Cancels everything this run still holds, at a row boundary.
pub(crate) fn cancel_run(store: &mut Store, run_id: &str) -> Result<()> {
    for attempt in store.attempts_with_status(run_id, AttemptStatus::Running)? {
        store
            .finish_attempt(
                &attempt.id,
                AttemptStatus::Cancelled,
                "the run was cancelled",
                attempt.output_chars,
                &[],
            )
            .with_context(|| format!("cancelling attempt {}", attempt.id))?;
    }
    for attempt in store.attempts_with_status(run_id, AttemptStatus::Sleeping)? {
        store
            .finish_attempt(
                &attempt.id,
                AttemptStatus::Cancelled,
                "the run was cancelled while this attempt slept",
                attempt.output_chars,
                &[],
            )
            .with_context(|| format!("cancelling sleeping attempt {}", attempt.id))?;
    }
    for task in store.list_tasks(run_id)? {
        if !task.status.is_terminal() {
            store
                .set_task_status(run_id, &task.id, TaskStatus::Cancelled)
                .with_context(|| format!("cancelling task {}", task.id))?;
        }
    }
    for worker in store.list_workers(run_id)? {
        if !worker.status.is_terminal() {
            store
                .set_worker_status(&worker.id, WorkerStatus::Failed, "")
                .with_context(|| format!("retiring worker {}", worker.id))?;
        }
    }
    let run = store
        .get_run(run_id)?
        .ok_or_else(|| anyhow::anyhow!("run {run_id} does not exist"))?;
    if !run.status.is_terminal() {
        store
            .set_run_status(run_id, SwarmStatus::Cancelling)
            .context("moving the run to cancelling")?;
        store
            .set_run_status(run_id, SwarmStatus::Cancelled)
            .context("moving the run to cancelled")?;
    }
    store.append_event(
        run_id,
        "",
        "",
        "",
        "coordinator",
        "driver",
        "run_finished",
        &serde_json::json!({ "outcome": "cancelled" }),
    )?;
    Ok(())
}

/// Moves the run to its terminal status and records why.
fn finish(store: &mut Store, run_id: &str, outcome: RunOutcome) -> Result<()> {
    for worker in store.list_workers(run_id)? {
        if !worker.status.is_terminal() {
            store
                .set_worker_status(&worker.id, WorkerStatus::Done, "")
                .with_context(|| format!("retiring worker {}", worker.id))?;
        }
    }
    if let Some(run) = store.get_run(run_id)? {
        if !run.status.is_terminal() {
            store
                .set_run_status(
                    run_id,
                    match outcome {
                        RunOutcome::Completed => SwarmStatus::Completed,
                        RunOutcome::Failed | RunOutcome::Waiting => SwarmStatus::Failed,
                        RunOutcome::Cancelled => SwarmStatus::Cancelled,
                    },
                )
                .context("moving the run to its terminal status")?;
        }
    }
    store.append_event(
        run_id,
        "",
        "",
        "",
        "coordinator",
        "driver",
        "run_finished",
        &serde_json::json!({ "outcome": outcome.as_str() }),
    )?;
    Ok(())
}
