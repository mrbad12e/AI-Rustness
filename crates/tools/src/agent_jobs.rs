//! Agent jobs: a delegated sub-agent run that outlives the tool call that started it.
//!
//! The registry keeps only the small metadata the parent model can read: id, owner,
//! persona label, state, age, bounded progress and the terminal report. It never
//! holds provider requests, secrets or child reasoning, and it does not run a chat
//! turn: the caller supplies a cancellation callback and publishes progress and the
//! terminal outcome through explicit owner/id calls.
//!
//! Owner is always an explicit argument to worker-originated updates ("owner/id
//! capability"), never read from the tool-call thread-local: a worker finishes on
//! its own thread long after the parent tool call returned.

use super::background::{BACKGROUND_TTL, elapsed_label, emit_notification, listener_installed};

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// Active agent jobs one session may own (starting, running and cancelling).
pub const MAX_AGENT_JOBS_PER_OWNER: usize = 2;

/// Active agent jobs allowed in the whole process. Shell jobs keep their own cap.
pub const MAX_AGENT_JOBS_PROCESS: usize = 4;

/// How long a terminal agent result stays readable by `background_poll`.
pub const AGENT_TERMINAL_TTL: Duration = Duration::from_secs(30 * 60);

/// Terminal agent results kept per owner; the oldest terminal entry is evicted
/// first. Live entries are never evicted to make room.
pub const MAX_TERMINAL_AGENT_JOBS_PER_OWNER: usize = 8;

/// Longest terminal report text stored for one job. Longer reports are truncated
/// with a marker so the registry cannot hold unbounded text.
const AGENT_REPORT_MAX_CHARS: usize = 16_000;

/// Callback the worker registers so a kill, session clear or TTL request can stop it.
pub type AgentCancel = Arc<dyn Fn() + Send + Sync>;

/// What `background_poll` reports for an agent job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentState {
    Starting,
    Running,
    Cancelling,
    Completed,
    Failed,
    Cancelled,
}

impl AgentState {
    fn is_active(self) -> bool {
        matches!(self, Self::Starting | Self::Running | Self::Cancelling)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Cancelling => "cancelling",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// How the worker classifies its own terminal outcome. The registry may still
/// downgrade a `Completed` to `Cancelled` when a cancellation request was recorded
/// before the outcome arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentOutcomeKind {
    Completed,
    Failed,
    Cancelled,
}

/// The typed terminal outcome the worker publishes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentOutcome {
    pub kind: AgentOutcomeKind,
    /// Child session id when one was created; empty otherwise.
    pub child_session_id: String,
    /// Bounded parent-facing report and diagnostics. Empty when no report exists.
    pub report: String,
    /// Why the run stopped early, if it did. Kept separate from the text so a
    /// failed run is never rendered as completed.
    pub stopped: Option<String>,
}

struct AgentJob {
    id: String,
    owner: String,
    label: String,
    state: AgentState,
    started: Instant,
    steps: Option<usize>,
    child_session_id: String,
    /// Report rendered once at completion; repeated polls return this string.
    terminal_report: String,
    cancel: Option<AgentCancel>,
    cancel_requested: bool,
    cancel_reason: Option<String>,
    notified: bool,
    terminal_at: Option<Instant>,
    /// Hidden after a session clear: still tracked for quota until the worker
    /// exits, but never listed, polled or announced again.
    hidden: bool,
}

impl AgentJob {
    fn elapsed_label(&self) -> String {
        elapsed_label(self.started.elapsed())
    }

    fn visible(&self) -> bool {
        !self.hidden
    }
}

#[derive(Default)]
struct AgentJobs {
    jobs: Vec<AgentJob>,
}

impl AgentJobs {
    fn active_for_owner(&self, owner: &str) -> usize {
        self.jobs
            .iter()
            .filter(|job| job.owner == owner && job.state.is_active())
            .count()
    }

    fn active_total(&self) -> usize {
        self.jobs
            .iter()
            .filter(|job| job.state.is_active())
            .count()
    }

    fn find_mut(&mut self, owner: &str, id: &str) -> Option<&mut AgentJob> {
        self.jobs
            .iter_mut()
            .find(|job| job.owner == owner && job.id == id && job.visible())
    }

