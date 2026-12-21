//! Background jobs: a command that outlives the tool call that started it.
//!
//! The `bash` tool is bounded (300 s by default, 3600 s at most), so a job whose
//! duration the caller cannot estimate — a large `rsync`, a `pg_dump`, a full
//! test sweep — has no good home there. This module adds one, and it deliberately
//! changes as little as possible:
//!
//! - the child is spawned by [`sandbox::SandboxedCommand`], so it gets the same
//!   bwrap argv, the same environment allowlist, the same home mask and the same
//!   network decision as a bounded `bash` call. "Unbounded" buys time, not
//!   visibility;
//! - `--die-with-parent` therefore names the *harness*, which is the intended
//!   lifetime now. The child is owned by a process-wide registry instead of the
//!   tool call, and nothing it starts can outlive the harness;
//! - a job may only use grants that are still in force after the turn ends.
//!   bwrap fixes its mounts and its network namespace at `exec`, so a one-turn
//!   `y` approval would otherwise survive inside the job for as long as it runs,
//!   which is not what the user answered;
//! - every job is killed after [`BACKGROUND_TTL`] (45 min). Past that the model is
//!   told to hand the command to the user rather than invent a way around it.
//!
//! Output is a bounded tail per stream; the tool requires a `.log`/`.txt` path so
//! the *full* output is on disk where the model can `read_file` it later instead
//! of relying on what a poll happened to catch.

use super::*;

use std::cell::RefCell;
use std::io::Write;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// How long a background job may run. Past this it is killed and the model is
/// told to ask the user to run the command themselves: a job that long is a
/// decision for a human, not something to keep guessing at.
pub const BACKGROUND_TTL: Duration = Duration::from_secs(45 * 60);

/// Jobs one session may keep in flight. `crates/shells` allows 16 for the human's
/// own Ctrl-B shells; a model that could start as many would be a way to exhaust
/// the machine, and bwrap sets no memory or CPU ceiling of its own.
pub const MAX_BACKGROUND_JOBS: usize = 4;

/// How much of each stream a poll reports. The log file holds the rest.
const TAIL_BYTES: usize = 2_000;

/// When a `bash` call that asked for more than [`ESCALATE_AFTER`] of timeout is
/// moved to the background instead of being waited for.
///
/// The rule is deliberately conditional on the *requested* timeout. A default
/// `bash` call is bounded at 300 s and is expected to finish, so waiting is what
/// the model asked for; a call that says `timeout_secs: 1800` is announcing that
/// it expects to be slow, and that is exactly the call that should not hold the
/// turn for half an hour with no way out but Ctrl-C. Below this the user can still
/// press Ctrl-B, which is the explicit form of the same gesture.
pub const ESCALATE_AFTER: Duration = Duration::from_secs(120);

/// Whether a `bash` call should escalate on its own, and after how long.
///
/// Split out of the dispatcher because it is a rule, not plumbing: it is the only
/// place that decides a call is allowed to stop blocking a turn without anybody
/// pressing a key. A default call (`None`) is expected to finish and is waited for
/// in full — escalating it would silently turn every command into a job. Only an
/// explicit `timeout_secs` past [`ESCALATE_AFTER`] announces "this is slow" and
/// moves on its own.
pub fn escalation(requested_secs: Option<usize>) -> Option<Duration> {
    let requested = requested_secs.filter(|secs| *secs > 0)?;
    // The clamped value, so `timeout_secs: 99_999` behaves like the hour it will
    // actually be given rather than like an excuse to escalate differently.
    (sandbox::command_timeout(Some(requested)) > ESCALATE_AFTER).then_some(ESCALATE_AFTER)
}

/// The only extensions a job's log may use. Requiring one keeps the output
/// somewhere durable instead of only in the pipe buffers this module drains.
const LOG_EXTENSIONS: &[&str] = &["log", "txt"];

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
/// The same shape as `with_todo_owner` and for the same reason: tools run inside
/// `spawn_blocking`, so no session value can be borrowed from the caller, and a
/// registry keyed by nothing would let a sub-agent address the leader's jobs.
pub fn with_background_owner<R>(owner: Option<&str>, body: impl FnOnce() -> R) -> R {
    BackgroundOwnerGuard::around(owner, body)
}

/// The number of the *current* bounded wait, and the number a request aims at.
///
/// A counter rather than a boolean, because a boolean cannot say which call a
/// request was for. `in_flight` alone was not enough: the wrapped `bash` call's
/// `InFlight` is dropped only after it has handed the child over and reported, so
/// for that instant a request both looks deliverable and belongs to the *previous*
/// call — and a plain "set it true" then moves the next command before it has run
/// a single line. That is exactly what happened: `Ctrl-B` at the end of one turn
/// silently backgrounded the first command of the next.
///
/// So a request names its target. A wait owns one number for its whole life; a
/// request sets the number to the wait it is aiming at, and only that wait
/// consumes it.
fn hand_off_epoch() -> &'static AtomicU32 {
    static TARGET: OnceLock<AtomicU32> = OnceLock::new();
    TARGET.get_or_init(|| AtomicU32::new(0))
}

