//! Background jobs: a command that outlives the tool call that started it.
//!
//! The `bash` tool is bounded (300 s by default, 3600 s at most), so a job of unknown
//! duration — a large `rsync`, a `pg_dump`, a full test sweep — has no good home
//! there. This module adds one and deliberately changes as little as possible:
//!
//! - the child is spawned by [`sandbox::SandboxedCommand`], so it gets the same bwrap
//!   argv, environment allowlist, home mask and network decision as a bounded `bash`
//!   call. "Unbounded" buys time, not visibility;
//! - `--die-with-parent` therefore names the *harness*, which is the intended
//!   lifetime now: the child is owned by a process-wide registry, and nothing it
//!   starts can outlive the harness;
//! - every job is killed after [`BACKGROUND_TTL`] (45 min); past that the model is
//!   told to hand the command to the user.
//!

use super::*;

use permissions::AccessGrant;
use std::cell::RefCell;
use std::io::Write;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// How long a background job may run. Past this it is killed and the model is told to
/// ask the user to run the command themselves.
pub const BACKGROUND_TTL: Duration = Duration::from_secs(45 * 60);

/// When a `bash` call that asked for more than [`ESCALATE_AFTER`] of timeout is moved
/// to the background instead of being waited for.
///
/// The rule is conditional on the *requested* timeout: a default call is bounded at
/// 300 s and expected to finish, so waiting is what the model asked for, while
/// `timeout_secs: 1800` announces a slow call that should not hold the turn for half
/// an hour. Below this the user can still press Ctrl-B, the explicit form of the same
/// gesture.
pub const ESCALATE_AFTER: Duration = Duration::from_secs(120);

/// Whether a `bash` call should escalate on its own, and after how long.
///
/// Split out of the dispatcher because it is a rule, not plumbing: the only place that
/// decides a call may stop blocking a turn without anybody pressing a key. A default
/// call (`None`) is waited for in full — escalating it would silently turn every
/// command into a job.
pub fn escalation(requested_secs: Option<usize>) -> Option<Duration> {
    let requested = requested_secs.filter(|secs| *secs > 0)?;
    // The clamped value, so `timeout_secs: 99_999` behaves like the hour it will
    // actually be given rather than like an excuse to escalate differently.
    (sandbox::command_timeout(Some(requested)) > ESCALATE_AFTER).then_some(ESCALATE_AFTER)
}

thread_local! {
    /// The session a `background_*` call belongs to. `None` outside a turn.
    static BACKGROUND_OWNER: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// The installed owner and the guard that puts the previous one back.
struct BackgroundOwnerGuard(Option<String>);

impl BackgroundOwnerGuard {
    fn around<R>(owner: Option<&str>, body: impl FnOnce() -> R) -> R {
        let next = owner.map(str::to_string);
        let previous = BACKGROUND_OWNER.with(|cell| {
            let mut cell = cell.borrow_mut();
            std::mem::replace(&mut *cell, next)
        });
        let _restore = BackgroundOwnerGuard(previous);
        body()
    }

    /// Empty means "no scope", which keeps a direct caller and the tests on one
    /// shared list.
    fn current() -> String {
        BACKGROUND_OWNER
            .with(|cell| cell.borrow().clone())
            .unwrap_or_default()
    }
}

impl Drop for BackgroundOwnerGuard {
    fn drop(&mut self) {
        BACKGROUND_OWNER.with(|cell| *cell.borrow_mut() = self.0.take());
    }
}

/// Runs `body` with `background_*` tools scoped to the session `owner`.
///
/// Same shape as `with_todo_owner`, for the same reason: tools run inside
/// `spawn_blocking`, so no session value can be borrowed from the caller, and a
/// registry keyed by nothing would let a sub-agent address the leader's jobs.
pub fn with_background_owner<R>(owner: Option<&str>, body: impl FnOnce() -> R) -> R {
    BackgroundOwnerGuard::around(owner, body)
}

/// The number of the *current* bounded wait, and the number a request aims at.
///
/// A counter rather than a boolean, because a boolean cannot say which call a request
/// was for. The wrapped call's `InFlight` is dropped only after it handed the child
/// over, so for an instant a request both looks deliverable and belongs to the
/// *previous* call — and "set it true" then moved the next command before it ran a
/// line. That is exactly the bug where `Ctrl-B` at the end of one turn silently
/// backgrounded the first command of the next.
///
/// So a request names its target: a wait owns one number for its whole life, and only
/// that wait consumes it.
fn hand_off_epoch() -> &'static AtomicU32 {
    static TARGET: OnceLock<AtomicU32> = OnceLock::new();
    TARGET.get_or_init(|| AtomicU32::new(0))
}