    fn evict_terminals(&mut self, now: Instant) {
        self.jobs.retain(|job| {
            if job.state.is_active() || job.hidden {
                return true;
            }
            job.terminal_at
                .is_none_or(|at| now.duration_since(at) < AGENT_TERMINAL_TTL)
        });
        let mut owners: Vec<String> = self
            .jobs
            .iter()
            .filter(|job| !job.state.is_active() && job.visible())
            .map(|job| job.owner.clone())
            .collect();
        owners.sort();
        owners.dedup();
        for owner in owners {
            let mut terminal: Vec<(usize, Instant)> = self
                .jobs
                .iter()
                .enumerate()
                .filter(|(_, job)| job.owner == owner && !job.state.is_active() && job.visible())
                .map(|(index, job)| (index, job.terminal_at.unwrap_or(job.started)))
                .collect();
            if terminal.len() <= MAX_TERMINAL_AGENT_JOBS_PER_OWNER {
                continue;
            }
            terminal.sort_by_key(|(_, at)| *at);
            let remove: std::collections::HashSet<usize> = terminal
                .into_iter()
                .take(terminal_len_excess(&self.jobs, &owner))
                .map(|(index, _)| index)
                .collect();
            let mut index = 0usize;
            self.jobs.retain(|_| {
                let keep = !remove.contains(&index);
                index += 1;
                keep
            });
        }
    }
}

/// How many oldest terminal entries one owner must lose to meet the cap.
fn terminal_len_excess(jobs: &[AgentJob], owner: &str) -> usize {
    let total = jobs
        .iter()
        .filter(|job| job.owner == owner && !job.state.is_active() && job.visible())
        .count();
    total.saturating_sub(MAX_TERMINAL_AGENT_JOBS_PER_OWNER)
}

fn agents_slot() -> &'static Mutex<AgentJobs> {
    static AGENTS: OnceLock<Mutex<AgentJobs>> = OnceLock::new();
    AGENTS.get_or_init(|| {
        // Agent-only sessions must still expire and reap without a shell call or poll.
        super::background::start_completion_monitor();
        Mutex::new(AgentJobs::default())
    })
}

fn lock_agents() -> MutexGuard<'static, AgentJobs> {
    agents_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn next_agent_id() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!("ag{}", NEXT.fetch_add(1, Ordering::SeqCst) + 1)
}

/// A safe, bounded label (the persona name) for listings and receipts.
fn safe_label(label: &str) -> String {
    let cleaned: String = label
        .chars()
        .filter(|ch| !ch.is_control())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if cleaned.is_empty() {
        "sub-agent".to_string()
    } else {
        cleaned.chars().take(64).collect()
    }
}

fn bound_report(text: &str) -> String {
    if text.chars().count() <= AGENT_REPORT_MAX_CHARS {
        return text.to_string();
    }
    let kept: String = text.chars().take(AGENT_REPORT_MAX_CHARS).collect();
    format!("{kept}\n[report truncated]")
}

/// Arms a TTL cancellation on expired jobs and returns the callbacks to signal
/// outside the lock.
fn reap_locked(agents: &mut AgentJobs, now: Instant) -> Vec<AgentCancel> {
    let mut cancels = Vec::new();
    for job in &mut agents.jobs {
        if !job.state.is_active() || job.cancel_requested {
            continue;
        }
        if now.duration_since(job.started) < BACKGROUND_TTL {
            continue;
        }
        job.cancel_requested = true;
        job.cancel_reason = Some(format!(
            "expired at the {} min limit",
            BACKGROUND_TTL.as_secs() / 60
        ));
        if matches!(job.state, AgentState::Starting | AgentState::Running) {
            job.state = AgentState::Cancelling;
        }
        if let Some(cancel) = &job.cancel {
            cancels.push(Arc::clone(cancel));
        }
    }
    agents.evict_terminals(now);
    cancels
}

