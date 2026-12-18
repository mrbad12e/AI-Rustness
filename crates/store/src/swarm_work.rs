//! Slice C's durable work: workers, tasks and attempts, plus the per-provider
//! in-flight cap.
//!
//! The statuses are typed for the same reason [`crate::SwarmStatus`] is: the run is a
//! state machine, and a state the code cannot name is one the scheduler would have to
//! guess about. The columns stay `TEXT` with no `CHECK`, because every writer takes the
//! enum and rebuilding a cascading table for a constraint the API already holds is the
//! worse trade.
//!
//! Two facts shape the API:
//!
//! - **A worker is a session plus a row.** [`Store::ensure_worker`] creates the row and
//!   [`Store::set_worker_session`] binds the session the scheduler materialised, which
//!   is why a row may be `queued` with an empty `session_id` — that is the window
//!   between `spawn` and the scheduler's next pass.
//! - **The slot count is recomputed, never trusted.** `swarm_provider_slots` exists so a
//!   queued worker can be reasoned about without a scan; [`Store::recompute_provider_slots`]
//!   rewrites it from `swarm_attempts` on every scheduler pass, so a crash cannot leave
//!   a phantom in-flight count behind.

use anyhow::{ensure, Context, Result};
use rusqlite::{params, OptionalExtension, TransactionBehavior};

use crate::connection::Store;

/// A worker's lifecycle, as `docs/swarm-slice-c.md` §4 draws it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerStatus {
    /// Waiting for a provider slot; `queued_for` names the provider.
    Queued,
    /// Alive with no task bound.
    Idle,
    /// Running one attempt.
    Running,
    /// Finished an attempt and waiting for a wake condition. A row, never a process.
    Sleeping,
    Done,
    Failed,
}

impl WorkerStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Idle => "idle",
            Self::Running => "running",
            Self::Sleeping => "sleeping",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Failed)
    }

    /// The transitions §4 permits. `idle -> queued` is the provider queue: a worker
    /// that cannot start because its account is at the cap is visibly queued, naming
    /// the provider, rather than looking idle while nothing happens.
    pub fn can_transition_to(self, next: Self) -> bool {
        match self {
            Self::Queued => matches!(next, Self::Idle | Self::Failed),
            Self::Idle => matches!(
                next,
                Self::Queued | Self::Running | Self::Done | Self::Failed
            ),
            Self::Running => matches!(
                next,
                Self::Sleeping | Self::Idle | Self::Done | Self::Failed
            ),
            Self::Sleeping => matches!(next, Self::Idle | Self::Failed),
            Self::Done | Self::Failed => false,
        }
    }
}

impl std::str::FromStr for WorkerStatus {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        Ok(match value {
            "queued" => Self::Queued,
            "idle" => Self::Idle,
            "running" => Self::Running,
            "sleeping" => Self::Sleeping,
            "done" => Self::Done,
            "failed" => Self::Failed,
            other => anyhow::bail!("unknown swarm worker status {other:?}"),
        })
    }
}

impl std::fmt::Display for WorkerStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A task's lifecycle. `ready` exists so "the plan allows it" and "the runtime started
/// it" stay different facts: a task blocked on the exclusive marker is visibly ready.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    Pending,
    Ready,
    Running,
    /// A worker attempt completed and waits for the decision layer before its
    /// result is accepted and dependents are released.
    AwaitingReview,
    Completed,
    Failed,
    Cancelled,
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Ready => "ready",
            Self::Running => "running",
            Self::AwaitingReview => "awaiting_review",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    pub fn can_transition_to(self, next: Self) -> bool {
        match self {
            Self::Pending => matches!(next, Self::Ready | Self::Cancelled),
            Self::Ready => matches!(next, Self::Running | Self::Cancelled),
            Self::Running => matches!(
                next,
                Self::AwaitingReview | Self::Completed | Self::Failed | Self::Cancelled
            ),
            Self::AwaitingReview => {
                matches!(next, Self::Completed | Self::Ready | Self::Failed | Self::Cancelled)
            }
            Self::Failed => matches!(next, Self::Ready | Self::Cancelled),
            Self::Completed | Self::Cancelled => false,
        }
    }
}