/// The last number handed out. **Never reset**, and that is the point: an epoch
/// has to stay unique for the process's lifetime, or clearing a request would
/// rewind the counter and the next call would reuse a number a stale request still
/// names. Two atomics rather than one, because "the current target" is reset and
/// "the last issued number" must not be.
fn epoch_counter() -> &'static AtomicU32 {
    static NEXT: OnceLock<AtomicU32> = OnceLock::new();
    NEXT.get_or_init(|| AtomicU32::new(0))
}

fn next_epoch() -> u32 {
    epoch_counter().fetch_add(1, Ordering::SeqCst) + 1
}

/// Asks the `bash` call that is running right now to move its command to the
/// background. Returns `false` when no such call is running, so a front end can
/// say so rather than swallowing the gesture.
///
/// The request is deliberately *not* scoped per session: it is a keystroke from
/// the human at the terminal, and the only bounded command in the process is the
/// one they are looking at.
pub fn request_hand_off() -> bool {
    // One critical section for both facts: reading the count and stamping the
    // epoch separately would let a call start in between, and the request would
    // then be aimed at a number that never ran. Not a deadlock: this is the only
    // scope that holds the count lock and touches the epoch.
    let in_flight = hand_offs_in_flight_current();
    if *in_flight == 0 {
        // Nothing to aim at, so return *without* recording anything. A keystroke
        // with no target is a no-op, not a wish held in escrow for the next call.
        return false;
    }
    // The *open* wait is the one to aim at: the last number issued under this lock
    // is exactly it. Asking for it here means a call cannot start in between and
    // take somebody else's request as its own.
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

/// Forgets a request nobody acted on — the command exited first. Called on the
/// way out of every bounded wait, so a stale request cannot move the *next*
/// `bash` call. Unconditional, because by then the caller knows its own epoch.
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

/// The count while it is held: a caller that reads it and then acts on it must
/// keep a call from starting in between, which is why `request_hand_off` keeps the
/// guard alive for both steps.
fn hand_offs_in_flight_current() -> MutexGuard<'static, usize> {
    in_flight_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Counts one bounded command for as long as it runs, so a request can tell
/// "there is a command to hand off" from "there is nothing to act on".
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
    /// Ended because the model called `background_kill`.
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
    /// The `.log`/`.txt` path the command was told to write to.
    log: String,
    command: String,
    child: Option<sandbox::SpawnedCommand>,
    started: Instant,
    state: State,
    /// The output a `bash` call had already buffered when it handed the command
    /// over. Adopted job only, and each buffer is drained at most once.
    ///
    /// Without this the first poll after a `Ctrl-B` would report only what was
    /// written *after* the hand-off, and the two minutes a build spent failing
    /// would vanish from the model's view — the one thing a hand-off must not
    /// lose. It is reported as a separate section rather than merged into "since
    /// last poll", because the gap between the two is the moment the user pressed
    /// the key.
    replayed: (Option<Arc<Mutex<Vec<u8>>>>, Option<Arc<Mutex<Vec<u8>>>>),
    /// What the archive thread drained since the last poll. `None` for a job whose
    /// command writes its own log (`background_exec`), which has no thread.
    ///
    /// Adopted jobs only: their output would otherwise be visible solely in the log,
    /// so a poll would report a random slice of what happened to be buffered.
    archived: (Option<Archive>, Option<Archive>),
    /// Why the job moved to the background, when it did not start there.
    adopted: Option<Adoption>,
    /// Whether its terminal status has already been announced to listeners.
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
    fn new(
        id: String,
        owner: String,
        command: &str,
        log: &str,
        child: sandbox::SpawnedCommand,
    ) -> Self {
        Self::with_details(Self {
            id,
            owner,
            log: log.to_string(),
            command: command.to_string(),
            child: Some(child),
            started: Instant::now(),
            state: State::Running,
            replayed: (None, None),
            archived: (None, None),
            adopted: None,
            notified: false,
        })
    }

    /// A job built from a command a `bash` call had already started.
    ///
    /// `started` is the *original* start, so the elapsed time and the TTL both
    /// cover the whole command: a build that ran two minutes before the hand-off
    /// does not get 45 more.
    fn adopted(
        id: String,
        owner: String,
        command: &str,
        log: &str,
        child: sandbox::SpawnedCommand,
        started: Instant,
        stdout: Arc<Mutex<Vec<u8>>>,
        stderr: Arc<Mutex<Vec<u8>>>,
        archived: (Archive, Archive),
        adopted: Adoption,
    ) -> Self {
        Self::with_details(Self {
            id,
            owner,
            log: log.to_string(),
            command: command.to_string(),
            child: Some(child),
            started,
            state: State::Running,
            replayed: (Some(stdout), Some(stderr)),
            archived: (Some(archived.0), Some(archived.1)),
            adopted: Some(adopted),
            notified: false,
        })
    }

    /// A job that died instantly must not read as running on the next poll, and
    /// every constructor has to say so — hence one place rather than two.
    fn with_details(mut job: Self) -> Self {
        if let Some(child) = job.child.as_mut()
            && let Ok(Some(status)) = child.child.try_wait()
        {
            job.state = State::Exited(status.code());
        }
        job
    }

    fn elapsed_label(&self) -> String {
        elapsed_label(self.started.elapsed())
    }

    /// The output written since the last poll. Taking is destructive: the buffers
    /// belong to the job, so a second poll must not report what this one took.
    ///
    /// For an adopted job this is the *only* consumer: the archive thread appends to
    /// the log and hands this one what it drained, so the model is shown everything
    /// and the file holds everything, without either the model seeing a byte twice
    /// or the file losing one.
    fn take_output(&mut self) -> (String, String) {
        match self.child.as_mut() {
            Some(child) => child.take_output(),
            None => (String::new(), String::new()),
        }
    }

    /// The output the archive thread has written to the log since the last poll.
    ///
    /// Read *after* [`take_output`](Self::take_output), which drains the buffers the
    /// thread copies from: taking both leaves the thread holding no bytes this poll
    /// did not already show.
    fn take_archived(&mut self) -> (String, String) {
        let take = |slot: &mut Option<Archive>| {
            slot.as_mut()
                .map(|share| {
                    let mut guard = share.lock().unwrap_or_else(|p| p.into_inner());
                    String::from_utf8_lossy(&std::mem::take(&mut *guard)).to_string()
                })
                .unwrap_or_default()
        };
        (take(&mut self.archived.0), take(&mut self.archived.1))
    }

    /// The output the adopting `bash` call had buffered before it let go. Each
    /// buffer is taken once: on the next poll the readers have already appended to
    /// the same `Vec`, and `take_output` reports the union, so a second replay
    /// would show the same bytes twice.
    ///
    /// **It must be consulted before `take_output`, and the two must not be
    /// presented as equal windows.** The two reader threads keep appending to
    /// these very `Vec`s from the instant the hand-off returns, so anything written
    /// between "the call let go" and "the model polled" is already in the buffer by
    /// the time the first poll runs. Taking that first (the previous order) moved
    /// the whole window into "since last poll" and left the `before hand-off`
    /// section empty — every time, for any command that printed while it ran, which
    /// is exactly the output the section exists to preserve. Hence: snapshot the
    /// replay *first*, render it *last*.
    fn take_replayed(&mut self) -> (String, String) {
        let take = |slot: &mut Option<Arc<Mutex<Vec<u8>>>>| {
            slot.take()
                .and_then(|buffer| {
                    buffer
                        .lock()
                        .ok()
                        .map(|mut guard| std::mem::take(&mut *guard))
                })
                .map(|bytes| String::from_utf8_lossy(&bytes).to_string())
                .unwrap_or_default()
        };
        (take(&mut self.replayed.0), take(&mut self.replayed.1))
    }

    /// Reports the replay as the first poll's "before hand-off" section, or says it
    /// is already in the log.
    ///
    /// The replay buffers are the *live* ones the reader threads fill, so by the
    /// time a model polls, the archive thread may already have drained them into the
    /// log and the `Vec`s are empty. That is not a loss — the bytes are on disk under
    /// the section's title — but it must not be reported as "no output".
    fn replay_or_log_note(&self, replayed: &(String, String)) -> String {
        if !replayed.0.trim().is_empty() || !replayed.1.trim().is_empty() {
            return String::new();
        }
        if self.replayed.0.is_none() && self.replayed.1.is_none() {
            // Already consumed by an earlier poll, and reported then.
            return String::new();
        }
        "- (collected before the hand-off; already at the top of the log above)".to_string()
    }

    /// Appends the replay snapshot to the log, once, at adoption.
    ///
    /// The report names this file immediately, so it must exist then; and a model
    /// that never polls (the job exits during the turn) must still find the output
    /// the `bash` call had already collected.
    fn archive_replay(&mut self) {
        let peek = |slot: &Option<Arc<Mutex<Vec<u8>>>>| {
            slot.as_ref()
                .and_then(|buffer| buffer.lock().ok())
                .map(|guard| String::from_utf8_lossy(&guard).to_string())
                .unwrap_or_default()
        };
        let stdout = peek(&self.replayed.0);
        let stderr = peek(&self.replayed.1);
        append_to_log(&self.log, &stdout, &stderr);
    }

    fn stop(&mut self, state: State) {
        if let Some(child) = self.child.as_mut() {
            child.kill();
        }
        self.state = state;
    }

    /// The one-line row the session listing prints.
    fn summary_line(&self) -> String {
        format!(
            "- {} {} after {} — `{}` → {}\n",
            self.id,
            self.state.label(),
            self.elapsed_label(),
            self.command,
            self.log
        )
    }
}