/// Collects one terminal notification for each unnotified, visible terminal job.
fn pending_messages(agents: &mut AgentJobs) -> Vec<String> {
    if !listener_installed() {
        return Vec::new();
    }
    let mut messages = Vec::new();
    for job in &mut agents.jobs {
        if job.notified || job.state.is_active() || !job.visible() {
            continue;
        }
        job.notified = true;
        messages.push(format!(
            "Background agent job {} ({}) {} after {}. Poll with background_poll {{\"id\":\"{}\"}} for the report.",
            job.id,
            job.label,
            job.state.label(),
            job.elapsed_label(),
            job.id
        ));
    }
    messages
}

fn signal(callbacks: Vec<AgentCancel>) {
    for cancel in callbacks {
        cancel();
    }
}

/// Reaps expiry, evicts old terminal entries and delivers terminal notifications
/// outside the registry lock.
pub(super) fn reap_and_notify() {
    let (cancels, messages) = {
        let mut agents = lock_agents();
        let now = Instant::now();
        let cancels = reap_locked(&mut agents, now);
        let messages = pending_messages(&mut agents);
        (cancels, messages)
    };
    signal(cancels);
    for message in messages {
        emit_notification(message);
    }
}

/// Reserves an active agent job slot and returns its opaque id.
///
/// The slot is counted from the moment of reservation, so concurrent launches
/// cannot exceed the owner or process cap. A caller that fails before the parent
/// receipt is persisted must call [`release_agent_reservation`].
pub fn reserve_agent_job(owner: &str, label: &str, cancel: AgentCancel) -> Result<String, String> {
    let label = safe_label(label);
    let now = Instant::now();
    let cancels;
    let id;
    {
        let mut agents = lock_agents();
        cancels = reap_locked(&mut agents, now);
        let owner_active = agents.active_for_owner(owner);
        if owner_active >= MAX_AGENT_JOBS_PER_OWNER {
            drop(agents);
            signal(cancels);
            return Err(format!(
                "background subagent: this session already has {owner_active} active agent job(s) \
                 (limit {MAX_AGENT_JOBS_PER_OWNER}). Poll them with background_poll, stop one with \
                 background_kill, or run this delegation in the foreground without `background`."
            ));
        }
        let total_active = agents.active_total();
        if total_active >= MAX_AGENT_JOBS_PROCESS {
            drop(agents);
            signal(cancels);
            return Err(format!(
                "background subagent: {total_active} agent job(s) are already active in this \
                 process (limit {MAX_AGENT_JOBS_PROCESS}). Poll existing jobs with background_poll, \
                 stop one with background_kill, or run this delegation in the foreground without \
                 `background`."
            ));
        }
        id = next_agent_id();
        agents.jobs.push(AgentJob {
            id: id.clone(),
            owner: owner.to_string(),
            label,
            state: AgentState::Starting,
            started: now,
            steps: None,
            child_session_id: String::new(),
            terminal_report: String::new(),
            cancel: Some(cancel),
            cancel_requested: false,
            cancel_reason: None,
            notified: false,
            terminal_at: None,
            hidden: false,
        });
    }
    signal(cancels);
    Ok(id)
}

/// Removes a reservation that never became a visible job (receipt persistence
/// failed before the worker was released).
pub fn release_agent_reservation(owner: &str, id: &str) {
    let mut agents = lock_agents();
    agents.jobs.retain(|job| {
        !(job.owner == owner && job.id == id && job.state == AgentState::Starting)
    });
}

/// Publishes the child session id once the worker has opened the database and
/// created the child session row.
pub fn mark_agent_started(owner: &str, id: &str, child_session_id: &str) {
    let mut agents = lock_agents();
    if let Some(job) = agents.find_mut(owner, id) {
        if job.state == AgentState::Starting {
            job.state = AgentState::Running;
        }
        job.child_session_id = child_session_id.to_string();
    }
}

/// Publishes the bounded step count so a poll of an active job can show progress.
pub fn update_agent_progress(owner: &str, id: &str, steps: usize) {
    let mut agents = lock_agents();
    if let Some(job) = agents.find_mut(owner, id)
        && job.state.is_active()
    {
        job.steps = Some(steps.min(1_000_000));
    }
}

/// True when a kill, clear or TTL request was recorded for this job.
pub fn agent_cancel_requested(owner: &str, id: &str) -> bool {
    let agents = lock_agents();
    agents
        .jobs
        .iter()
        .find(|job| job.owner == owner && job.id == id)
        .is_some_and(|job| job.cancel_requested)
}