impl std::str::FromStr for TaskStatus {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        Ok(match value {
            "pending" => Self::Pending,
            "ready" => Self::Ready,
            "running" => Self::Running,
            "awaiting_review" => Self::AwaitingReview,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            other => anyhow::bail!("unknown swarm task status {other:?}"),
        })
    }
}

impl std::fmt::Display for TaskStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One attempt's lifecycle. `sleeping` is a finished turn waiting on a wake condition;
/// the same row returns to `running` when the scheduler wakes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptStatus {
    Running,
    Sleeping,
    Completed,
    Failed,
    Cancelled,
}

impl AttemptStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Sleeping => "sleeping",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    pub fn can_transition_to(self, next: Self) -> bool {
        match self {
            // A completed turn that is woken is the same attempt row: the session is
            // resumed from stored history, so "a second attempt" would lose which
            // worker context produced the result.
            Self::Running => matches!(
                next,
                Self::Sleeping | Self::Completed | Self::Failed | Self::Cancelled
            ),
            Self::Sleeping => matches!(
                next,
                Self::Running | Self::Failed | Self::Cancelled
            ),
            Self::Completed | Self::Failed | Self::Cancelled => false,
        }
    }
}

impl std::str::FromStr for AttemptStatus {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        Ok(match value {
            "running" => Self::Running,
            "sleeping" => Self::Sleeping,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            other => anyhow::bail!("unknown swarm attempt status {other:?}"),
        })
    }
}

impl std::fmt::Display for AttemptStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One persisted worker: a role's session, reused across that role's tasks.
#[derive(Debug, Clone)]
pub struct SwarmWorker {
    pub id: String,
    pub run_id: String,
    pub role: String,
    pub agent: String,
    pub provider: String,
    pub model: String,
    /// The durable session, empty until the scheduler creates it.
    pub session_id: String,
    pub status: WorkerStatus,
    /// The provider a `queued` worker is waiting for.
    pub queued_for: String,
    pub last_cursor: i64,
    pub created_at: String,
    pub updated_at: String,
}

/// One persisted task, assigned to a run-local id (`t1`, `t2`, …).
#[derive(Debug, Clone)]
pub struct SwarmTask {
    pub id: String,
    pub run_id: String,
    pub plan_index: usize,
    pub title: String,
    pub brief: String,
    pub acceptance: Vec<String>,
    pub role: String,
    /// The installed agent the plan named, or empty. The worker's policy comes from
    /// this profile, so losing it at the task level would silently fall back to the
    /// bare capability rules.
    pub agent: String,
    /// The saved provider the plan named for this task, or empty when it named none.
    /// The scheduler prefers it when it creates the role's worker, so a plan's choice
    /// of endpoint survives into the attempt.
    pub provider: String,
    /// The model the plan named for this task, or empty. Meaningful only beside
    /// `provider`; the validator refuses a model with no provider.
    pub model: String,
    /// The `capability_profile` spelling.
    pub capability: String,
    pub write_scopes: Vec<String>,
    pub depends_on: Vec<String>,
    pub exclusive: bool,
    pub status: TaskStatus,
    pub worker_id: String,
    pub created_at: String,
    pub updated_at: String,
}

/// One persisted attempt: one turn of one task in one worker's session.
#[derive(Debug, Clone)]
pub struct SwarmAttempt {
    pub id: String,
    pub run_id: String,
    pub task_id: String,
    pub worker_id: String,
    pub session_id: String,
    pub status: AttemptStatus,
    /// Task ids, or `mailbox`, naming what wakes this attempt.
    pub wake_on: Vec<String>,
    pub reason: String,
    pub output_chars: i64,
    pub started_at: String,
    pub ended_at: String,
}