/// The last number handed out. **Never reset**: an epoch has to stay unique for the
/// process's lifetime, or clearing a request would reuse a number a stale request
/// still names. Two atomics because "the current target" is reset and "the last
/// issued number" must not be.
fn epoch_counter() -> &'static AtomicU32 {
    static NEXT: OnceLock<AtomicU32> = OnceLock::new();
    NEXT.get_or_init(|| AtomicU32::new(0))
}

fn next_epoch() -> u32 {
    epoch_counter().fetch_add(1, Ordering::SeqCst) + 1
}

/// Asks the `bash` call that is running right now to move its command to the
/// background. `false` when no such call is running, so a front end can say so rather
/// than swallowing the gesture.
///
/// Not scoped per session: it is a keystroke from the human at the terminal, and the
/// only bounded command in the process is the one they are looking at.
pub fn request_hand_off() -> bool {
    // One critical section for both facts: reading the count and stamping the epoch
    // separately would let a call start in between. Not a deadlock: this is the only
    // scope that holds the count lock and touches the epoch.
    let in_flight = hand_offs_in_flight_current();
    if *in_flight == 0 {
        // Nothing to aim at, so record nothing: a keystroke with no target is a no-op,
        // not a wish held for the next call.
        return false;
    }
    // The *open* wait is the one to aim at: the last number issued under this lock is
    // exactly it, so a call cannot start in between and take the request as its own.
    let target = epoch_counter().load(Ordering::SeqCst);
    hand_off_epoch().store(target, Ordering::SeqCst);
    target != 0
}

/// Whether a `bash` call is waiting right now, so a bare `Ctrl-B` can mean
/// "background it" only when there is something to background.
pub fn hand_off_pending() -> bool {
    hand_off_epoch().load(Ordering::SeqCst) != 0
}

/// Whether the wait numbered `epoch` is the one a request was aimed at.
fn hand_off_requested(epoch: u32) -> bool {
    hand_off_pending() && hand_off_epoch().load(Ordering::SeqCst) == epoch
}

/// Forgets a request nobody acted on — the command exited first. Called on the way
/// out of every bounded wait, so a stale request cannot move the *next* `bash` call.
pub fn clear_hand_off_request() {
    reset_hand_off();
}

fn reset_hand_off() {
    hand_off_epoch().store(0, Ordering::SeqCst);
}

fn in_flight_slot() -> &'static Mutex<usize> {
    static IN_FLIGHT: OnceLock<Mutex<usize>> = OnceLock::new();
    IN_FLIGHT.get_or_init(|| Mutex::new(0))
}

/// The count while it is held: a caller that reads it and then acts on it must keep a
/// call from starting in between, which is why `request_hand_off` keeps the guard
/// alive for both steps.
fn hand_offs_in_flight_current() -> MutexGuard<'static, usize> {
    in_flight_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Counts one bounded command for as long as it runs, so a request can tell "there is
/// a command to hand off" from "there is nothing to act on".
struct InFlight;

impl InFlight {
    fn begin() -> Self {
        *in_flight_slot()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) += 1;
        Self
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        let mut count = in_flight_slot()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *count = count.saturating_sub(1);
    }
}