/// Every job this process has started, keyed by nothing but its owner field.
struct Jobs(Vec<Job>);

impl Jobs {
    fn push(&mut self, job: Job) {
        self.0.push(job);
    }

    fn running_count(&self, owner: &str) -> usize {
        self.0
            .iter()
            .filter(|job| job.owner == owner && job.state.is_running())
            .count()
    }

    fn for_owner(&self, owner: &str) -> Vec<&Job> {
        self.0.iter().filter(|job| job.owner == owner).collect()
    }

    fn ids_for(&self, owner: &str) -> Vec<String> {
        self.for_owner(owner)
            .into_iter()
            .map(|job| job.id.clone())
            .collect()
    }

    fn position(&self, id: &str, owner: &str) -> Option<usize> {
        self.0
            .iter()
            .position(|job| job.owner == owner && job.id == id)
    }

    fn get_mut(&mut self, id: &str, owner: &str) -> Option<&mut Job> {
        let index = self.position(id, owner)?;
        self.0.get_mut(index)
    }

    /// Adds a still-unnamed job, then gives it the id after the push.
    ///
    /// The id is a registry-wide counter, so it cannot be known before the job is
    /// in the list without a second lock; and the counter must not be advanced for
    /// a job that is refused (the concurrency limit), or `bg1` would go missing
    /// every time a fifth job was attempted. Hence a reserved empty id.
    fn push_unnamed(&mut self, job: Job) {
        self.0.push(job);
    }