/// What [`Store::create_task`] needs, so a call site cannot forget a column.
pub struct NewSwarmTask<'a> {
    pub run_id: &'a str,
    pub id: &'a str,
    pub plan_index: usize,
    pub title: &'a str,
    pub brief: &'a str,
    pub acceptance: &'a [String],
    pub role: &'a str,
    /// Empty when the plan named no agent.
    pub agent: &'a str,
    /// Empty when the plan named no provider.
    pub provider: &'a str,
    /// Empty when the plan named no model.
    pub model: &'a str,
    pub capability: &'a str,
    pub write_scopes: &'a [String],
    pub depends_on: &'a [String],
    pub exclusive: bool,
}

fn worker_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SwarmWorker> {
    Ok(SwarmWorker {
        id: row.get(0)?,
        run_id: row.get(1)?,
        role: row.get(2)?,
        agent: row.get(3)?,
        provider: row.get(4)?,
        model: row.get(5)?,
        session_id: row.get(6)?,
        status: row
            .get::<_, String>(7)?
            .parse::<WorkerStatus>()
            .map_err(into_rusqlite)?,
        queued_for: row.get(8)?,
        last_cursor: row.get(9)?,
        created_at: row.get(10)?,
        updated_at: row.get(11)?,
    })
}

fn task_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SwarmTask> {
    fn ids(value: String) -> Vec<String> {
        serde_json::from_str(&value).unwrap_or_default()
    }
    Ok(SwarmTask {
        id: row.get(0)?,
        run_id: row.get(1)?,
        plan_index: row.get::<_, i64>(2)? as usize,
        title: row.get(3)?,
        brief: row.get(4)?,
        acceptance: ids(row.get(5)?),
        role: row.get(6)?,
        agent: row.get(7)?,
        capability: row.get(8)?,
        write_scopes: ids(row.get(9)?),
        depends_on: ids(row.get(10)?),
        exclusive: row.get::<_, i64>(11)? != 0,
        status: row
            .get::<_, String>(12)?
            .parse::<TaskStatus>()
            .map_err(into_rusqlite)?,
        worker_id: row.get(13)?,
        created_at: row.get(14)?,
        updated_at: row.get(15)?,
        provider: row.get(16)?,
        model: row.get(17)?,
    })
}

fn attempt_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SwarmAttempt> {
    Ok(SwarmAttempt {
        id: row.get(0)?,
        run_id: row.get(1)?,
        task_id: row.get(2)?,
        worker_id: row.get(3)?,
        session_id: row.get(4)?,
        status: row
            .get::<_, String>(5)?
            .parse::<AttemptStatus>()
            .map_err(into_rusqlite)?,
        wake_on: serde_json::from_str(&row.get::<_, String>(6)?).unwrap_or_default(),
        reason: row.get(7)?,
        output_chars: row.get(8)?,
        started_at: row.get(9)?,
        ended_at: row.get(10)?,
    })
}

/// Wraps an `anyhow::Error` so a row mapper can return it as a `rusqlite::Error`.
#[derive(Debug)]
struct AnyhowError(anyhow::Error);

impl std::fmt::Display for AnyhowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for AnyhowError {}

fn into_rusqlite(error: anyhow::Error) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        0,
        rusqlite::types::Type::Text,
        Box::new(AnyhowError(error)),
    )
}

const WORKER_COLUMNS: &str =
    "id, run_id, role, agent, provider, model, session_id, status, queued_for, \
     last_cursor, created_at, updated_at";

const TASK_COLUMNS: &str = "id, run_id, plan_index, title, brief, acceptance_json, role, \
     agent, capability, write_scopes_json, depends_on_json, exclusive, status, worker_id, \
     created_at, updated_at, provider, model";

const ATTEMPT_COLUMNS: &str = "id, run_id, task_id, worker_id, session_id, status, \
     wake_on_json, reason, output_chars, started_at, ended_at";