/// What a job is doing right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Running,
    /// Finished on its own. `None` when a signal ended it.
    Exited(Option<i32>),
    /// Ended because it outlived [`BACKGROUND_TTL`].
    Expired,
    /// Ended because the user stopped the job.
    Killed,
}

impl State {
    fn is_running(self) -> bool {
        matches!(self, Self::Running)
    }

    fn label(self) -> String {
        match self {
            Self::Running => "running".to_string(),
            Self::Exited(Some(code)) => format!("exited {code}"),
            Self::Exited(None) => "exited (no code)".to_string(),
            Self::Expired => format!(
                "killed after the {} min limit",
                BACKGROUND_TTL.as_secs() / 60
            ),
            Self::Killed => "killed".to_string(),
        }
    }
}

/// One running (or finished) job. The child lives here, not in the caller.
struct Job {
    id: String,
    owner: String,
    log: String,
    command: String,
    child: Option<sandbox::SpawnedCommand>,
    started: Instant,
    state: State,
    notified: bool,
}

/// Why a bounded call stopped waiting for its command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Adoption {
    /// The user asked for it (Ctrl-B, or whatever front end offers the same).
    Requested,
    /// The call had already run past [`ESCALATE_AFTER`] with a long requested
    /// timeout, so waiting any longer was not what anyone wanted.
    Escalated,
}

impl Adoption {
    fn reason(self) -> String {
        match self {
            Self::Requested => "moved to the background because you asked for it".to_string(),
            Self::Escalated => format!(
                "moved to the background automatically: the call asked for a long timeout and had \
				 already run {}s, so it was not going to finish inside a turn",
                ESCALATE_AFTER.as_secs()
            ),
        }
    }
}

impl Job {
    fn adopted(
        id: String,
        owner: String,
        command: &str,
        log: &str,
        child: sandbox::SpawnedCommand,
        started: Instant,
    ) -> Self {
        Self::with_details(Self {
            id,
            owner,
            log: log.to_string(),
            command: command.to_string(),
            child: Some(child),
            started,
            state: State::Running,
            notified: false,
        })
    }

    fn with_details(mut job: Self) -> Self {
        if let Some(child) = job.child.as_mut()
            && let Ok(Some(status)) = child.child.try_wait()
        {
            job.state = State::Exited(status.code());
        }
        job
    }

    // Snapshot without stealing bytes from the log writer.
    fn output_tails(&self) -> (String, String) {
        let tail = |stream: &Mutex<Vec<u8>>| {
            let bytes = stream.lock().unwrap_or_else(|err| err.into_inner());
            String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(2_000)..]).into_owned()
        };
        match &self.child {
            Some(child) => (tail(&child.stdout), tail(&child.stderr)),
            None => (String::new(), String::new()),
        }
    }

    fn stop(&mut self, state: State) {
        if let Some(child) = self.child.as_mut() {
            child.kill();
        }
        self.state = state;
    }
}

struct Jobs {
    entries: Vec<Job>,
}

impl Jobs {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
}

impl Jobs {
    fn for_owner(&self, owner: &str) -> Vec<&Job> {
        self.entries
            .iter()
            .filter(|job| job.owner == owner)
            .collect()
    }

    fn ids_for(&self, owner: &str) -> Vec<String> {
        self.for_owner(owner)
            .into_iter()
            .map(|job| job.id.clone())
            .collect()
    }

    fn position(&self, id: &str, owner: &str) -> Option<usize> {
        self.entries
            .iter()
            .position(|job| job.owner == owner && job.id == id)
    }

    fn get_mut(&mut self, id: &str, owner: &str) -> Option<&mut Job> {
        let index = self.position(id, owner)?;
        self.entries.get_mut(index)
    }

    fn reap(&mut self) {
        for job in self.entries.iter_mut() {
            if !job.state.is_running() {
                continue;
            }
            let Some(child) = job.child.as_mut() else {
                job.state = State::Exited(None);
                continue;
            };
            match child.child.try_wait() {
                Ok(Some(status)) => job.state = State::Exited(status.code()),
                // A vanished process (`ECHILD`) is as finished as one that exited.
                Err(_) => job.state = State::Exited(None),
                Ok(None) => {
                    if job.started.elapsed() >= BACKGROUND_TTL {
                        child.kill();
                        job.state = State::Expired;
                    }
                }
            }
        }
    }

