//! The one scheduler: every task and worker transition happens here.
//!
//! `spawn` (the orchestrator's tool) and a run's start-up path both reach
//! [`store::Store::ensure_worker`]; neither assigns a task or changes a status. That
//! is the property that keeps a model's tool call from becoming a second scheduler, and
//! it is why this module is the only writer of `swarm_tasks`/`swarm_workers`/
//! `swarm_attempts`.
//!
//! One pass is a pure decision over the ledger ([`decide`]) followed by execution:
//!
//! 1. recompute `in_flight` per provider (from attempts, never from the slot column);
//! 2. advance tasks whose dependencies are satisfied to `ready`;
//! 3. start `ready` tasks in plan order, subject to the exclusive marker and the
//!    per-provider cap;
//! 4. handle completions and wake sleepers;
//! 5. finish the run when nothing is running, nothing can start and nothing sleeps.
//!
//! Steps 1–3 and 5 are synchronous and need no provider, which is why they are
//! testable offline. Only starting a turn needs `chat`, and that is [`crate::worker`].

use anyhow::{Context, Result};
use store::{AttemptStatus, Store, SwarmAttempt, SwarmTask, SwarmWorker, TaskStatus, WorkerStatus};

use crate::limits::Limits;

/// A task the scheduler will start on this pass.
#[derive(Debug, Clone)]
pub struct Start {
    pub task: SwarmTask,
    pub worker: SwarmWorker,
    pub attempt: SwarmAttempt,
}

/// A sleeping attempt whose wake condition is now met.
#[derive(Debug, Clone)]
pub struct Wake {
    pub attempt: SwarmAttempt,
    pub worker: SwarmWorker,
    pub task: SwarmTask,
    /// What the resumed turn is told: the completed dependency's result, or the
    /// mailbox arrival. A wake with no reason would resume a worker with no idea why.
    pub reason: String,
}

/// What one pass decided. Executing `starts` and `wakes` is the caller's job.
#[derive(Debug, Clone, Default)]
pub struct Decision {
    pub starts: Vec<Start>,
    pub wakes: Vec<Wake>,
    /// Workers the run now needs a session for; the host materialises them.
    pub unbound: Vec<SwarmWorker>,
    /// Why a ready task did not start, for the transcript/log. Recorded once each.
    pub blocked: Vec<(String, String)>,
    /// `Some(outcome)` when the run has nothing left to do.
    pub finished: Option<RunOutcome>,
}

/// How a run ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunOutcome {
    Completed,
    Failed,
    /// Nothing ran this pass and a sleeper is still waiting for its wake condition.
    /// The drive loop must not report success: a sleeping run is not done.
    Waiting,
    /// The run was cancelled before a worker could start or while it was running.
    /// This is a distinct outcome from `Failed` so a report can tell a user
    /// "you stopped it" from "a worker errored".
    Cancelled,
}