impl Store {
    /// The worker for `role` in this run, creating a `queued` row when none exists.
    ///
    /// This is the one entry point `spawn` and the scheduler share, and it is why a
    /// model's tool call cannot become a second scheduler: it may ask for a role, not
    /// assign a task or change a status. The row is created with no `session_id` —
    /// the scheduler materialises the session on its next pass, because credentials
    /// and prompts are the host's business, not a tool's.
    pub fn ensure_worker(
        &mut self,
        run_id: &str,
        role: &str,
        agent: &str,
        provider: &str,
        model: &str,
    ) -> Result<SwarmWorker> {
        ensure!(!role.trim().is_empty(), "a worker needs a role name");
        ensure!(
            !provider.trim().is_empty(),
            "a worker needs a provider: its slot and its requests are the provider's"
        );
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("starting ensure_worker transaction")?;

        let existing: Option<String> = tx
            .query_row(
                "SELECT id FROM swarm_workers
                 WHERE run_id = ?1 AND role = ?2
                 ORDER BY created_at, id
                 LIMIT 1",
                params![run_id, role],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(id) = existing {
            tx.commit()?;
            return self
                .get_worker(&id)?
                .ok_or_else(|| anyhow::anyhow!("worker {id} disappeared after lookup"));
        }

        let id = uuid::Uuid::now_v7().to_string();
        tx.execute(
            "INSERT INTO swarm_workers
             (id, run_id, role, agent, provider, model, status, queued_for)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'queued', ?5)",
            params![id, run_id, role, agent, provider, model],
        )
        .with_context(|| format!("creating worker {role} for run {run_id}"))?;
        tx.commit()?;
        self.get_worker(&id)?
            .ok_or_else(|| anyhow::anyhow!("worker {id} disappeared after insert"))
    }

    pub fn get_worker(&self, worker_id: &str) -> Result<Option<SwarmWorker>> {
        self.conn
            .query_row(
                &format!("SELECT {WORKER_COLUMNS} FROM swarm_workers WHERE id = ?1"),
                params![worker_id],
                worker_from_row,
            )
            .optional()
            .map_err(Into::into)
    }