    /// Drops every job belonging to a session, killing the running ones. Wired to the
    /// TUI's `/new` and session switch for the same reason `TodoApi::clear` is: a job
    /// started in one session must not answer a poll in another.
    fn clear_owner(&mut self, owner: &str) {
        for job in self.entries.iter_mut() {
            if job.owner == owner && job.state.is_running() {
                job.stop(State::Killed);
            }
        }
        self.entries.retain(|job| job.owner != owner);
    }
}

type JobListener = Arc<dyn Fn(String) + Send + Sync>;
fn job_listener_slot() -> &'static Mutex<Option<JobListener>> {
    static LISTENER: OnceLock<Mutex<Option<JobListener>>> = OnceLock::new();
    LISTENER.get_or_init(|| Mutex::new(None))
}

/// Installs a process-wide callback notified exactly once when a background job
/// reaches a terminal state. Listener callbacks run outside the job registry lock.
pub fn set_job_listener(listener: Option<JobListener>) {
    *job_listener_slot()
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = listener;
}

/// Marks newly terminal shell jobs as announced and returns their messages. The
/// caller must deliver them after releasing the registry lock.
fn pending_finished(jobs: &mut Jobs) -> Vec<String> {
    let listener = job_listener_slot()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    if listener.is_none() {
        return Vec::new();
    }
    let mut messages = Vec::new();
    for job in &mut jobs.entries {
        if job.notified || job.state.is_running() {
            continue;
        }
        job.notified = true;
        messages.push(format!(
            "Background job {} finished: {} — `{}`. Full output: {}",
            job.id,
            job.state.label(),
            job.command,
            job.log
        ));
    }
    messages
}

/// True when a listener is installed, so pending notifications are only marked
/// delivered when someone can actually receive them.
pub(super) fn listener_installed() -> bool {
    job_listener_slot()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .is_some()
}

/// Delivers one notification to the installed listener, outside every registry lock.
pub(super) fn emit_notification(message: String) {
    let listener = job_listener_slot()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    if let Some(listener) = listener {
        listener(message);
    }
}

/// Reaps shell and agent jobs and delivers notifications outside the locks.
pub(super) fn reap_and_notify_all() {
    let messages = {
        let mut jobs = lock_jobs();
        jobs.reap();
        pending_finished(&mut jobs)
    };
    for message in messages {
        emit_notification(message);
    }
    super::agent_jobs::reap_and_notify();
}

fn jobs_slot() -> &'static Mutex<Jobs> {
    static JOBS: OnceLock<Mutex<Jobs>> = OnceLock::new();
    JOBS.get_or_init(|| {
        start_completion_monitor();
        Mutex::new(Jobs::new())
    })
}

pub(super) fn start_completion_monitor() {
    static MONITOR: OnceLock<()> = OnceLock::new();
    MONITOR.get_or_init(|| {
        std::thread::spawn(|| {
            loop {
                std::thread::sleep(Duration::from_millis(500));
                reap_and_notify_all();
            }
        });
    });
}

fn lock_jobs() -> MutexGuard<'static, Jobs> {
    jobs_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn next_id() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!("bg{}", NEXT.fetch_add(1, Ordering::SeqCst) + 1)
}

/// The tag that keeps two harness processes from sharing a derived log path.
///
/// `next_id` restarts at `bg1` in every process, so a path built from the id alone is
/// the *same file* for two harnesses running at once — a second one appended its job's
/// output into the first one's log, which made a fixture assertion read another
/// process's output. That happened between a conversation and a test run in the same
/// temp directory. The pid is the cheapest unique name; the file is a log, not a
/// protocol, so it only has to be unlikely to collide.
fn process_tag() -> u32 {
    static TAG: OnceLock<u32> = OnceLock::new();
    *TAG.get_or_init(std::process::id)
}