    /// Names the job just added by `id`.
    fn name_last(&mut self, id: &str) {
        if let Some(job) = self.0.last_mut() {
            job.id = id.to_string();
        }
    }

    /// A `.log` path for an adopted job. A `bash` call has no log argument, so the
    /// path is derived here rather than demanded from a command line that was
    /// written before anyone knew it would be backgrounded.
    fn derived_log(id: &str) -> String {
        job_log_path(id)
    }

    /// Reaps whatever finished and kills whatever outlived the TTL.
    ///
    /// Called at the top of every `background_*` call, so no thread is needed to
    /// notice an exit: the model polls every few minutes and that poll is the
    /// clock. Output is deliberately *not* drained here — the next poll reports
    /// it, so the final output of a job is never thrown away by the reap that
    /// noticed the exit.
    fn reap(&mut self) {
        for job in self.0.iter_mut() {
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

    /// Drops every job belonging to a session, killing the running ones. Wired to
    /// the TUI's `/new` and session switch for the same reason `TodoApi::clear`
    /// is: a job started in one session must not answer a poll in another.
    fn clear_owner(&mut self, owner: &str) {
        for job in self.0.iter_mut() {
            if job.owner == owner && job.state.is_running() {
                job.stop(State::Killed);
            }
        }
        self.0.retain(|job| job.owner != owner);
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

fn notify_finished(jobs: &mut Jobs) {
    let listener = job_listener_slot()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    let Some(listener) = listener else {
        return;
    };
    for job in &mut jobs.0 {
        if job.notified || job.state.is_running() {
            continue;
        }
        job.notified = true;
        let message = format!(
            "Background job {} finished: {} — `{}`. Full output: {}",
            job.id,
            job.state.label(),
            job.command,
            job.log
        );
        listener(message);
    }
}

fn jobs_slot() -> &'static Mutex<Jobs> {
    static JOBS: OnceLock<Mutex<Jobs>> = OnceLock::new();
    JOBS.get_or_init(|| {
        start_completion_monitor();
        Mutex::new(Jobs(Vec::new()))
    })
}

fn start_completion_monitor() {
    static MONITOR: OnceLock<()> = OnceLock::new();
    MONITOR.get_or_init(|| {
        std::thread::spawn(|| {
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let mut jobs = lock_jobs();
                jobs.reap();
                notify_finished(&mut jobs);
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
/// `next_id` restarts at `bg1` in every process, so a path built from the id alone
/// is the *same file* for two harnesses running at once — a second one appended
/// its job's output into the first one's log, which made a fixture assertion read
/// another process's output. Not hypothetical: it happened between a conversation
/// and a test run in the same temp directory. The pid is the cheapest unique name;
/// the file is a log, not a protocol, so it only has to be unlikely to collide.
fn process_tag() -> u32 {
    static TAG: OnceLock<u32> = OnceLock::new();
    *TAG.get_or_init(std::process::id)
}

fn is_log_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    LOG_EXTENSIONS
        .iter()
        .any(|extension| lower.ends_with(&format!(".{extension}")))
}

/// Managed `.log` path for an explicitly backgrounded command.
pub fn managed_log_path() -> String {
    static NEXT_MANAGED_LOG: AtomicUsize = AtomicUsize::new(1);
    let id = NEXT_MANAGED_LOG.fetch_add(1, Ordering::Relaxed);
    job_log_path(&format!("auto{id}"))
}

/// Where a background job's output goes. It lands in the temp directory, which is
/// bound read-write into every sandbox, so the model can read it afterwards.
fn job_log_path(id: &str) -> String {
    let dir = std::env::temp_dir();
    dir.join(format!("my-rust-harness-{}-{id}.log", process_tag()))
        .to_string_lossy()
        .to_string()
}

/// Appends one destined-for-the-model chunk to a job's log file.
///
/// An adopted command cannot log for itself: it was started with its output going
/// to a pipe, before anyone knew it would be backgrounded. So the file the poll
/// report names is written here, or it exists with nothing in it — and a report
/// pointing at an empty file is worse than no path, because the model is told to
/// `read_file` it.
///
/// Deliberately not `File::create`: the replay snapshot is appended first, so a
/// truncating open would throw it away and the log would start after the hand-off.
fn append_to_log(path: &str, stdout: &str, stderr: &str) {
    if stdout.trim().is_empty() && stderr.trim().is_empty() {
        return;
    }
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    else {
        return;
    };
    let _ = file.write_all(stdout.as_bytes());
    if !stderr.trim().is_empty() {
        let _ = file.write_all(stderr.as_bytes());
    }
    let _ = file.flush();
}

/// The share of an adopted job's output that no poll has shown yet.
///
/// The archive thread writes every chunk to the log *and* leaves it here, so a
/// poll can report what reached the file between two of its own visits instead of
/// only what happened to be in the buffer at that instant.
type Archive = Arc<Mutex<Vec<u8>>>;

/// Copies an adopted job's two streams into its log as they are produced, and
/// shares a copy with the next poll.
///
/// The command cannot do it — it was started with its output going to a pipe — and
/// a poll cannot be the only writer: a model that never polls would leave the log
/// missing everything after adoption, while the report it was handed says the full
/// output is in that file. Here the log stays current whether or not anyone polls.
///
/// This thread is the only consumer of the pipes' buffers; polls take from the
/// [`Archive`] shares instead. That keeps it honest in both directions: nothing is
/// lost, because only this thread takes from the buffers; and nothing is shown
/// twice, because a poll empties the share it reads and this thread only adds what
/// it drained after that poll ran.
fn spawn_archiver(
    log: &str,
    stdout: Arc<Mutex<Vec<u8>>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    readers: Arc<AtomicUsize>,
) -> Option<(Archive, Archive)> {
    // Prove the path is writable before the report names it, so the message can stop
    // promising a file that cannot exist.
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .ok()?;
    let out_share: Archive = Arc::new(Mutex::new(Vec::new()));
    let err_share: Archive = Arc::new(Mutex::new(Vec::new()));
    let (path, out_copy, err_copy) = (
        log.to_string(),
        Arc::clone(&out_share),
        Arc::clone(&err_share),
    );
    std::thread::spawn(move || {
        loop {
            let mut drained = (String::new(), String::new());
            for (index, (buffer, share)) in [(&stdout, &out_copy), (&stderr, &err_copy)]
                .into_iter()
                .enumerate()
            {
                if let Ok(mut bytes) = buffer.lock()
                    && !bytes.is_empty()
                {
                    let taken = std::mem::take(&mut *bytes);
                    let text = String::from_utf8_lossy(&taken).to_string();
                    if let Ok(mut pending) = share.lock() {
                        pending.extend_from_slice(&taken);
                    }
                    if index == 0 {
                        drained.0 = text;
                    } else {
                        drained.1 = text;
                    }
                }
            }
            append_to_log(&path, &drained.0, &drained.1);
            if readers.load(Ordering::SeqCst) == 0 {
                // Both pipes hit EOF, so the pass above was the last one and the log
                // is complete: the thread stops instead of lingering for the TTL.
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    });
    Some((out_share, err_share))
}

/// Runs a `bash` command, waiting for it, unless it should be handed off.
///
/// The three ways a `bash` call can end up owning a background job instead of an
/// answer:
///
/// - `escalate_after` is `Some(window)` and the command is still running after it.
///   Used for a call that asked for a long timeout: an explicit "this will take a
///   while" is exactly what should not hold a turn, and waiting for it is what
///   leaves the user with no escape but Ctrl-C.
/// - the front end calls [`request_hand_off`] (Ctrl-B in the TUI) while it runs.
/// - neither, and it finishes — the historical behaviour, and still the common
///   case.
///
/// The command keeps the sandbox it started with, so a hand-off cannot widen it:
/// bwrap fixed the mounts and the network namespace at `exec`, and this call
/// never rebuilds them. What it *does* do is outlive the turn that approved a
/// one-turn `y` — the job then keeps a grant the user granted for one turn. That
/// is a deliberate, narrow trade (the same command was already running in it, and
/// the alternative is losing the work) and it is why the report says so out loud
/// rather than leaving it implicit.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn validate_workdir(workdir: &str) -> Result<String, String> {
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
    let grants = sandbox::access_grants();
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
            "bash: workdir '{}' is outside the launch directory and writable grants; call request_access with write access first",
            path.display()
        ));
    }
    Ok(path.to_string_lossy().to_string())
}

pub fn run_bash(command: &str, deadline: Instant, escalate_after: Option<Duration>) -> String {
    run_bash_in(command, deadline, escalate_after, "")
}

pub fn run_bash_in(
    command: &str,
    deadline: Instant,
    escalate_after: Option<Duration>,
    workdir: &str,
) -> String {
    let workdir = match validate_workdir(workdir) {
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
    let mut sandboxed = match sandbox::SandboxedCommand::new("bash", &["-c", &command]) {
        Ok(sandboxed) => sandboxed,
        Err(error) => return format!("[tool error: bash] {error}"),
    };
    if !workdir.is_empty() {
        sandboxed.set_workdir(std::path::Path::new(&workdir));
    }

    let ended = sandboxed.run_or_hand_off(deadline, || {
        if hand_off_requested(epoch) {
            return true;
        }
        escalate_after.is_some_and(|window| started.elapsed() >= window)
    });
    // Whatever happened, this request is spent: leaving it recorded would hand the
    // *next* `bash` call to the background before it had started. Cleared before the
    // in-flight count drops, so there is no instant where a request looks
    // deliverable and belongs to somebody else.
    let requested = hand_off_requested(epoch);
    clear_hand_off_request();
    drop(_in_flight);

    match ended {
        Ok(sandbox::Ended::Finished(output)) => {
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
            let log = Jobs::derived_log(&id);
            // The archive thread starts before the job is registered, so the log is
            // already current when the report below names it. A path that cannot be
            // opened means no thread: the poll report then says so rather than telling
            // the model to read a file that is not being written.
            let archived = spawn_archiver(
                &log,
                Arc::clone(&stdout),
                Arc::clone(&stderr),
                Arc::clone(&readers),
            );
            let (out_share, err_share) = archived.clone().unwrap_or_default();
            {
                let mut jobs = lock_jobs();
                jobs.push_unnamed(Job::adopted(
                    String::new(),
                    BackgroundOwnerGuard::current(),
                    command.trim(),
                    &log,
                    child,
                    started,
                    stdout,
                    stderr,
                    (out_share, err_share),
                    reason,
                ));
                // The id is what `name_last` needed; formatting it from the same
                // counter keeps `bgN` monotonic across adopted and started jobs.
                jobs.name_last(&id);
                // The report below is about to name this file, so it has to hold what
                // the call already collected before the model can look. Losing that
                // would defeat the point of the replay.
                if let Some(job) = jobs.0.last_mut() {
                    job.archive_replay();
                }
            }
            let mut report = format!(
                "[tool result: bash] {}\n{}",
                reason.reason(),
                hand_off_message(&id, &log, archived.is_some())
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
/// exists on the host but not inside the sandbox. Without this note the model
/// reports the file as missing instead of calling `request_access` for its
/// directory, which is the one action that makes it visible.
fn masked_path_hint(report: String, masked_home: &[String]) -> String {
    if masked_home.is_empty()
        || !(report.contains("No such file or directory") || report.contains("command not found"))
    {
        return report;
    }
    format!(
        "{report}\n\n[Harness hint] The sandbox hides the home directory ({}); a path that \
         exists on the host can fail with 'No such file or directory' in bash. If the path is \
         outside the launch directory and /tmp, call request_access with its directory (and \
         read or write access) so the user can grant it.",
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
/// This text is the whole feature from the model's point of view: it has to learn
/// the id, that the command is *still running*, and that it may now do something
/// else — otherwise its next move is to call `bash` again and start the command a
/// second time.
pub fn hand_off_message(id: &str, log: &str, logged: bool) -> String {
    let output = if logged {
        format!(
            "- the output printed before the hand-off is in the first poll's `before hand-off` \
			 section; everything the job prints is also appended to {log} as it is produced, so \
			 `read_file` that path once the job is done instead of re-running it"
        )
    } else {
        format!(
            "- the output printed before the hand-off is in the first poll's `before hand-off` \
			 section; {log} could not be opened, so poll before the tail is lost"
        )
    };
    format!(
        "this command is STILL RUNNING as background job {id}; it was not killed and did not restart.\n\
		 - do not run it again\n\
		 - carry on with something else: reading files, writing code, or docs\n\
		 - poll with background_poll {{\"id\":\"{id}\"}} every few minutes, not in a tight loop\n\
		 {output}\n\
		 - stop it with background_kill {{\"id\":\"{id}\"}}; it is killed after {} min by itself, \
		 and it cannot outlive this harness",
        BACKGROUND_TTL.as_secs() / 60
    )
}

/// Keeps the last `max` chars of `text`, on a char boundary.
fn tail_chars(text: &str, max: usize) -> &str {
    if text.chars().count() <= max {
        return text;
    }
    let cut = text
        .char_indices()
        .rev()
        .nth(max - 1)
        .map_or(0, |(index, _)| index);
    &text[cut..]
}

/// `1m 03s`-style elapsed time.
fn elapsed_label(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    }
}

/// The streams a job has produced since the last poll, as report sections.
fn output_sections(mut report: String, stdout: &str, stderr: &str, label: &str) -> String {
    let stdout_tail = tail_chars(stdout.trim(), TAIL_BYTES);
    let stderr_tail = tail_chars(stderr.trim(), TAIL_BYTES);
    if !stdout_tail.is_empty() {
        report.push_str(&format!("\n[{label} stdout]\n{stdout_tail}\n"));
    }
    if !stderr_tail.is_empty() {
        report.push_str(&format!("\n[{label} stderr]\n{stderr_tail}\n"));
    }
    report
}

/// Starts `command` in the background and returns the id.
pub fn start(command: &str, log: &str) -> Result<String, String> {
    start_in(command, log, "")
}

pub fn start_in(command: &str, log: &str, workdir: &str) -> Result<String, String> {
    let command = command.trim();
    if command.is_empty() {
        return Err("background_exec: 'command' must not be empty".to_string());
    }
    let workdir = validate_workdir(workdir)?;
    let command = if workdir.is_empty() {
        command.to_string()
    } else {
        format!("cd -- {} && {{ {command}; }}", shell_quote(&workdir))
    };
    if command.is_empty() {
        return Err("background_exec: 'command' must not be empty".to_string());
    }
    let log = log.trim();
    if log.is_empty() || !is_log_path(log) {
        return Err(format!(
            "background_exec: 'log' must end in .log or .txt, got '{log}'. \
			 Redirect the command's output there (`command >> {log} 2>&1`) so the full output is \
			 on disk: a poll reports only the last {TAIL_BYTES} chars of each stream."
        ));
    }

    // Only grants that survive this turn. A one-turn approval is enough for
    // `bash`, which finishes inside the turn, but a job keeps its bwrap mounts
    // and network namespace for as long as it runs.
    let (installed, persistent) = sandbox::access_grants_with_persistence();
    let transient: Vec<&str> = installed
        .iter()
        .filter(|grant| !persistent.iter().any(|kept| kept.covers(grant)))
        .map(|grant| {
            if grant.network {
                "the network"
            } else {
                grant.path.as_str()
            }
        })
        .collect();
    if !transient.is_empty() {
        return Err(format!(
            "background_exec: these were granted for this turn only, and a background job outlives \
			 the turn whose approval it used: {}. Ask the user for session or project access \
			 (`request_access` with the same path), or run the command in the foreground with bash.",
            transient.join(", ")
        ));
    }

    let owner = BackgroundOwnerGuard::current();
    {
        let mut jobs = lock_jobs();
        jobs.reap();
        notify_finished(&mut jobs);
        let running = jobs.running_count(&owner);
        if running >= MAX_BACKGROUND_JOBS {
            return Err(format!(
                "background_exec: {running} background jobs already running (limit \
				 {MAX_BACKGROUND_JOBS}). Poll one with background_poll, stop one with background_kill, \
				 or run this one in the foreground with bash."
            ));
        }
    }

    // Capture the command's complete output in the managed log as well as in the
    // job's bounded in-memory stream. Quote the path because callers may supply
    // spaces or shell metacharacters.
    let shell_quote = |value: &str| format!("'{}'", value.replace('\'', "'\\''"));
    let logged_command = format!("{{ {command}; }} >> {} 2>&1", shell_quote(log));
    let mut sandboxed = sandbox::SandboxedCommand::new("bash", &["-c", &logged_command])
        .map_err(|error| format!("background_exec: the sandbox is unavailable: {error}"))?;
    if !workdir.is_empty() {
        sandboxed.set_workdir(std::path::Path::new(&workdir));
    }
    let child = sandboxed
        .spawn_output()
        .map_err(|error| format!("background_exec: could not start `{command}`: {error}"))?;

    let id = next_id();
    let mut jobs = lock_jobs();
    jobs.push(Job::new(id.clone(), owner, &command, log, child));
    Ok(id)
}

/// What `background_exec` tells the model. It is written for the moment of use:
/// the id, the log, how often to poll, and the limit.
pub fn started_message(id: &str, log: &str) -> String {
    format!(
        "background job {id} started; this call did not wait for it.\n\
		 - log: {log} (complete stdout/stderr is captured here; read it with read_file)\n\
		 - poll with background_poll {{\"id\":\"{id}\"}} every 5-10 minutes, not in a tight loop, \
		 and do other work in between\n\
		 - it is killed after {} min; if the command needs longer, stop it and tell the user to run \
		 it themselves\n\
		 - it dies when the harness exits, and it sees the same sandbox as bash: no network, no \
		 $HOME, no secrets",
        BACKGROUND_TTL.as_secs() / 60
    )
}

fn unknown_id(tool: &str, id: &str, jobs: &Jobs, owner: &str) -> String {
    let known = jobs.ids_for(owner);
    if known.is_empty() {
        format!(
            "{tool}: no job '{id}'; this session has no background jobs (call background_exec first)"
        )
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
    pub command: String,
    pub status: String,
    pub log: String,
}

pub fn list_jobs() -> Vec<BackgroundJobView> {
    list_jobs_for(&BackgroundOwnerGuard::current())
}

pub fn list_jobs_for(owner: &str) -> Vec<BackgroundJobView> {
    let mut jobs = lock_jobs();
    jobs.reap();
    notify_finished(&mut jobs);
    jobs.for_owner(owner)
        .into_iter()
        .map(|job| BackgroundJobView {
            id: job.id.clone(),
            command: job.command.clone(),
            status: job.state.label(),
            log: job.log.clone(),
        })
        .collect()
}

/// Reports one job, or every job in this session when `id` is empty.
///
/// A poll is also what advances the job's state, so the report always reflects an
/// exit that has already happened rather than one the next call will notice.
pub fn poll(id: &str) -> Result<String, String> {
    let owner = BackgroundOwnerGuard::current();
    let id = id.trim();
    let mut jobs = lock_jobs();
    jobs.reap();
    notify_finished(&mut jobs);

    if id.is_empty() {
        let visible = jobs.for_owner(&owner);
        if visible.is_empty() {
            return Ok("No background jobs in this session.".to_string());
        }
        let mut report = String::from("Background jobs in this session:\n");
        for job in visible {
            report.push_str(&job.summary_line());
        }
        return Ok(report);
    }

    let Some(job) = jobs.get_mut(id, &owner) else {
        return Err(unknown_id("background_poll", id, &jobs, &owner));
    };

    // Order matters. `take_replayed` first: the replay is a snapshot of what the
    // call had collected, and the reader threads have been appending to the same
    // buffers since. Then `take_output` drains those buffers, and only then is the
    // archive share read — the archive thread copies *after* this poll, so what it
    // hands over is exactly the output between the previous poll and this one. See
    // `take_replayed` and `spawn_archiver`.
    let (replayed_out, replayed_err) = job.take_replayed();
    let (stdout, stderr) = job.take_output();
    let (archived_out, archived_err) = job.take_archived();
    let mut report = format!(
        "{} {} after {} (limit {}m)\n`{}`\nlog: {}\n",
        job.id,
        job.state.label(),
        job.elapsed_label(),
        BACKGROUND_TTL.as_secs() / 60,
        job.command,
        job.log
    );
    if let Some(adopted) = job.adopted {
        report.push_str(&format!("{}\n", adopted.reason()));
    }
    // "since last poll" is first because it is the later window, and the replay is
    // labelled as its own window rather than merged: the gap between them is the
    // moment the user pressed the key.
    report = output_sections(
        report,
        &format!("{archived_out}{stdout}"),
        &format!("{archived_err}{stderr}"),
        "since last poll",
    );
    report = output_sections(
        report,
        &replayed_out,
        &replayed_err,
        "before hand-off (and up to this poll)",
    );
    let note = job.replay_or_log_note(&(replayed_out.clone(), replayed_err.clone()));
    if !note.is_empty() {
        report.push_str(&format!("\n[{note}]\n"));
    }
    let saw_nothing = stdout.trim().is_empty()
        && stderr.trim().is_empty()
        && archived_out.trim().is_empty()
        && archived_err.trim().is_empty()
        && replayed_out.trim().is_empty()
        && replayed_err.trim().is_empty();
    if saw_nothing && job.state.is_running() {
        report.push_str("\n(no new output; the full log is at the path above)\n");
    }
    if job.state == State::Expired {
        report.push_str(&format!(
			"\n[stopped at the {}m limit] This job is killed and cannot be resumed. If it can finish \
			 sooner, run it in the foreground with `bash` and a `timeout_secs`; otherwise give the \
			 user the command and the log path and ask them to run it.",
			BACKGROUND_TTL.as_secs() / 60
		));
    }
    Ok(report)
}

/// Kills one job's process group and reports what it had produced.
pub fn kill(id: &str) -> Result<String, String> {
    let owner = BackgroundOwnerGuard::current();
    let id = id.trim();
    let mut jobs = lock_jobs();
    jobs.reap();
    notify_finished(&mut jobs);

    let Some(job) = jobs.get_mut(id, &owner) else {
        return Err(unknown_id("background_kill", id, &jobs, &owner));
    };
    let was_running = job.state.is_running();
    let (stdout, stderr) = job.take_output();
    if was_running {
        job.stop(State::Killed);
    }

    let report = format!("{} {}\n", job.id, job.state.label());
    Ok(output_sections(report, &stdout, &stderr, "last"))
}

/// Drops every job belonging to a session, killing the running ones.
pub fn clear_session(owner: &str) {
    lock_jobs().clear_owner(owner);
}

/// The ids this session may address, newest last. Used by the tests and by
/// `clear_session` callers that want to report what they dropped.
pub fn session_ids(owner: &str) -> Vec<String> {
    lock_jobs().ids_for(owner)
}

/// Which tools the shell policy treats as running a command line.
///
/// The two arms live in `chat::turn::policy` (`action_for_tool` and
/// `command_for_tool`), which this crate cannot call. This is the invariant they
/// must satisfy, stated once so a future edit that drops the `background_exec`
/// arm — and silently stops applying `deny_command` to jobs — has something to
/// fail against. `crates/chat`'s
/// `background_exec_is_checked_as_a_command_like_bash` is the real test.
#[cfg(test)]
pub fn checked_as_command(tool_name: &str, command: &str) -> bool {
    matches!(tool_name, "bash" | "background_exec")
        && matches!(command.split_whitespace().next(), Some("sed"))
}
