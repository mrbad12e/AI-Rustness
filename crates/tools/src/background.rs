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

/// Runs `body` with `background_*` tools scoped to the session `owner`.
///
/// The same shape as `with_todo_owner` and for the same reason: tools run inside
/// `spawn_blocking`, so no session value can be borrowed from the caller, and a
/// registry keyed by nothing would let a sub-agent address the leader's jobs.
pub fn with_background_owner<R>(owner: Option<&str>, body: impl FnOnce() -> R) -> R {
	struct Reset(Option<String>);
	impl Drop for Reset {
		fn drop(&mut self) {
			BACKGROUND_OWNER.with(|cell| *cell.borrow_mut() = self.0.take());
		}
	}

	let previous = BACKGROUND_OWNER.with(|cell| cell.borrow().clone());
	BACKGROUND_OWNER.with(|cell| *cell.borrow_mut() = owner.map(str::to_string));
	let _reset = Reset(previous);
	body()
}

/// The owner a call belongs to. Empty means "no scope", which keeps a direct
/// caller and the tests on one shared list.
fn owner() -> String {
	BACKGROUND_OWNER
		.with(|cell| cell.borrow().clone())
		.unwrap_or_default()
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
}

fn jobs_slot() -> &'static Mutex<Vec<Job>> {
	static JOBS: OnceLock<Mutex<Vec<Job>>> = OnceLock::new();
	JOBS.get_or_init(|| Mutex::new(Vec::new()))
}

fn lock_jobs() -> MutexGuard<'static, Vec<Job>> {
	jobs_slot()
		.lock()
		.unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn next_id() -> String {
	static NEXT: AtomicU32 = AtomicU32::new(0);
	format!("bg{}", NEXT.fetch_add(1, Ordering::SeqCst) + 1)
}

/// Reaps whatever finished and kills whatever outlived the TTL.
///
/// Called at the top of every `background_*` call, so no thread is needed to
/// notice an exit: the model polls every few minutes and that poll is the clock.
/// Output is deliberately *not* drained here — the next poll reports it, so the
/// final output of a job is never thrown away by the reap that noticed the exit.
fn reap() {
	let mut jobs = lock_jobs();
	for job in jobs.iter_mut() {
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

fn active_count(jobs: &[Job], owner: &str) -> usize {
	jobs.iter()
		.filter(|job| job.owner == owner && job.state.is_running())
		.count()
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

	reap();
	let owner = owner();
	let running = active_count(&lock_jobs(), &owner);
	if running >= MAX_BACKGROUND_JOBS {
		return Err(format!(
			"background_exec: {running} background jobs already running (limit \
			 {MAX_BACKGROUND_JOBS}). Poll one with background_poll, stop one with background_kill, \
			 or run this one in the foreground with bash."
		));
	}

	// Same constructor `bash` uses, so the bwrap argv cannot drift between a
	// bounded call and an unbounded one.
	let mut sandboxed = sandbox::SandboxedCommand::new("bash", &["-c", command])
		.map_err(|error| format!("background_exec: the sandbox is unavailable: {error}"))?;
	let child = sandboxed
		.spawn_output()
		.map_err(|error| format!("background_exec: could not start `{command}`: {error}"))?;

	let id = next_id();
	let mut job = Job {
		id: id.clone(),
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
	lock_jobs().push(job);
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

fn locate(jobs: &[Job], id: &str, owner: &str) -> Option<usize> {
	jobs.iter()
		.position(|job| job.owner == owner && job.id == id)
}

fn unknown_id(tool: &str, id: &str, jobs: &[Job], owner: &str) -> String {
	let known: Vec<&str> = jobs
		.iter()
		.filter(|job| job.owner == owner)
		.map(|job| job.id.as_str())
		.collect();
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
	reap();
	let owner = owner();
	let mut jobs = lock_jobs();
	let id = id.trim();

	if id.is_empty() {
		let visible: Vec<&Job> = jobs.iter().filter(|job| job.owner == owner).collect();
		if visible.is_empty() {
			return Ok("No background jobs in this session.".to_string());
		}
		let mut report = String::from("Background jobs in this session:\n");
		for job in visible {
			report.push_str(&format!(
				"- {} {} after {} — `{}` → {}\n",
				job.id,
				job.state.label(),
				elapsed_label(job.started.elapsed()),
				job.command,
				job.log
			));
		}
		return Ok(report);
	}

	let Some(index) = locate(&jobs, id, &owner) else {
		return Err(unknown_id("background_poll", id, &jobs, &owner));
	};

	// Drain under the lock: the buffers belong to the job, and a second poll would
	// otherwise report output this one already took.
	let job = &mut jobs[index];
	let (stdout, stderr) = match job.child.as_mut() {
		Some(child) => child.take_output(),
		None => (String::new(), String::new()),
	};
	let mut report = format!(
		"{} {} after {} (limit {}m)\n`{}`\nlog: {}\n",
		job.id,
		job.state.label(),
		elapsed_label(job.started.elapsed()),
		BACKGROUND_TTL.as_secs() / 60,
		job.command,
		job.log
	);
	let stdout_tail = tail_chars(stdout.trim(), TAIL_BYTES);
	let stderr_tail = tail_chars(stderr.trim(), TAIL_BYTES);
	if !stdout_tail.is_empty() {
		report.push_str(&format!("\n[stdout since last poll]\n{stdout_tail}\n"));
	}
	if !stderr_tail.is_empty() {
		report.push_str(&format!("\n[stderr since last poll]\n{stderr_tail}\n"));
	}
	if stdout_tail.is_empty() && stderr_tail.is_empty() && job.state.is_running() {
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
	reap();
	let owner = owner();
	let mut jobs = lock_jobs();
	let id = id.trim();
	let Some(index) = locate(&jobs, id, &owner) else {
		return Err(unknown_id("background_kill", id, &jobs, &owner));
	};
	let job = &mut jobs[index];
	let was_running = job.state.is_running();
	let (stdout, stderr) = match job.child.as_mut() {
		Some(child) => {
			if was_running {
				child.kill();
				job.state = State::Killed;
			}
			child.take_output()
		}
		None => (String::new(), String::new()),
	};

	let mut report = format!("{} {}\n", job.id, job.state.label());
	let stdout_tail = tail_chars(stdout.trim(), TAIL_BYTES);
	let stderr_tail = tail_chars(stderr.trim(), TAIL_BYTES);
	if !stdout_tail.is_empty() {
		report.push_str(&format!("\n[last stdout]\n{stdout_tail}\n"));
	}
	if !stderr_tail.is_empty() {
		report.push_str(&format!("\n[last stderr]\n{stderr_tail}\n"));
	}
	Ok(report)
}

/// Drops every job belonging to a session, killing the running ones.
///
/// Wired to the TUI's `/new` and session switch for the same reason
/// `TodoApi::clear` is: a job started in one session must not answer a poll in
/// another.
pub fn clear_session(owner: &str) {
	let mut jobs = lock_jobs();
	for job in jobs.iter_mut() {
		if job.owner == owner
			&& job.state.is_running()
			&& let Some(child) = job.child.as_mut()
		{
			child.kill();
			job.state = State::Killed;
		}
	}
	jobs.retain(|job| job.owner != owner);
}

/// The ids this session may address, newest last. Used by the tests and by
/// `clear_session` callers that want to report what they dropped.
pub fn session_ids(owner: &str) -> Vec<String> {
	lock_jobs()
		.iter()
		.filter(|job| job.owner == owner)
		.map(|job| job.id.clone())
		.collect()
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