/// Where a background job's output goes. It lands in the temp directory, which is
/// bound read-write into every sandbox, so the model can read it afterwards.
fn job_log_path(id: &str) -> String {
    let dir = std::env::temp_dir();
    dir.join(format!("my-rust-harness-{}-{id}.log", process_tag()))
        .to_string_lossy()
        .to_string()
}

/// Drain buffered output once before announcing the log, then follow both pipes.
fn spawn_archiver(
    log: &str,
    stdout: Arc<Mutex<Vec<u8>>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    readers: Arc<AtomicUsize>,
) -> bool {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .ok();
    let logged = file.is_some();
    let mut drain = move || {
        // Check EOF before draining: a reader can append its last bytes and exit
        // between our drain and a subsequent check.
        let finished = readers.load(Ordering::SeqCst) == 0;
        for stream in [&stdout, &stderr] {
            if let Ok(mut buffer) = stream.lock() {
                let chunk = std::mem::take(&mut *buffer);
                drop(buffer);
                if let Some(file) = &mut file {
                    let _ = file.write_all(&chunk);
                }
            }
        }
        finished
    };
    if !drain() {
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(200));
                if drain() {
                    break;
                }
            }
        });
    }
    logged
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn validate_workdir(workdir: &str, grants: &[AccessGrant]) -> Result<String, String> {
    let workdir = workdir.trim();
    if workdir.is_empty() {
        return Ok(String::new());
    }
    let path = std::fs::canonicalize(workdir)
        .map_err(|error| format!("bash: workdir '{workdir}' cannot be used: {error}"))?;
    if !path.is_dir() {
        return Err(format!(
            "bash: workdir '{}' is not a directory",
            path.display()
        ));
    }
    let launch = std::env::current_dir()
        .ok()
        .and_then(|p| p.canonicalize().ok());
    let temp = std::env::temp_dir().canonicalize().ok();
    let allowed = launch.as_ref().is_some_and(|root| path.starts_with(root))
        || temp.as_ref().is_some_and(|root| path.starts_with(root))
        || grants
            .iter()
            .any(|grant| !grant.network && grant.write && path.starts_with(&grant.path));
    if !allowed {
        return Err(format!(
            "bash: workdir '{}' is outside the launch directory and writable grants; ask the user for write access first",
            path.display()
        ));
    }
    Ok(path.to_string_lossy().to_string())
}