    /// The run's workers, oldest first.
    pub fn list_workers(&self, run_id: &str) -> Result<Vec<SwarmWorker>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {WORKER_COLUMNS} FROM swarm_workers
             WHERE run_id = ?1 ORDER BY created_at, id"
        ))?;
        let rows = stmt.query_map(params![run_id], worker_from_row)?;
        let mut workers = Vec::new();
        for row in rows {
            workers.push(row.context("reading swarm worker")?);
        }
        Ok(workers)
    }

    /// The newest live worker for a role, or `None`.
    pub fn worker_for_role(&self, run_id: &str, role: &str) -> Result<Option<SwarmWorker>> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {WORKER_COLUMNS} FROM swarm_workers
                     WHERE run_id = ?1 AND role = ?2 AND status NOT IN ('done', 'failed')
                     ORDER BY created_at, id LIMIT 1"
                ),
                params![run_id, role],
                worker_from_row,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Binds the session the scheduler materialised. Only a `queued` worker can be
    /// bound, and binding it is what moves it to `idle`.
    pub fn set_worker_session(&mut self, worker_id: &str, session_id: &str) -> Result<()> {
        ensure!(!session_id.trim().is_empty(), "a worker session id is empty");
        let changed = self
            .conn
            .execute(
                "UPDATE swarm_workers
                 SET session_id = ?2, status = 'idle', queued_for = '',
                     updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                 WHERE id = ?1 AND session_id = ''",
                params![worker_id, session_id],
            )
            .context("binding a worker session")?;
        ensure!(changed == 1, "worker {worker_id} already holds a session");
        Ok(())
    }

    /// Moves a worker, refusing an edge §4 does not draw.
    ///
    /// `queued_for` is written with the status rather than as a separate call: a
    /// `queued` row whose provider is empty is a queue with no name, which is the
    /// hidden queue this slice exists to prevent.
    pub fn set_worker_status(
        &mut self,
        worker_id: &str,
        next: WorkerStatus,
        queued_for: &str,
    ) -> Result<SwarmWorker> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("starting set_worker_status transaction")?;
        let stored: String = tx
            .query_row(
                "SELECT status FROM swarm_workers WHERE id = ?1",
                params![worker_id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("worker {worker_id} does not exist"))?;
        let current = stored
            .parse::<WorkerStatus>()
            .with_context(|| format!("worker {worker_id} carries an unreadable status"))?;
        ensure!(
            current.can_transition_to(next),
            "worker {worker_id} cannot move from {current} to {next}"
        );
        tx.execute(
            "UPDATE swarm_workers
             SET status = ?2, queued_for = ?3,
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE id = ?1",
            params![worker_id, next.as_str(), queued_for],
        )?;
        tx.commit()?;
        self.get_worker(worker_id)?
            .ok_or_else(|| anyhow::anyhow!("worker {worker_id} disappeared after the update"))
    }

    /// Records a worker's durable read position, so a woken turn resumes its mailbox.
    pub fn set_worker_cursor(&mut self, worker_id: &str, cursor: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE swarm_workers
             SET last_cursor = ?2, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE id = ?1",
            params![worker_id, cursor],
        )?;
        Ok(())
    }

    /// Stores one accepted task. Ids are the coordinator's (`t1`, `t2`), never a
    /// model's, and a duplicate is refused rather than overwritten.
    pub fn create_task(&mut self, task: NewSwarmTask<'_>) -> Result<SwarmTask> {
        let acceptance = serde_json::to_string(task.acceptance)?;
        let scopes = serde_json::to_string(task.write_scopes)?;
        let depends_on = serde_json::to_string(task.depends_on)?;
        self.conn
            .execute(
                "INSERT INTO swarm_tasks
                 (id, run_id, plan_index, title, brief, acceptance_json, role, agent,
                  capability, write_scopes_json, depends_on_json, exclusive, status,
                  provider, model)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'pending', ?13, ?14)",
                params![
                    task.id,
                    task.run_id,
                    task.plan_index as i64,
                    task.title,
                    task.brief,
                    acceptance,
                    task.role,
                    task.agent,
                    task.capability,
                    scopes,
                    depends_on,
                    i64::from(task.exclusive),
                    task.provider,
                    task.model,
                ],
            )
            .with_context(|| format!("storing task {} for run {}", task.id, task.run_id))?;
        self.get_task(task.run_id, task.id)?
            .ok_or_else(|| anyhow::anyhow!("task {} disappeared after insert", task.id))
    }

    pub fn get_task(&self, run_id: &str, task_id: &str) -> Result<Option<SwarmTask>> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {TASK_COLUMNS} FROM swarm_tasks WHERE run_id = ?1 AND id = ?2"
                ),
                params![run_id, task_id],
                task_from_row,
            )
            .optional()
            .map_err(Into::into)
    }

    /// The run's tasks in plan order, which is the order the scheduler starts them in.
    pub fn list_tasks(&self, run_id: &str) -> Result<Vec<SwarmTask>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {TASK_COLUMNS} FROM swarm_tasks WHERE run_id = ?1 ORDER BY plan_index, id"
        ))?;
        let rows = stmt.query_map(params![run_id], task_from_row)?;
        let mut tasks = Vec::new();
        for row in rows {
            tasks.push(row.context("reading swarm task")?);
        }
        Ok(tasks)
    }

    pub fn set_task_status(
        &mut self,
        run_id: &str,
        task_id: &str,
        next: TaskStatus,
    ) -> Result<SwarmTask> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("starting set_task_status transaction")?;
        let stored: String = tx
            .query_row(
                "SELECT status FROM swarm_tasks WHERE run_id = ?1 AND id = ?2",
                params![run_id, task_id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("task {task_id} does not exist in run {run_id}"))?;
        let current = stored
            .parse::<TaskStatus>()
            .with_context(|| format!("task {task_id} carries an unreadable status"))?;
        ensure!(
            current.can_transition_to(next),
            "task {task_id} cannot move from {current} to {next}"
        );
        tx.execute(
            "UPDATE swarm_tasks
             SET status = ?3, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE run_id = ?1 AND id = ?2",
            params![run_id, task_id, next.as_str()],
        )?;
        tx.commit()?;
        self.get_task(run_id, task_id)?
            .ok_or_else(|| anyhow::anyhow!("task {task_id} disappeared after the update"))
    }

    /// Binds a task to a worker for the duration of its run.
    pub fn assign_task(&mut self, run_id: &str, task_id: &str, worker_id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE swarm_tasks
             SET worker_id = ?3, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE run_id = ?1 AND id = ?2",
            params![run_id, task_id, worker_id],
        )?;
        Ok(())
    }

    /// Starts one attempt: the row that says this task is being worked on now.
    pub fn start_attempt(
        &mut self,
        run_id: &str,
        task_id: &str,
        worker_id: &str,
        session_id: &str,
        wake_on: &[String],
    ) -> Result<SwarmAttempt> {
        let id = uuid::Uuid::now_v7().to_string();
        self.conn
            .execute(
                "INSERT INTO swarm_attempts
                 (id, run_id, task_id, worker_id, session_id, status, wake_on_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'running', ?6)",
                params![
                    id,
                    run_id,
                    task_id,
                    worker_id,
                    session_id,
                    serde_json::to_string(wake_on)?,
                ],
            )
            .with_context(|| format!("starting attempt for task {task_id}"))?;
        self.get_attempt(&id)?
            .ok_or_else(|| anyhow::anyhow!("attempt {id} disappeared after insert"))
    }

    pub fn get_attempt(&self, attempt_id: &str) -> Result<Option<SwarmAttempt>> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {ATTEMPT_COLUMNS} FROM swarm_attempts WHERE id = ?1"
                ),
                params![attempt_id],
                attempt_from_row,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Binds an attempt to the session it actually ran in.
    ///
    /// The scheduler starts an attempt before the host has created the worker's
    /// session, so the row's `session_id` is empty for that first attempt. Recording it
    /// here is what makes "which transcript produced this report" answerable later.
    pub fn set_attempt_session(&mut self, attempt_id: &str, session_id: &str) -> Result<()> {
        ensure!(!session_id.trim().is_empty(), "a session id is empty");
        self.conn.execute(
            "UPDATE swarm_attempts SET session_id = ?2 WHERE id = ?1",
            params![attempt_id, session_id],
        )?;
        Ok(())
    }

    /// The run's attempts, oldest first.
    pub fn list_attempts(&self, run_id: &str) -> Result<Vec<SwarmAttempt>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {ATTEMPT_COLUMNS} FROM swarm_attempts
             WHERE run_id = ?1 ORDER BY started_at, id"
        ))?;
        let rows = stmt.query_map(params![run_id], attempt_from_row)?;
        let mut attempts = Vec::new();
        for row in rows {
            attempts.push(row.context("reading swarm attempt")?);
        }
        Ok(attempts)
    }

    /// The run's attempts in one state, oldest first.
    pub fn attempts_with_status(
        &self,
        run_id: &str,
        status: AttemptStatus,
    ) -> Result<Vec<SwarmAttempt>> {
        Ok(self
            .list_attempts(run_id)?
            .into_iter()
            .filter(|attempt| attempt.status == status)
            .collect())
    }

    /// Moves an attempt and records what it produced. `ended_at` is written when the
    /// attempt leaves `running`, so a sleeping attempt still reports how long it ran.
    pub fn finish_attempt(
        &mut self,
        attempt_id: &str,
        next: AttemptStatus,
        reason: &str,
        output_chars: i64,
        wake_on: &[String],
    ) -> Result<SwarmAttempt> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("starting finish_attempt transaction")?;
        let stored: String = tx
            .query_row(
                "SELECT status FROM swarm_attempts WHERE id = ?1",
                params![attempt_id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("attempt {attempt_id} does not exist"))?;
        let current = stored
            .parse::<AttemptStatus>()
            .with_context(|| format!("attempt {attempt_id} carries an unreadable status"))?;
        ensure!(
            current.can_transition_to(next),
            "attempt {attempt_id} cannot move from {current} to {next}"
        );
        let ended = if next == AttemptStatus::Running {
            String::new()
        } else {
            "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')".to_string()
        };
        let sql = if ended.is_empty() {
            "UPDATE swarm_attempts
             SET status = ?2, reason = ?3, output_chars = ?4, wake_on_json = ?5
             WHERE id = ?1"
                .to_string()
        } else {
            "UPDATE swarm_attempts
             SET status = ?2, reason = ?3, output_chars = ?4, wake_on_json = ?5,
                 ended_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE id = ?1"
                .to_string()
        };
        tx.execute(
            &sql,
            params![
                attempt_id,
                next.as_str(),
                reason,
                output_chars,
                serde_json::to_string(wake_on)?,
            ],
        )?;
        tx.commit()?;
        self.get_attempt(attempt_id)?
            .ok_or_else(|| anyhow::anyhow!("attempt {attempt_id} disappeared after the update"))
    }

    /// The number of attempts running per provider, recomputed from the ledger.
    ///
    /// The queue is per provider because a provider account is shared by the whole run;
    /// a hidden queue is indistinguishable from a hang, which is why the caller stores
    /// this in `swarm_provider_slots` instead of keeping it in memory.
    pub fn recompute_provider_slots(&mut self, run_id: &str) -> Result<Vec<(String, i64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT w.provider, COUNT(*) FROM swarm_attempts a
             JOIN swarm_workers w ON w.id = a.worker_id
             WHERE a.run_id = ?1 AND a.status = 'running'
             GROUP BY w.provider",
        )?;
        let rows = stmt.query_map(params![run_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        let mut counts = Vec::new();
        for row in rows {
            counts.push(row.context("counting in-flight attempts")?);
        }
        drop(stmt);

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("starting slot refresh transaction")?;
        tx.execute(
            "DELETE FROM swarm_provider_slots WHERE run_id = ?1",
            params![run_id],
        )?;
        for (provider, in_flight) in &counts {
            tx.execute(
                "INSERT INTO swarm_provider_slots (run_id, provider, in_flight)
                 VALUES (?1, ?2, ?3)",
                params![run_id, provider, in_flight],
            )?;
        }
        tx.commit()?;
        Ok(counts)
    }

    /// The in-flight count for one provider, recomputed rather than read from the
    /// column, so a stale slot row can never admit one attempt too many.
    pub fn provider_in_flight(&self, run_id: &str, provider: &str) -> Result<i64> {
        self.conn
            .query_row(
                "SELECT COUNT(*) FROM swarm_attempts a
                 JOIN swarm_workers w ON w.id = a.worker_id
                 WHERE a.run_id = ?1 AND a.status = 'running' AND w.provider = ?2",
                params![run_id, provider],
                |row| row.get(0),
            )
            .map_err(Into::into)
    }

    /// Whether any attempt in the run is currently running. The exclusive marker
    /// needs this on every pass, and it is the same predicate for both directions.
    pub fn has_running_attempt(&self, run_id: &str) -> Result<bool> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM swarm_attempts WHERE run_id = ?1 AND status = 'running'",
            params![run_id],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    /// Whether the run holds an exclusive attempt. The other half of the marker: a
    /// non-exclusive task may not start while one is running.
    pub fn has_running_exclusive_attempt(&self, run_id: &str) -> Result<bool> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM swarm_attempts a
             JOIN swarm_tasks t ON t.run_id = a.run_id AND t.id = a.task_id
             WHERE a.run_id = ?1 AND a.status = 'running' AND t.exclusive = 1",
            params![run_id],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }
}
