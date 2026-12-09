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
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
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
			Self::Expired => format!("killed after the {} min limit", BACKGROUND_TTL.as_secs() / 60),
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
}

impl Job {
	fn new(id: String, owner: String, command: &str, log: &str, child: sandbox::SpawnedCommand) -> Self {
		let mut job = Self {
			id,
			owner,
			log: log.to_string(),
			command: command.to_string(),
			child: Some(child),
			started: Instant::now(),
			state: State::Running,
		};
		// A job that died instantly must not read as running on the next poll.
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
	fn take_output(&mut self) -> (String, String) {
		match self.child.as_mut() {
			Some(child) => child.take_output(),
			None => (String::new(), String::new()),
		}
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

fn jobs_slot() -> &'static Mutex<Jobs> {
	static JOBS: OnceLock<Mutex<Jobs>> = OnceLock::new();
	JOBS.get_or_init(|| Mutex::new(Jobs(Vec::new())))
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

fn is_log_path(path: &str) -> bool {
	let lower = path.to_ascii_lowercase();
	LOG_EXTENSIONS
		.iter()
		.any(|extension| lower.ends_with(&format!(".{extension}")))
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
	let command = command.trim();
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
		.map(|grant| if grant.network { "the network" } else { grant.path.as_str() })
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
		let running = jobs.running_count(&owner);
		if running >= MAX_BACKGROUND_JOBS {
			return Err(format!(
				"background_exec: {running} background jobs already running (limit \
				 {MAX_BACKGROUND_JOBS}). Poll one with background_poll, stop one with background_kill, \
				 or run this one in the foreground with bash."
			));
		}
	}

	// Same constructor `bash` uses, so the bwrap argv cannot drift between a
	// bounded call and an unbounded one.
	let mut sandboxed = sandbox::SandboxedCommand::new("bash", &["-c", command])
		.map_err(|error| format!("background_exec: the sandbox is unavailable: {error}"))?;
	let child = sandboxed
		.spawn_output()
		.map_err(|error| format!("background_exec: could not start `{command}`: {error}"))?;

	let id = next_id();
	lock_jobs().push(Job::new(id.clone(), owner, command, log, child));
	Ok(id)
}

/// What `background_exec` tells the model. It is written for the moment of use:
/// the id, the log, how often to poll, and the limit.
pub fn started_message(id: &str, log: &str) -> String {
	format!(
		"background job {id} started; this call did not wait for it.\n\
		 - log: {log} (write the command's output there, then read it with read_file)\n\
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
		format!("{tool}: no job '{id}'; this session has no background jobs (call background_exec first)")
	} else {
		format!(
			"{tool}: no job '{id}' in this session; known ids: {}",
			known.join(", ")
		)
	}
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

	let (stdout, stderr) = job.take_output();
	let mut report = format!(
		"{} {} after {} (limit {}m)\n`{}`\nlog: {}\n",
		job.id,
		job.state.label(),
		job.elapsed_label(),
		BACKGROUND_TTL.as_secs() / 60,
		job.command,
		job.log
	);
	report = output_sections(report, &stdout, &stderr, "since last poll");
	if stdout.trim().is_empty() && stderr.trim().is_empty() && job.state.is_running() {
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