pub fn run_bash_in(
    command: &str,
    deadline: Instant,
    escalate_after: Option<Duration>,
    workdir: &str,
) -> String {
    let grants = sandbox::current_grants();
    let workdir = match validate_workdir(workdir, &grants.installed) {
        Ok(path) => path,
        Err(error) => return format!("[tool error: bash] {error}"),
    };
    let command = if workdir.is_empty() {
        command.to_string()
    } else {
        format!("cd -- {} && {{ {command}; }}", shell_quote(&workdir))
    };
    // Hold the in-flight slot for the whole wait, so `request_hand_off` can tell a
    // keystroke aimed at this call from one that arrived during a model request.
    // The number is this wait's identity: it is what a request stamps, and what a
    // request has to match to move this command rather than one that comes after.
    let _in_flight = InFlight::begin();
    let epoch = next_epoch();
    let started = Instant::now();
    let mut sandboxed = match sandbox::SandboxedCommand::new_with_grants(
        "bash",
        &["-c", &command],
        sandbox::ResourceLimits::from_env(),
        grants.installed,
    ) {
        Ok(sandboxed) => sandboxed,
        Err(error) => return format!("[tool error: bash] {error}"),
    };
    if !workdir.is_empty() {
        sandboxed.set_workdir(std::path::Path::new(&workdir));
    }

    let ended = sandboxed.run_or_hand_off_with_cancel(
        deadline,
        || {
            if hand_off_requested(epoch) {
                return true;
            }
            escalate_after.is_some_and(|window| started.elapsed() >= window)
        },
        crate::context::cancellation_requested,
    );
    // Whatever happened, this request is spent: leaving it recorded would hand the
    // *next* `bash` call to the background before it had started. Cleared before the
    // in-flight count drops, so there is no instant where a request looks
    // deliverable and belongs to somebody else.
    let requested = hand_off_requested(epoch);
    clear_hand_off_request();
    drop(_in_flight);

    match ended {
        Ok(sandbox::Ended::Finished(output)) | Ok(sandbox::Ended::Cancelled(output)) => {
            let failed = !output.status.success();
            let report = finished_report(output);
            if failed {
                masked_path_hint(report, sandboxed.masked_home())
            } else {
                report
            }
        }
        Ok(sandbox::Ended::HandedOff {
            child,
            stdout,
            stderr,
            readers,
        }) => {
            let reason = if requested {
                Adoption::Requested
            } else {
                Adoption::Escalated
            };
            let id = next_id();
            let log = job_log_path(&id);
            let logged = spawn_archiver(&log, stdout, stderr, readers);
            lock_jobs().entries.push(Job::adopted(
                id.clone(),
                BackgroundOwnerGuard::current(),
                command.trim(),
                &log,
                child,
                started,
            ));
            let mut report = format!(
                "[tool result: bash] {}\n{}",
                reason.reason(),
                hand_off_message(&id, &log, logged)
            );
            if escalate_after.is_some_and(|window| started.elapsed() >= window) && requested {
                report.push_str(
                    "\n- the timeout you asked for was longer than this harness will block a turn, \
					 so it moved early\n",
                );
            }
            clip_tool_output(report)
        }
        Err(error) => format!("[tool error: bash] {error}"),
    }
}

/// Adds the missing-path hint when a failed command names a path the sandbox
/// masked.
///
/// A command allowed by policy can still fail with "No such file or directory"
/// because bwrap replaces the home directory with a tmpfs: `~/myenv/bin/python`
/// exists on the host but not inside the sandbox. The hint tells the model to ask
/// the user for an explicit directory grant when that path is needed.
fn masked_path_hint(report: String, masked_home: &[String]) -> String {
    if masked_home.is_empty()
        || !(report.contains("No such file or directory") || report.contains("command not found"))
    {
        return report;
    }
    format!(
        "{report}\n\n[Harness hint] The sandbox hides the home directory ({}); a path that \
         exists on the host can fail with 'No such file or directory' in bash. If the path is \
         outside the launch directory and /tmp, ask the user for a directory grant with the \
         required read or write access.",
        masked_home.join(", ")
    )
}

/// The `bash` result for a command that ran to completion.
///
/// `run()`'s semantics, kept identical on purpose: a nonzero exit is an error with
/// stderr attached, and stdout is the answer otherwise.
fn finished_report(output: Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    if output.status.success() {
        stdout
    } else {
        let detail = match output.status.code() {
            Some(code) => format!("command exited with status {code}"),
            None => {
                "command was killed by a signal before it finished. This is not a timeout; look \
			         for a resource limit, the OOM killer, or an external kill"
                    .to_string()
            }
        };
        let stderr = stderr.trim();
        if stderr.is_empty() {
            detail
        } else {
            format!("{detail}: {stderr}")
        }
    }
}

/// What the model is told when its `bash` call became a job.
///
/// This text is the whole feature from the model's point of view: it has to learn the
/// id, that the command is *still running*, and that it may now do something else —
/// otherwise its next move is to call `bash` again and start the command twice.
pub fn hand_off_message(id: &str, log: &str, logged: bool) -> String {
    let output = if logged {
        format!(
            "Use read_file to inspect output from before hand-off and subsequent output in {log}"
        )
    } else {
        format!("The log {log} could not be opened. Ask the user for the result.")
    };
    format!(
        "The user moved this command to background job {id} and it is STILL RUNNING; do not run it again. \
         The user controls the job in the TUI. {output}"
    )
}