/// Publishes the one terminal outcome. Late or duplicate updates are ignored, and
/// a cancellation acknowledged before completion wins over a later success.
pub fn complete_agent_job(owner: &str, id: &str, outcome: AgentOutcome) {
    let now = Instant::now();
    let mut messages = Vec::new();
    {
        let mut agents = lock_agents();
        let cancelled_first;
        let hidden;
        {
            let Some(job) = agents
                .jobs
                .iter_mut()
                .find(|job| job.owner == owner && job.id == id)
            else {
                return;
            };
            if !job.state.is_active() {
                return;
            }
            hidden = job.hidden;
            cancelled_first = job.cancel_requested;
            let state = if cancelled_first {
                AgentState::Cancelled
            } else {
                match outcome.kind {
                    AgentOutcomeKind::Completed => AgentState::Completed,
                    AgentOutcomeKind::Failed => AgentState::Failed,
                    AgentOutcomeKind::Cancelled => AgentState::Cancelled,
                }
            };
            let mut text = outcome.report.clone();
            if cancelled_first && outcome.kind == AgentOutcomeKind::Completed {
                text = format!(
                    "[cancelled: cancellation was requested before the worker finished, so this \
                     output is not treated as a completed result]\n\n{text}"
                );
            }
            let report = bound_report(&text);
            if !outcome.child_session_id.is_empty() {
                job.child_session_id = outcome.child_session_id;
            }
            let session = if job.child_session_id.is_empty() {
                "no child session".to_string()
            } else {
                format!("session {}", job.child_session_id)
            };
            let age = elapsed_label(now.duration_since(job.started));
            let report_line = format!(
                "{} agent {} {} after {} ({})\n{}",
                job.id,
                job.label,
                state.label(),
                age,
                session,
                if report.trim().is_empty() {
                    "(no report)".to_string()
                } else {
                    report
                }
            );
            job.state = state;
            job.terminal_report = report_line;
            job.terminal_at = Some(now);
            job.cancel = None;
        }
        // The mutable borrow of the entry above has ended before any sweep runs.
        if hidden {
            agents.jobs.retain(|job| !(job.owner == owner && job.id == id));
        } else {
            agents.evict_terminals(now);
            messages = pending_messages(&mut agents);
        }
    }
    for message in messages {
        emit_notification(message);
    }
}

/// Polls one agent job for its owner. `None` means unknown, foreign or expired,
/// which the caller reports the same way as any missing job.
#[cfg(test)]
pub(super) fn poll_agent(owner: &str, id: &str) -> Option<String> {
    let (cancels, messages) = {
        let mut agents = lock_agents();
        let now = Instant::now();
        let cancels = reap_locked(&mut agents, now);
        let messages = pending_messages(&mut agents);
        let report = agents.find_mut(owner, id).map(|job| {
            if job.state.is_active() {
                let session = if job.child_session_id.is_empty() {
                    String::new()
                } else {
                    format!(" · child session {}", job.child_session_id)
                };
                let progress = match job.steps {
                    Some(steps) => format!(" · {steps} tool call(s) so far"),
                    None => String::new(),
                };
                let hint = if job.state == AgentState::Cancelling {
                    " · waiting for the worker to stop; poll again".to_string()
                } else if job.state == AgentState::Starting {
                    " · waiting for the worker to start; poll again".to_string()
                } else {
                    " · poll again after doing other work".to_string()
                };
                format!(
                    "{} agent {} {} after {}{}{}{}",
                    job.id,
                    job.label,
                    job.state.label(),
                    job.elapsed_label(),
                    session,
                    progress,
                    hint
                )
            } else {
                job.terminal_report.clone()
            }
        });
        (cancels, (messages, report))
    };
    let (messages, report) = messages;
    signal(cancels);
    for message in messages {
        emit_notification(message);
    }
    report
}