impl RunOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Waiting => "waiting",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Runs one scheduler pass and returns what to do next.
///
/// The pass mutates the ledger for everything it *can* decide alone (task readiness,
/// worker queueing, attempt rows, events) and returns the parts that need a provider
/// or a decision from outside (starting a turn, binding a session).
pub fn decide(store: &mut Store, run_id: &str, limits: &Limits) -> Result<Decision> {
    let mut decision = Decision::default();

    // 1. The slot table is a cache of a query. Recompute it before reading it.
    store
        .recompute_provider_slots(run_id)
        .context("recomputing provider slots")?;

    // The run's own provider is the default for a worker that the plan did not name:
    // the orchestrator's endpoint is known good, and reading it here keeps the
    // decision synchronous and testable (no host, no network).
    let run = store
        .get_run(run_id)?
        .ok_or_else(|| anyhow::anyhow!("run {run_id} does not exist"))?;
    let (default_provider, default_model) = store
        .load_session_row(&run.orchestrator_session_id)
        .map(|session| (session.provider, session.model))
        .unwrap_or_default();

    let workers = store.list_workers(run_id)?;
    let events = store.list_events(run_id, 0, 10_000)?;
    let mut notified: std::collections::HashSet<(String, String)> = events
        .iter()
        .filter(|event| event.event_type == "task_blocked")
        .map(|event| {
            (
                event.task_id.clone(),
                event
                    .payload_json
                    .get("holder")
                    .and_then(|value| value.as_str())
                    .unwrap_or_default()
                    .to_string(),
            )
        })
        .collect();
    let mut queued_notified: std::collections::HashSet<String> = events
        .iter()
        .filter(|event| event.event_type == "worker_queued")
        .map(|event| event.worker_id.clone())
        .collect();

    // 2. A task is ready once every dependency is complete. A failed dependency makes
    // it a failure too: waiting for something that will never finish is a hang with
    // an event attached. Loop until no more changes, so a failed dependency cancels
    // its dependents in the same pass (a three-task chain fails together).
    let mut changed = true;
    while changed {
        changed = false;
        let tasks = store.list_tasks(run_id)?;
        let by_id: std::collections::HashMap<String, SwarmTask> = tasks
            .iter()
            .map(|task| (task.id.clone(), task.clone()))
            .collect();
        for task in &tasks {
            if task.status != TaskStatus::Pending {
                continue;
            }
            let mut ready = true;
            for dependency in &task.depends_on {
                match by_id.get(dependency).map(|task| task.status) {
                    Some(TaskStatus::Completed) => {}
                    Some(TaskStatus::Failed | TaskStatus::Cancelled) => {
                        store
                            .set_task_status(run_id, &task.id, TaskStatus::Cancelled)
                            .with_context(|| format!("cancelling task {}", task.id))?;
                        event(
                            store,
                            run_id,
                            &task.id,
                            "",
                            "system",
                            "scheduler",
                            "task_cancelled",
                            serde_json::json!({
                                "reason": format!("dependency {dependency} did not complete")
                            }),
                        )?;
                        changed = true;
                        ready = false;
                        break;
                    }
                    // Still pending or running: this task cannot start yet.
                    _ => {
                        ready = false;
                        break;
                    }
                }
            }
            if ready {
                store
                    .set_task_status(run_id, &task.id, TaskStatus::Ready)
                    .with_context(|| format!("marking task {} ready", task.id))?;
                event(
                    store,
                    run_id,
                    &task.id,
                    "",
                    "system",
                    "scheduler",
                    "task_ready",
                    serde_json::json!({}),
                )?;
                changed = true;
            }
        }
    }

    // Re-read: the loop above changed statuses.
    let tasks = store.list_tasks(run_id)?;
    let running_attempts: Vec<SwarmAttempt> = store
        .list_attempts(run_id)?
        .into_iter()
        .filter(|attempt| attempt.status == AttemptStatus::Running)
        .collect();
    // Attempts already running when this pass began. They are the exclusive holder
    // and the provider load for admission decisions made earlier in this pass; tasks
    // started later in this pass are added to the same trackers so one pass never
    // books two tasks on one worker or past a provider's cap.
    let mut any_running_task: Option<String> = running_attempts.first().map(|a| a.task_id.clone());
    let mut running_exclusive: Option<String> = running_attempts
        .iter()
        .find(|attempt| {
            store
                .get_task(run_id, &attempt.task_id)
                .ok()
                .flatten()
                .is_some_and(|task| task.exclusive)
        })
        .map(|attempt| attempt.task_id.clone());
    // Providers of tasks started earlier in this pass, counted toward the cap.
    // provider_in_flight queries live attempts, so tasks already started this
    // pass are already reflected there; this tracks wakes decided this pass,
    // whose attempt rows are still sleeping until finish_attempt runs below.
    let mut woken_providers: Vec<String> = Vec::new();
    // Workers this pass already started a task for: one role, one worker, one
    // simultaneous task.
    let mut started_worker_ids: Vec<String> = Vec::new();

    // 3. Start ready tasks in plan order.
    for task in tasks.iter().filter(|task| task.status == TaskStatus::Ready) {
        let role = role_of(task);
        let (agent, provider, model) =
            worker_preference(task, &workers, &default_provider, &default_model);
        if provider.is_empty() {
            decision.blocked.push((
                task.id.clone(),
                "no provider resolves for this role".to_string(),
            ));
            continue;
        }
        let worker = match workers
            .iter()
            .find(|worker| worker.role == role && !worker.status.is_terminal())
        {
            Some(worker) => worker.clone(),
            None => {
                let created = store
                    .ensure_worker(run_id, &role, &agent, &provider, &model)
                    .with_context(|| format!("ensuring a worker for role {role}"))?;
                event(
                    store,
                    run_id,
                    &task.id,
                    &created.id,
                    "coordinator",
                    "scheduler",
                    "worker_created",
                    serde_json::json!({ "role": role, "provider": created.provider }),
                )?;
                created
            }
        };

        // A worker with no session yet is still startable: the attempt materialises
        // the session through the host (`worker::run_attempt`), because credentials and
        // prompts are the host's business and this decision is offline. It is reported
        // so a caller can see what it is about to create.
        if worker.session_id.is_empty() && !decision.unbound.iter().any(|w| w.id == worker.id) {
            decision.unbound.push(worker.clone());
        }

        // The exclusive marker, both directions. An exclusive task waits for
        // anything running; a non-exclusive task waits only for an exclusive
        // holder. Tasks started earlier in this pass count too.
        let holder = if task.exclusive {
            running_exclusive.clone().or(any_running_task.clone())
        } else {
            running_exclusive.clone()
        };
        if let Some(holder) = holder {
            if notified.insert((task.id.clone(), holder.clone())) {
                event(
                    store,
                    run_id,
                    &task.id,
                    &worker.id,
                    "coordinator",
                    "scheduler",
                    "task_blocked",
                    serde_json::json!({
                        "holder": holder,
                        "exclusive": task.exclusive,
                        "reason": "the exclusive marker is held",
                    }),
                )?;
            }
            decision.blocked.push((task.id.clone(), holder));
            continue;
        }

        // One role has one worker: this pass must not start two tasks on it. A
        // task just started for this role keeps its worker busy for the rest of
        // the pass.
        if started_worker_ids.contains(&worker.id) {
            decision.blocked.push((
                task.id.clone(),
                format!("worker {} already started a task this pass", worker.id),
            ));
            continue;
        }

        // The provider cap: a worker that cannot start is visibly queued, naming the
        // provider, because a hidden queue is indistinguishable from a hang. Tasks
        // started earlier in this pass are reflected in provider_in_flight because
        // their attempt rows were already written; only wakes decided this pass need
        // a separate tracker.
        let in_flight = store
            .provider_in_flight(run_id, &worker.provider)
            .unwrap_or_default();
        let woken_for_provider = woken_providers
            .iter()
            .filter(|provider| provider == &&worker.provider)
            .count() as i64;
        if in_flight + woken_for_provider >= limits.max_concurrent_per_provider as i64 {
            if worker.status == WorkerStatus::Idle {
                store
                    .set_worker_status(&worker.id, WorkerStatus::Queued, &worker.provider)
                    .with_context(|| format!("queueing worker {}", worker.id))?;
            }
            if queued_notified.insert(worker.id.clone()) {
                event(
                    store,
                    run_id,
                    &task.id,
                    &worker.id,
                    "coordinator",
                    "scheduler",
                    "worker_queued",
                    serde_json::json!({
                        "provider": worker.provider,
                        "in_flight": in_flight,
                        "cap": limits.max_concurrent_per_provider,
                    }),
                )?;
            }
            decision.blocked.push((
                task.id.clone(),
                format!("provider {} is at its cap", worker.provider),
            ));
            continue;
        }

        // A queued worker that now has a slot becomes idle before it runs.
        let worker = if worker.status == WorkerStatus::Queued {
            store
                .set_worker_status(&worker.id, WorkerStatus::Idle, "")
                .with_context(|| format!("unqueueing worker {}", worker.id))?
        } else {
            worker
        };

        store
            .set_task_status(run_id, &task.id, TaskStatus::Running)
            .with_context(|| format!("starting task {}", task.id))?;
        store.assign_task(run_id, &task.id, &worker.id)?;
        let worker = store
            .set_worker_status(&worker.id, WorkerStatus::Running, "")
            .with_context(|| format!("marking worker {} running", worker.id))?;
        let attempt = store
            .start_attempt(run_id, &task.id, &worker.id, &worker.session_id, &[])
            .with_context(|| format!("starting an attempt for {}", task.id))?;
        event(
            store,
            run_id,
            &task.id,
            &worker.id,
            "coordinator",
            "scheduler",
            "attempt_started",
            serde_json::json!({ "attempt_id": attempt.id, "session_id": worker.session_id }),
        )?;
        if task.exclusive {
            running_exclusive = Some(task.id.clone());
        }
        any_running_task = Some(task.id.clone());
        started_worker_ids.push(worker.id.clone());
        decision.starts.push(Start {
            task: task.clone(),
            worker,
            attempt,
        });
    }

    // 4. Wake sleepers whose condition is met. A failed dependency wakes the worker
    // *with the failure*: "wait for it" must not mean "wait forever".
    for attempt in store.attempts_with_status(run_id, AttemptStatus::Sleeping)? {
        let Some(worker) = store.get_worker(&attempt.worker_id)? else {
            continue;
        };
        let Some(task) = store.get_task(run_id, &attempt.task_id)? else {
            continue;
        };
        let mut reason: Option<String> = None;
        for condition in &attempt.wake_on {
            if condition == "mailbox" {
                let role = role_of(&task);
                if let Ok(messages) =
                    store.list_messages(run_id, "worker", &role, worker.last_cursor, 1)
                {
                    if let Some(message) = messages.first() {
                        reason = Some(format!(
                            "the mailbox has a message for worker:{role} (seq {}): {}",
                            message.recipient_seq,
                            message
                                .payload_json
                                .get("body")
                                .and_then(|value| value.as_str())
                                .unwrap_or_default()
                        ));
                        break;
                    }
                }
                continue;
            }
            if let Some(dependency) = store.get_task(run_id, condition)? {
                match dependency.status {
                    TaskStatus::Completed => {
                        reason = Some(format!(
                            "dependency {condition} ({}) completed",
                            dependency.title
                        ));
                        break;
                    }
                    TaskStatus::Failed | TaskStatus::Cancelled => {
                        reason = Some(format!(
                            "dependency {condition} ({}) did not complete: it is {}",
                            dependency.title,
                            dependency.status.as_str()
                        ));
                        break;
                    }
                    _ => {}
                }
            }
        }
        let Some(reason) = reason else { continue };

        // The worker sleeps as a row; waking it is two legal edges, not a process.
        // A waking attempt counts toward its provider's cap, same as a fresh start.
        let provider_in_flight = store
            .provider_in_flight(run_id, &worker.provider)
            .unwrap_or_default();
        let woken_for_provider = woken_providers
            .iter()
            .filter(|provider| provider == &&worker.provider)
            .count() as i64;
        if provider_in_flight + woken_for_provider >= limits.max_concurrent_per_provider as i64 {
            // Cannot wake yet: leave it sleeping and record why so a reader does not
            // confuse a paused run with a hung one.
            decision.blocked.push((
                task.id.clone(),
                format!("provider {} is at its cap", worker.provider),
            ));
            continue;
        }

        if worker.status == WorkerStatus::Sleeping {
            store
                .set_worker_status(&worker.id, WorkerStatus::Idle, "")
                .context("waking a sleeping worker")?;
        }
        let worker = store
            .set_worker_status(&worker.id, WorkerStatus::Running, "")
            .context("resuming a woken worker")?;
        let attempt = store
            .finish_attempt(
                &attempt.id,
                AttemptStatus::Running,
                "",
                attempt.output_chars,
                &[],
            )
            .context("resuming a sleeping attempt")?;
        event(
            store,
            run_id,
            &task.id,
            &worker.id,
            "coordinator",
            "scheduler",
            "attempt_woken",
            serde_json::json!({ "attempt_id": attempt.id, "reason": reason }),
        )?;
        let provider = worker.provider.clone();
        decision.wakes.push(Wake {
            attempt,
            worker,
            task,
            reason,
        });
        woken_providers.push(provider);
    }

    // 5. The run finishes when nothing is running, nothing can start and nothing
    // sleeps. A failed task makes the run failed; anything else is completion.
    let tasks = store.list_tasks(run_id)?;
    let attempts = store.list_attempts(run_id)?;
    let running = attempts
        .iter()
        .any(|attempt| attempt.status == AttemptStatus::Running);
    let sleeping = attempts
        .iter()
        .any(|attempt| attempt.status == AttemptStatus::Sleeping);
    let startable = !decision.starts.is_empty() || !decision.wakes.is_empty();
    let unfinished = tasks.iter().any(|task| !task.status.is_terminal());
    if !running && !sleeping && !startable && !unfinished {
        decision.finished = Some(
            if tasks.iter().any(|task| task.status == TaskStatus::Failed) {
                RunOutcome::Failed
            } else {
                RunOutcome::Completed
            },
        );
    }

    Ok(decision)
}