/// `1m 03s`-style elapsed time.
pub(super) fn elapsed_label(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    }
}

fn output_sections(mut report: String, stdout: &str, stderr: &str, label: &str) -> String {
    let stdout_tail = stdout.trim();
    let stderr_tail = stderr.trim();
    if !stdout_tail.is_empty() {
        report.push_str(&format!("\n[{label} stdout]\n{stdout_tail}\n"));
    }
    if !stderr_tail.is_empty() {
        report.push_str(&format!("\n[{label} stderr]\n{stderr_tail}\n"));
    }
    report
}

fn unknown_id_known(tool: &str, id: &str, known: &[String]) -> String {
    if known.is_empty() {
        format!("{tool}: no job '{id}'; this session has no background jobs")
    } else {
        format!(
            "{tool}: no job '{id}' in this session; known ids: {}",
            known.join(", ")
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundJobView {
    pub id: String,
    /// "shell" for handed-off commands, "agent" for background subagents.
    pub kind: String,
    /// The command for shell jobs, or the agent persona label for agent jobs.
    pub label: String,
    pub command: String,
    pub status: String,
    pub log: String,
}

pub fn list_jobs() -> Vec<BackgroundJobView> {
    list_jobs_for(&BackgroundOwnerGuard::current())
}

pub fn list_jobs_for(owner: &str) -> Vec<BackgroundJobView> {
    let (mut views, messages) = {
        let mut jobs = lock_jobs();
        jobs.reap();
        let messages = pending_finished(&mut jobs);
        let views: Vec<BackgroundJobView> = jobs
            .for_owner(owner)
            .into_iter()
            .map(|job| BackgroundJobView {
                id: job.id.clone(),
                kind: "shell".to_string(),
                label: job.command.clone(),
                command: job.command.clone(),
                status: job.state.label(),
                log: job.log.clone(),
            })
            .collect();
        (views, messages)
    };
    for message in messages {
        emit_notification(message);
    }
    for row in super::agent_jobs::list_for(owner) {
        views.push(BackgroundJobView {
            id: row.id,
            kind: "agent".to_string(),
            label: row.label,
            command: String::new(),
            status: row.status,
            log: String::new(),
        });
    }
    views
}

/// Kills one job's process group and reports what it had produced.
pub fn kill(id: &str) -> Result<String, String> {
    let owner = BackgroundOwnerGuard::current();
    let id = id.trim();
    let mut found: Option<String> = None;
    let mut shell_known: Vec<String> = Vec::new();
    {
        let mut jobs = lock_jobs();
        jobs.reap();
        let messages = pending_finished(&mut jobs);
        if let Some(job) = jobs.get_mut(id, &owner) {
            let was_running = job.state.is_running();
            let (stdout, stderr) = job.output_tails();
            if was_running {
                job.stop(State::Killed);
            }
            let report = format!("{} {}\n", job.id, job.state.label());
            found = Some(output_sections(report, &stdout, &stderr, "last"));
        } else {
            shell_known = jobs.ids_for(&owner);
        }
        drop(jobs);
        for message in messages {
            emit_notification(message);
        }
    }
    if let Some(report) = found {
        return Ok(report);
    }
    if let Some(report) = super::agent_jobs::kill_agent(&owner, id) {
        return Ok(report);
    }
    shell_known.extend(super::agent_jobs::ids_for(&owner));
    Err(unknown_id_known("background_kill", id, &shell_known))
}

/// Drops every job belonging to a session, killing the running ones.
pub fn clear_session(owner: &str) {
    lock_jobs().clear_owner(owner);
    for cancel in super::agent_jobs::clear_owner(owner) {
        cancel();
    }
}

/// The ids this session may address, newest last. Used by the tests and by
/// `clear_session` callers that want to report what they dropped.
pub fn session_ids(owner: &str) -> Vec<String> {
    let mut ids = lock_jobs().ids_for(owner);
    ids.extend(super::agent_jobs::ids_for(owner));
    ids
}