/// Kills one agent job for its owner. Returns `None` for an unknown, foreign,
/// expired or cleared job.
pub(super) fn kill_agent(owner: &str, id: &str) -> Option<String> {
    let now = Instant::now();
    let (cancels, messages, report) = {
        let mut agents = lock_agents();
        let mut cancels = reap_locked(&mut agents, now);
        let messages = pending_messages(&mut agents);
        let report = agents.find_mut(owner, id).map(|job| {
            if !job.state.is_active() {
                return job.terminal_report.clone();
            }
            if job.state == AgentState::Cancelling || job.cancel_requested {
                return format!(
                    "{} agent {} cancelling after {} · cleanup pending; call background_poll {{\"id\":\"{}\"}} to see when it stops",
                    job.id,
                    job.label,
                    job.elapsed_label(),
                    job.id
                );
            }
            job.state = AgentState::Cancelling;
            job.cancel_requested = true;
            job.cancel_reason = Some("killed".to_string());
            if let Some(cancel) = &job.cancel {
                cancels.push(Arc::clone(cancel));
            }
            format!(
                "{} agent {} cancelling after {} · cancellation requested; call background_poll {{\"id\":\"{}\"}} to see when it stops",
                job.id,
                job.label,
                job.elapsed_label(),
                job.id
            )
        });
        (cancels, messages, report)
    };
    signal(cancels);
    for message in messages {
        emit_notification(message);
    }
    report
}

/// Compact rows for the session listing.
pub(super) fn list_for(owner: &str) -> Vec<AgentJobRow> {
    let (cancels, messages, rows) = {
        let mut agents = lock_agents();
        let cancels = reap_locked(&mut agents, Instant::now());
        let messages = pending_messages(&mut agents);
        let rows = agents
            .jobs
            .iter()
            .filter(|job| job.owner == owner && job.visible())
            .map(|job| AgentJobRow {
                id: job.id.clone(),
                label: job.label.clone(),
                status: job.state.label().to_string(),
                #[cfg(test)]
                age: job.elapsed_label(),
                #[cfg(test)]
                steps: job.steps,
            })
            .collect();
        (cancels, messages, rows)
    };
    signal(cancels);
    for message in messages {
        emit_notification(message);
    }
    rows
}

pub(super) struct AgentJobRow {
    pub id: String,
    pub label: String,
    pub status: String,
    #[cfg(test)]
    pub age: String,
    #[cfg(test)]
    pub steps: Option<usize>,
}

/// Test-only age controls for TTL and terminal-retention checks without sleeping.
#[cfg(test)]
pub(crate) fn test_backdate_started(owner: &str, id: &str, age: Duration) {
    let mut agents = lock_agents();
    if let Some(job) = agents
        .jobs
        .iter_mut()
        .find(|job| job.owner == owner && job.id == id)
        && let Some(started) = Instant::now().checked_sub(age)
    {
        job.started = started;
    }
}

/// Test-only terminal-age control; also used to prove oldest-terminal eviction.
#[cfg(test)]
pub(crate) fn test_backdate_terminal(owner: &str, id: &str, age: Duration) {
    let mut agents = lock_agents();
    if let Some(job) = agents
        .jobs
        .iter_mut()
        .find(|job| job.owner == owner && job.id == id)
        && let Some(at) = Instant::now().checked_sub(age)
    {
        job.terminal_at = Some(at);
    }
}

/// Visible agent ids owned by this session.
pub(super) fn ids_for(owner: &str) -> Vec<String> {
    let agents = lock_agents();
    agents
        .jobs
        .iter()
        .filter(|job| job.owner == owner && job.visible())
        .map(|job| job.id.clone())
        .collect()
}

/// Requests cancellation and hides every agent job belonging to `owner`.
///
/// Active jobs stay tracked for quota until the worker actually finishes, but
/// they are no longer listable, pollable or announced, and a late completion
/// cannot recreate them.
pub(super) fn clear_owner(owner: &str) -> Vec<AgentCancel> {
    let mut cancels = Vec::new();
    let mut agents = lock_agents();
    agents.jobs.retain_mut(|job| {
        if job.owner != owner {
            return true;
        }
        if job.state.is_active() {
            job.hidden = true;
            if !job.cancel_requested {
                job.cancel_requested = true;
                job.cancel_reason = Some("session cleared".to_string());
                job.state = AgentState::Cancelling;
                if let Some(cancel) = &job.cancel {
                    cancels.push(Arc::clone(cancel));
                }
            }
            true
        } else {
            false
        }
    });
    cancels
}