/// The role a task runs under: its own label, or `worker` when it named none.
fn role_of(task: &SwarmTask) -> String {
    if task.role.trim().is_empty() {
        "worker".to_string()
    } else {
        task.role.clone()
    }
}

/// Which agent/provider/model a role's worker should use.
///
/// A live worker already on the role keeps the endpoint it was created with — that is
/// what makes its session reusable. A new one starts on the run's own provider,
/// because a role has one worker and the orchestrator's endpoint is the one the run
/// has already proved works.
fn worker_preference(
    task: &SwarmTask,
    workers: &[SwarmWorker],
    default_provider: &str,
    default_model: &str,
) -> (String, String, String) {
    if let Some(worker) = workers
        .iter()
        .find(|worker| worker.role == role_of(task) && !worker.status.is_terminal())
    {
        return (
            worker.agent.clone(),
            worker.provider.clone(),
            worker.model.clone(),
        );
    }
    // A new worker takes the endpoint the plan chose for this task when it named one,
    // so the planner's per-task model decision survives into the attempt. A task that
    // named no provider keeps the orchestrator's endpoint, which the run has already
    // proved works. The model alone is not enough (the validator refuses a model
    // without a provider), so the fallback stays paired.
    let (provider, model) = if task.provider.trim().is_empty() {
        (default_provider.to_string(), default_model.to_string())
    } else {
        let model = if task.model.trim().is_empty() {
            default_model.to_string()
        } else {
            task.model.clone()
        };
        (task.provider.clone(), model)
    };
    (
        // The plan's agent decides the worker's policy, so it has to survive into
        // the row the attempt reads (`worker.agent`).
        task.agent.clone(),
        provider,
        model,
    )
}

#[allow(clippy::too_many_arguments)]
fn event(
    store: &mut Store,
    run_id: &str,
    task_id: &str,
    worker_id: &str,
    actor_kind: &str,
    actor_id: &str,
    event_type: &str,
    payload: serde_json::Value,
) -> Result<()> {
    store
        .append_event(
            run_id, task_id, worker_id, "", actor_kind, actor_id, event_type, &payload,
        )
        .with_context(|| format!("recording {event_type} for run {run_id}"))?;
    Ok(())
}
