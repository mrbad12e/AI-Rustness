use std::io::{self, Read};
#[cfg(target_os = "macos")]
use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use permissions::AccessGrant;

/// Directories the user approved for this session, layered on top of the
/// always-writable launch directory and `/tmp`. Process-wide because tools run
/// inside `spawn_blocking` and the store's session value is not shared there;
/// `chat::run_turn` resets it from the session at the start of every turn, so a
/// grant cannot leak into another session or survive a one-turn approval.
static ACCESS_GRANTS: OnceLock<Mutex<Vec<AccessGrant>>> = OnceLock::new();

fn access_grants_slot() -> &'static Mutex<Vec<AccessGrant>> {
    ACCESS_GRANTS.get_or_init(|| Mutex::new(Vec::new()))
}

fn lock_grants() -> std::sync::MutexGuard<'static, Vec<AccessGrant>> {
    access_grants_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Directories that will still be granted after this turn ends: the session row
/// plus the user's project-level `access` entries. Empty outside a turn.
///
/// A `bash` call may use a one-turn `y` approval because it finishes inside the
/// turn that granted it. A background job outlives the turn, and bwrap fixes its
/// mounts at `exec`, so a directory that is only in [`access_grants`] would stay
/// in the job's namespace long after the user's "this turn only" answer expired.
/// `background_exec` refuses such a job instead of widening an approval.
static PERSISTENT_GRANTS: OnceLock<Mutex<Vec<AccessGrant>>> = OnceLock::new();

fn persistent_grants_slot() -> &'static Mutex<Vec<AccessGrant>> {
    PERSISTENT_GRANTS.get_or_init(|| Mutex::new(Vec::new()))
}

/// Replaces the active grant set. Called at the start of a turn so a resumed
/// session only sees the directories recorded on its own row.
pub fn set_access_grants(grants: Vec<AccessGrant>) {
    *lock_grants() = grants;
}

/// Replaces the set of grants that outlive the turn. See [`PERSISTENT_GRANTS`].
pub fn set_persistent_grants(grants: Vec<AccessGrant>) {
    *persistent_grants_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = grants;
}

/// The grants currently installed, and the subset of them that survives the end
/// of this turn.
pub fn access_grants_with_persistence() -> (Vec<AccessGrant>, Vec<AccessGrant>) {
    let persistent = persistent_grants_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    (access_grants(), persistent)
}

/// The directories currently granted, in insertion order.
pub fn access_grants() -> Vec<AccessGrant> {
    lock_grants().clone()
}

/// Adds a grant, widening an existing entry for the same path instead of
/// duplicating it. Returns the resulting set.
pub fn add_access_grant(grant: AccessGrant) -> Vec<AccessGrant> {
    let mut current = lock_grants();
    if grant.network {
        if !current.iter().any(|existing| existing.network) {
            current.push(grant);
        }
        return current.clone();
    }
    match current.iter_mut().find(|existing| existing.path == grant.path) {
        Some(existing) => existing.write |= grant.write,
        None => current.push(grant),
    }
    current.clone()
}

/// Validates a directory named by `request_access` and returns the grant it
/// represents. The path must already exist and be a directory: bubblewrap
/// cannot bind a path that is missing, and silently granting an ancestor would
/// hand out more than the user approved.
pub fn grant_directory(path: &str, write: bool) -> Result<AccessGrant, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("request_access: 'path' must not be empty".to_string());
    }
    // `canonicalize` fails for two very different reasons, and only one of them
    // is the caller's mistake. Appending "Name an existing directory." to an
    // EACCES told the model that `/root/.agents/skills` did not exist when it
    // did — it was simply not ours to look into. A hint the caller cannot act
    // on is worse than none: it invites a retry with another path.
    let canonical = std::fs::canonicalize(trimmed).map_err(|error| {
        let hint = match error.kind() {
            io::ErrorKind::PermissionDenied => {
                "the path exists but this session cannot read it, so another argument will not help"
            }
            _ => "Name an existing directory.",
        };
        format!("request_access: '{trimmed}' cannot be granted: {error}. {hint}")
    })?;
    let canonical = canonical.to_string_lossy().to_string();
    if canonical == "/" {
        return Err(
            "request_access: refusing to grant the whole filesystem; name the directory the work needs"
                .to_string(),
        );
    }
    if !std::path::Path::new(&canonical).is_dir() {
        return Err(format!(
            "request_access: '{canonical}' is not a directory; grant the directory that contains it"
        ));
    }
    Ok(if write {
        AccessGrant::write(canonical)
    } else {
        AccessGrant::read(canonical)
    })
}

/// Grants ordered widest-first, so a nested grant (a read-only hole inside a
/// writable parent) is bound later and therefore wins. Paths that no longer
/// exist are skipped rather than failing the whole command in bubblewrap, and a
/// network grant is not a mount at all.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn ordered_grants(grants: &[AccessGrant]) -> Vec<AccessGrant> {
    let mut ordered: Vec<AccessGrant> = grants
        .iter()
        .filter(|grant| !grant.network && std::path::Path::new(&grant.path).exists())
        .cloned()
        .collect();
    ordered.sort_by_key(|grant| grant.path.matches('/').count());
    ordered
}

/// Default cap on a model-authored command. A command that outlives this is
/// killed and reported as timed out instead of blocking the turn forever. The
/// model may override it per call through the `bash` tool's `timeout_secs`
/// argument, up to [`MAX_COMMAND_TIMEOUT`].
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(300);

/// Ceiling for a model-chosen timeout. `timeout_secs` is untrusted input, and a
/// runaway value would block the turn (and a sub-agent) for that long.
pub const MAX_COMMAND_TIMEOUT: Duration = Duration::from_secs(3_600);

/// Resolves the `bash` tool's `timeout_secs` argument.
///
/// `None` keeps the historical 300 s default, and anything outside
/// 1..=3600 s is clamped rather than rejected: a model that asks for 0 still
/// meant "run quickly", and the command loop treats zero as an immediate
/// timeout.
pub fn command_timeout(requested: Option<usize>) -> Duration {
	let default = COMMAND_TIMEOUT.as_secs() as usize;
	let ceiling = MAX_COMMAND_TIMEOUT.as_secs() as usize;
	Duration::from_secs(requested.map_or(default, |secs| secs.clamp(1, ceiling)) as u64)
}

/// How long to keep reading after the command itself exits. A background child
/// that inherited stdout can hold the pipe open, so this wait must be bounded
/// (see `run_output`).
const DRAIN_GRACE: Duration = Duration::from_millis(250);

const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Hard cap on the stdout/stderr buffer per stream. The output is clipped to
/// `MAX_TOOL_OUTPUT_CHARS` before the model sees it, but without this cap a
/// command that produces gigabytes of output (e.g. `cat` on a large file,
/// `find /`) would grow the buffer unboundedly in memory before the clip
/// happens — spiking RSS and risking an OOM kill of the user's editor.
/// 10 MB is generous for any output the model would usefully read; larger
/// output should be written to a file and read with `read_lines`.
const MAX_STREAM_BUFFER_BYTES: usize = 10 * 1024 * 1024;

/// A command configured for sandboxed execution where the platform supports it.
pub struct SandboxedCommand {
    command: Command,
    sandboxed: bool,
    timeout: Duration,
    /// Home entries this command cannot see because `mask_home` removed them.
    ///
    /// Kept so the trade-off stays visible at the call site instead of being an
    /// undocumented side effect: a command run this way can read the repository
    /// and `/tmp`, but not its own cache in `$HOME`.
    masked_home: Vec<String>,
    /// Runtime and socket paths hidden because they live outside `$HOME`, and
    /// the home mask cannot reach them (`/run/user/<uid>`, `/tmp/.X11-unix`).
    masked_runtime: Vec<String>,
}

/// Whether this host can actually run a sandboxed command, and with what.
///
/// `/doctor` reports this, and it deliberately uses the *same* lookup
/// [`SandboxedCommand::new`] uses: a green check must not promise a shell that
/// the next `bash` call would then refuse. The error text is the sentence the
/// user needs, not a platform identifier.
pub fn availability() -> Result<String, String> {
    #[cfg(target_os = "linux")]
    {
        match find_bwrap() {
            Some(path) => Ok(format!("bubblewrap is available ({})", path.display())),
            None => Err("bubblewrap (bwrap) is not installed; every bash call will be refused"
                .to_string()),
        }
    }
    #[cfg(target_os = "macos")]
    {
        match find_in_path("sandbox-exec") {
            Some(path) => Ok(format!("sandbox-exec is available ({})", path.display())),
            None => {
                Err("sandbox-exec is not installed; every bash call will be refused".to_string())
            }
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        Err("this platform has no sandbox backend; bash calls cannot run".to_string())
    }
}

impl SandboxedCommand {
	/// Builds a command with the current working directory as the writable project root.
    pub fn new(command: impl AsRef<str>, args: &[impl AsRef<str>]) -> io::Result<Self> {
        let project = std::env::current_dir()?.canonicalize()?;
        let command = command.as_ref();
        let args: Vec<&str> = args.iter().map(AsRef::as_ref).collect();

        #[cfg(target_os = "macos")]
        {
            let grants = access_grants();
            let mut cmd = Command::new("sandbox-exec");
            cmd.arg("-p")
                .arg(seatbelt_profile(&project, &grants))
                .arg(command)
                .args(&args);
            // The harness process carries provider keys and session sockets that
            // a granted interpreter could read; only the allowlist survives.
            apply_sandbox_env(&mut cmd);
            // Own process group so a timeout can kill the whole tree.
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                cmd.process_group(0);
            }
            return Ok(Self {
                command: cmd,
                sandboxed: true,
                timeout: COMMAND_TIMEOUT,
                masked_home: Vec::new(),
                masked_runtime: Vec::new(),
            });
        }

        #[cfg(target_os = "linux")]
        {
            // Fail closed. Falling back to a plain spawn here would hand a
            // granted interpreter the real `$HOME`, the network, and every
            // inherited secret; the sandbox is the only read boundary the shell
            // has, so "bwrap is missing" must stop the command, not silently
            // widen it.
            let Some(bwrap) = find_bwrap() else {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "sandbox unavailable: bubblewrap (bwrap) is not installed, so the command was not run; install bubblewrap or run the harness where it is available",
                ));
            };
            let mut cmd = Command::new(bwrap);
            // The harness process itself carries provider tokens and session
            // sockets (`SSH_AUTH_SOCK`, `DBUS_*`, `KAGGLE_API_TOKEN`, ...). A
            // granted interpreter can read every inherited variable, so only
            // the allowlist reaches the command.
            apply_sandbox_env(&mut cmd);
            // A whitelist root, not `--ro-bind / /`. The old read-only root
            // left the whole filesystem readable, so a granted interpreter could
            // read every world-readable path — other checkouts, `/mnt`, `/var` —
            // even though the built-in file tools were scoped. Here `/` is a
            // throwaway tmpfs and only the system tree, the project, `/tmp`, the
            // toolchain caches, and explicit grants are mounted into it.
            let grants = access_grants();
            cmd.args(["--die-with-parent", "--new-session"])
                // Own PID namespace: `/proc` then lists only the sandbox, so the
                // harness process's `/proc/<pid>/environ` (tokens, sockets) is
                // not readable from a command.
                .arg("--unshare-pid");
            // The network is removed unless the session approved it through
            // `request_access`. It stays all-or-nothing: a namespace is created
            // at `exec`, so there is no per-host rule to install here.
            if !grants.iter().any(|grant| grant.network) {
                cmd.arg("--unshare-net");
            }
            cmd.arg("--tmpfs").arg("/");
            bind_system_roots(&mut cmd);
            cmd.args(["--dev", "/dev"])
                .args(["--proc", "/proc"])
                // The host `/tmp` stays shared and writable so temp files behave
                // like the host and are visible to the file tools and Ctrl-B.
                .args(["--bind", "/tmp", "/tmp"])
                .arg("--bind")
                .arg(&project)
                .arg(&project);
            // Hide the private part of the home directory from every
            // command.
            //
            // Even the whitelist root still has the home directory's re-bound
            // entries, and no path rule can reach inside a shell command:
            // `python3 -c 'open(...).read()'` (an allow-listed program) could
            // read the API keys, and `cargo run` can run code that does the same.
            // Only removing the home directory from the namespace closes that.
            let masked_home = mask_home(&mut cmd, &project);
            // Bind allow-listed program prefixes after the home mask so a
            // toolchain installed under `$HOME` (a `~/.local/bin/git`) is not
            // hidden by the `--tmpfs`.
            bind_allowed_programs(&mut cmd);
            // `/run` is absent from the whitelist root (which hides the
            // ssh-agent and session bus); `/tmp` is bound, so the X11 socket
            // directory needs an explicit mask. Report what is unreachable.
            let masked_runtime = mask_runtime_sockets(&mut cmd);
            // Session grants: directories the user approved through
            // request_access. Applied after the whitelist root, the project
            // bind, and the home mask, so they overlay all of them. A network
            // grant has no mount and was handled above.
            for grant in ordered_grants(&grants) {
                cmd.arg(if grant.write { "--bind" } else { "--ro-bind" })
                    .arg(&grant.path)
                    .arg(&grant.path);
            }
            cmd.arg("--chdir")
                .arg(&project)
                .arg("--")
                .arg(command)
                .args(&args);
            return Ok(Self {
                command: cmd,
                sandboxed: true,
                timeout: COMMAND_TIMEOUT,
                masked_home,
                masked_runtime,
            });
        }

        #[allow(unreachable_code)]
        {
            let mut cmd = Command::new(command);
            cmd.args(&args);
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                cmd.process_group(0);
            }
            Ok(Self {
                command: cmd,
                sandboxed: false,
                timeout: COMMAND_TIMEOUT,
                masked_home: Vec::new(),
                masked_runtime: Vec::new(),
            })
        }
    }

    /// Runs the command, capturing stdout and stderr.
    /// Returns stdout on success, otherwise an error containing stderr.
    pub fn run(&mut self) -> io::Result<String> {
        let output = self.run_output()?;
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();

        if output.status.success() {
            Ok(stdout)
        } else {
            Err(io::Error::new(
                io::ErrorKind::Other,
                format!("command exited with status {}: {}", output.status, stderr),
            ))
        }
    }

    /// Overrides the hard time cap. Mainly for tests, which must not wait for
    /// the production timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Runs the command and returns the raw output without interpreting the exit status.
    /// Useful for tools like grep where a nonzero status can be a normal result.
    ///
    /// The command is bounded by `self.timeout`. Output is read on background
    /// threads rather than with `Command::output()`, because `output()` blocks
    /// until every writer closes the pipe: `sleep 8 & echo launched` returned
    /// only after 8s, even though the shell itself had already exited. Here the
    /// readers get a short grace period after the child exits and then the
    /// output so far is returned.
    pub fn run_output(&mut self) -> io::Result<Output> {
        let mut spawned = self.spawn_output()?;
        let (stdout, stderr, readers) = (
            spawned.stdout.clone(),
            spawned.stderr.clone(),
            spawned.readers.clone(),
        );

        let deadline = Instant::now() + self.timeout;
        let mut timed_out = false;
        let status = loop {
            if let Some(status) = spawned.child.try_wait()? {
                break Some(status);
            }
            if Instant::now() >= deadline {
                timed_out = true;
                spawned.kill();
                break spawned.child.wait().ok();
            }
            thread::sleep(POLL_INTERVAL);
        };

        // A child that backgrounded a process inheriting stdout leaves the
        // reader blocked after the shell exits. Do not wait for it.
        drain(&readers);

        let stdout = take_buffer(&stdout);
        let stderr = take_buffer(&stderr);

        if timed_out {
            return Err(self.timed_out_error(&stdout, &stderr));
        }

        let status = status.ok_or_else(|| {
            io::Error::new(io::ErrorKind::Other, "command exited without a status")
        })?;
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    }

    /// Spawns the command with both streams piped to background readers, without
    /// waiting for it.
    ///
    /// Split out of [`run_output`](Self::run_output) for `background_exec`, which
    /// must return an id while the command keeps running: the registry owns the
    /// child and drains the buffers later. This is deliberately the *same* spawn
    /// path — same bwrap argv, same environment allowlist, same `--die-with-parent`
    /// — because "the job is unbounded" must not buy it a wider view of the
    /// machine than a bounded `bash` call gets.
    pub fn spawn_output(&mut self) -> io::Result<SpawnedCommand> {
        self.command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = self.command.spawn()?;

        let stdout = Arc::new(Mutex::new(Vec::new()));
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let readers = Arc::new(AtomicUsize::new(0));

        if let Some(pipe) = child.stdout.take() {
            readers.fetch_add(1, Ordering::SeqCst);
            read_in_background(pipe, Arc::clone(&stdout), Arc::clone(&readers));
        }
        if let Some(pipe) = child.stderr.take() {
            readers.fetch_add(1, Ordering::SeqCst);
            read_in_background(pipe, Arc::clone(&stderr), Arc::clone(&readers));
        }
        Ok(SpawnedCommand {
            child,
            stdout,
            stderr,
            readers,
        })
    }

    /// The error a command killed by its own timeout produces.
    ///
    /// Both tails are reported, and stdout first: a killed command's buffered
    /// stdout used to be discarded outright, so a model that logged progress to
    /// stdout got a bare "timed out" with nothing to diagnose. The message also
    /// names the recovery, because the model reads it at the moment it needs
    /// that advice and not before.
    fn timed_out_error(&self, stdout: &[u8], stderr: &[u8]) -> io::Error {
        let mut message = format!(
            "command timed out after {} and was killed. Nothing started by this call survives it: \
             re-run a resumable command (`rsync --partial`, `cp -u`, `cargo build`) with a larger \
             timeout_secs (max 3600), or bound each call with its own `timeout` and poll. For work \
             whose duration you cannot estimate, use background_exec.",
            describe_timeout(self.timeout)
        );
        push_tail(&mut message, "stdout", stdout);
        push_tail(&mut message, "stderr", stderr);
        io::Error::new(io::ErrorKind::TimedOut, message)
    }

    /// The prompt-visible timeout, for the registry's TTL bookkeeping.
    pub fn configured_timeout(&self) -> Duration {
        self.timeout
    }

    pub fn is_sandboxed(&self) -> bool {
        self.sandboxed
    }

    /// Home entries this command could not see, because `mask_home` removed
    /// them. Empty when nothing was masked.
    pub fn masked_home(&self) -> &[String] {
        &self.masked_home
    }

    /// Runtime and socket directories this command could not see, because they
    /// live outside `$HOME` (see `mask_runtime_sockets`).
    pub fn masked_runtime(&self) -> &[String] {
        &self.masked_runtime
    }

    pub fn command_mut(&mut self) -> &mut Command {
        &mut self.command
    }

    pub fn into_command(self) -> Command {
        self.command
    }
}

fn read_in_background(
    mut pipe: impl Read + Send + 'static,
    buffer: Arc<Mutex<Vec<u8>>>,
    readers: Arc<AtomicUsize>,
) {
    thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    if let Ok(mut buffer) = buffer.lock() {
                        // Stop reading once the buffer is full. The remaining
                        // output is discarded — it would be clipped by
                        // `clip_tool_output` anyway, and keeping it in memory
                        // serves no purpose beyond risking an OOM kill.
                        if buffer.len() < MAX_STREAM_BUFFER_BYTES {
                            let room = MAX_STREAM_BUFFER_BYTES - buffer.len();
                            buffer.extend_from_slice(&chunk[..n.min(room)]);
                        }
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        readers.fetch_sub(1, Ordering::SeqCst);
    });
}

/// A started command whose streams are being captured, owned by whoever will
/// reap it — a tool call reading to completion, or the background registry.
pub struct SpawnedCommand {
    pub child: Child,
    pub stdout: Arc<Mutex<Vec<u8>>>,
    pub stderr: Arc<Mutex<Vec<u8>>>,
    pub readers: Arc<AtomicUsize>,
}

impl SpawnedCommand {
    /// Kills the whole process group and reaps the shell.
    pub fn kill(&mut self) {
        kill_process_group(&mut self.child);
    }

    /// Waits at most `DRAIN_GRACE` for the reader threads, then hands back what
    /// each stream captured so far. Taking is destructive: the caller polls a
    /// job, so the next call reports only what was written since this one.
    pub fn take_output(&mut self) -> (String, String) {
        drain(&self.readers);
        let stdout = String::from_utf8_lossy(&take_buffer(&self.stdout)).to_string();
        let stderr = String::from_utf8_lossy(&take_buffer(&self.stderr)).to_string();
        (stdout, stderr)
    }
}

/// Waits briefly for the reader threads. A backgrounded writer that inherited
/// `stdout` holds the pipe open after its parent exits, so this must be bounded.
fn drain(readers: &Arc<AtomicUsize>) {
    let deadline = Instant::now() + DRAIN_GRACE;
    while readers.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
}

fn take_buffer(buffer: &Arc<Mutex<Vec<u8>>>) -> Vec<u8> {
    buffer
        .lock()
        .map(|mut buffer| std::mem::take(&mut *buffer))
        .unwrap_or_default()
}

fn describe_timeout(timeout: Duration) -> String {
    if timeout.as_secs() > 0 {
        format!("{}s", timeout.as_secs())
    } else {
        format!("{}ms", timeout.as_millis())
    }
}

fn tail(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut start = text.len() - max;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// Appends a labelled tail of `bytes` to `message` when there is anything worth
/// showing. Shared by the timeout error so a killed command reports both streams.
fn push_tail(message: &mut String, label: &str, bytes: &[u8]) {
    let text = String::from_utf8_lossy(bytes);
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    message.push_str(&format!("\n\n[last 2000 chars of {label}]\n"));
    message.push_str(tail(text, 2_000));
}

/// Kills the command's process group so background children do not survive a
/// timeout. On Linux bwrap is a session leader (`--new-session`); the fallback
/// path opts into its own group in `SandboxedCommand::new`.
fn kill_process_group(child: &mut Child) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-KILL", &format!("-{}", child.id())])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Convenience: build and run a sandboxed command, capturing its stdout.
pub fn run_command(command: impl AsRef<str>, args: &[impl AsRef<str>]) -> io::Result<String> {
    run_command_with_timeout(command, args, COMMAND_TIMEOUT)
}

/// Like [`run_command`], with an explicit cap. The `bash` tool uses this for a
/// model-chosen timeout; everything else stays on the 300 s default.
pub fn run_command_with_timeout(
    command: impl AsRef<str>,
    args: &[impl AsRef<str>],
    timeout: Duration,
) -> io::Result<String> {
    let cmd = SandboxedCommand::new(command, args)?;
    cmd.with_timeout(timeout).run()
}

#[cfg(target_os = "macos")]
fn seatbelt_profile(project: &Path, grants: &[AccessGrant]) -> String {
    let project = escape_seatbelt(project);
    let mut profile = format!(
        "(version 1)\n(deny default)\n(allow process*)\n(allow file-read*)\n(allow file-write* (subpath \"{project}\"))\n(deny file-write* (subpath \"{project}/.git\"))\n"
    );
    // Read grants need nothing here: the profile already allows every read.
    for grant in grants.iter().filter(|grant| grant.write) {
        profile.push_str(&format!(
            "(allow file-write* (subpath \"{}\"))\n",
            escape_seatbelt(Path::new(&grant.path))
        ));
    }
    // Same rule as `--unshare-net`: the network is denied unless the session
    // asked for it. The profile is `(deny default)`, so no line means denied,
    // but the explicit deny keeps the intent readable in the profile text.
    if grants.iter().any(|grant| grant.network) {
        profile.push_str("(allow network*)\n");
    } else {
        profile.push_str("(deny network*)\n");
    }
    profile
}

#[cfg(target_os = "macos")]
fn escape_seatbelt(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\\\"")
}

#[cfg(target_os = "macos")]
fn find_in_path(name: &str) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("PATH") {
        if let Some(found) = std::env::split_paths(&path)
            .map(|dir| dir.join(name))
            .find(|candidate| candidate.is_file())
        {
            return Some(found);
        }
    }
    [
        PathBuf::from("/usr/bin").join(name),
        PathBuf::from("/usr/local/bin").join(name),
    ]
    .into_iter()
    .find(|candidate| candidate.is_file())
}

#[cfg(target_os = "linux")]
fn find_bwrap() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("PATH") {
        if let Some(found) = std::env::split_paths(&path)
            .map(|dir| dir.join("bwrap"))
            .find(|candidate| candidate.is_file())
        {
            return Some(found);
        }
    }
    // A harness started with a narrowed PATH must still find the sandbox it
    // depends on; failing closed for a missing `PATH` entry would be a
    // regression, not a security win.
    ["/usr/bin/bwrap", "/bin/bwrap", "/usr/local/bin/bwrap"]
        .into_iter()
        .map(PathBuf::from)
        .find(|candidate| candidate.is_file())
}

/// Directories mounted read-only into the whitelist root.
///
/// The root itself is a throwaway tmpfs, so anything not listed here does not
/// exist for the command. `/usr` carries the loader, shells, and the compiler
/// driver; `/etc` carries `ld.so.cache`, the passwd/group databases, and git's
/// system config; `/opt` and `/sys` cover distro/toolchain layouts and the CPU
/// topology some tools probe.
#[cfg(target_os = "linux")]
const SYSTEM_READ_DIRS: &[&str] = &["/usr", "/etc", "/opt", "/sys"];

/// Top-level names that a usr-merged distro exposes as symlinks into `/usr`.
///
/// Debian/Ubuntu/Fedora put `/bin`, `/sbin`, and `/lib*` behind `/usr`; binding
/// `/usr` alone would leave those names missing and every dynamically linked
/// binary would fail to start.
#[cfg(target_os = "linux")]
const SYSTEM_LINKS: &[&str] = &["/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32"];

/// Programs the default profile allows without asking.
///
/// Their resolved directories are mounted read-only when they live outside the
/// system tree. `git` is the reason this exists: a source install can sit in a
/// custom prefix, and losing the one allow-listed VCS program would make the
/// default profile unusable.
#[cfg(target_os = "linux")]
const ALLOWED_PROGRAMS: &[&str] = &[
    "git", "pwd", "echo", "printf", "test", "true", "false", "head", "tail", "wc", "sort",
    "uniq", "cut", "tr",
];

/// Builds the read-only skeleton of the sandbox root.
///
/// Every entry is conditional on the source existing: bubblewrap fails the whole
/// command on a missing `--ro-bind` source, and a container may not have `/opt`
/// or `/sys`.
#[cfg(target_os = "linux")]
fn bind_system_roots(cmd: &mut Command) {
    for dir in SYSTEM_READ_DIRS {
        let path = Path::new(dir);
        if path.is_dir() {
            cmd.arg("--ro-bind").arg(path).arg(path);
        }
    }
    for link in SYSTEM_LINKS {
        let path = Path::new(link);
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                if let Ok(target) = std::fs::read_link(path) {
                    cmd.arg("--symlink").arg(target).arg(path);
                }
            }
            Ok(meta) if meta.is_dir() => {
                cmd.arg("--ro-bind").arg(path).arg(path);
            }
            _ => {}
        }
    }
}

/// Mounts the directories of allow-listed programs that live outside the system
/// tree (a custom `git` prefix is the common case).
///
/// A `bin`/`sbin` directory is represented by its parent prefix, because a git
/// installed at `<prefix>/bin/git` reads `<prefix>/libexec/git-core` and
/// `<prefix>/share`; binding only the binary would make `git --version` work and
/// a subcommand fail.
#[cfg(target_os = "linux")]
fn bind_allowed_programs(cmd: &mut Command) {
    let Some(path) = std::env::var_os("PATH") else {
        return;
    };
    let mut bound: Vec<PathBuf> = Vec::new();
    for program in ALLOWED_PROGRAMS {
        let Some(found) = std::env::split_paths(&path)
            .map(|dir| dir.join(program))
            .find(|candidate| candidate.is_file())
        else {
            continue;
        };
        let Ok(real) = found.canonicalize() else {
            continue;
        };
        let Some(dir) = real.parent() else {
            continue;
        };
        let root = match dir.file_name().and_then(|name| name.to_str()) {
            Some("bin" | "sbin") => dir.parent().unwrap_or(dir),
            _ => dir,
        };
        if is_system_path(root) || bound.iter().any(|existing| existing.as_path() == root) {
            continue;
        }
        cmd.arg("--ro-bind").arg(root).arg(root);
        bound.push(root.to_path_buf());
    }
}

/// Whether `path` is already inside a mounted system tree.
#[cfg(target_os = "linux")]
fn is_system_path(path: &Path) -> bool {
    ["/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32", "/etc", "/opt", "/sys"]
        .iter()
        .any(|root| path.starts_with(root))
}

/// Variables a sandboxed command may inherit.
///
/// This is an allowlist, not a deny-list. The harness process also carries
/// provider keys and per-session sockets, and a granted interpreter can print
/// any variable it receives; a deny-list would have to name every secret, and a
/// new one would leak until it was added.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) const SANDBOX_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TERM",
    "COLORTERM",
    "LANG",
    "LANGUAGE",
    "TZ",
    "CARGO_HOME",
    "RUSTUP_HOME",
];

/// Replaces the child environment with [`SANDBOX_ENV`] plus `LC_*`.
///
/// `$HOME` stays the real path even though the directory is masked: tools need
/// a writable home to resolve `~`, and `mask_home` has already replaced what is
/// under it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn apply_sandbox_env(cmd: &mut Command) {
    cmd.env_clear();
    for &name in SANDBOX_ENV {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    for (name, value) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("LC_") {
            cmd.env(&name, value);
        }
    }
}

/// Removes the private part of the home directory from the command's view.
///
/// Returns the entries that were hidden; empty when there was no home directory
/// to hide.
///
/// A read-only bind of `/` would leave the whole filesystem *readable*, and no
/// path rule can reach inside a shell command: `python3 -c 'open(...).read()'`
/// (an allow-listed program) read the API keys, and `cargo run` can run code
/// that does the same. Only removing the files from the namespace closes that.
///
/// **Fail closed.** The first version masked only `<home>/.agents` and returned
/// early when that directory was missing — which handed back a sandbox with the
/// entire home directory readable, and it did so silently. The mask now always
/// emits a `--tmpfs <home>`: a home directory that has no `.agents` still holds
/// `~/.ssh`, `~/.aws`, `~/.gnupg` and the browser profile, so "nothing to hide
/// here" was the wrong conclusion. An absent `<home>/.agents` is only a reason
/// to skip *re-binding skills*, never to skip the mask.
///
/// Ordering matters and every entry is derived from the real filesystem:
///
/// - `--tmpfs <home>` hides everything under the home directory by replacing it
///   with an empty writable one.
/// - `--ro-bind <home>/.agents/skills …` puts the installed skills back, because
///   a session is told where they are and is expected to read them. Read only is
///   correct and not a regression: skills are created, edited, and removed by
///   the harness in-process (`commands::edit_skill` runs a plain
///   `std::process::Command`), never by a sandboxed shell.
/// - `--ro-bind <cargo home> …` and `--ro-bind <rustup home> …` put the build caches
///   back. Read-only on purpose: a sandboxed command must not be able to replace
///   the toolchain binaries it runs. A build against an already-populated cache
///   works (verified with `cargo check`).
///
/// Paths are checked with `is_dir` before they are bound, because bubblewrap
/// fails the whole command on a `--tmpfs`/`--bind` whose source is missing.
#[cfg(target_os = "linux")]
fn mask_home(cmd: &mut Command, project: &Path) -> Vec<String> {
    let Some(home) = std::env::home_dir() else {
        return Vec::new();
    };
    // A home directory that does not exist leaves nothing to hide.
    if !home.is_dir() {
        return Vec::new();
    }
    let masked = vec![home.display().to_string()];
    cmd.arg("--tmpfs").arg(&home);

    // Project directory: a checkout is routinely nested under the home
    // directory (`~/src/project`), and hiding `/`'s home would hide the work.
    if project.starts_with(&home) && project != home {
        cmd.arg("--bind").arg(project).arg(project);
    }

    let agents = home.join(".agents");
    let skills = agents.join("skills");
    if skills.is_dir() {
        cmd.arg("--ro-bind").arg(&skills).arg(&skills);
    }

    let cargo_home = std::env::var_os(cargo_home_var())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".cargo"));
    // Read-only on purpose: a sandboxed command must not be able to replace the
    // toolchain it runs. A build against an already-populated cache works
    // (verified with `cargo check`).
    if cargo_home.is_dir() {
        cmd.arg("--ro-bind").arg(&cargo_home).arg(&cargo_home);
    }
    // The toolchain installed by rustup lives outside the cargo home, usually in
    // `~/.rustup`; a `--ro-bind` is enough because a build only reads it.
    let rustup_home = std::env::var_os("RUSTUP_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".rustup"));
    if rustup_home.is_dir() {
        cmd.arg("--ro-bind").arg(&rustup_home).arg(&rustup_home);
    }
    masked
}

/// The variable Cargo itself uses to relocate its home directory.
#[cfg(target_os = "linux")]
fn cargo_home_var() -> &'static str {
    "CARGO_HOME"
}

/// Reports the runtime sockets the whitelist root already removed and masks the
/// X11 socket directory, which survives because the host `/tmp` is bound.
///
/// `/run` is not part of the whitelist root, so the ssh-agent
/// (`SSH_AUTH_SOCK`), the session bus (`DBUS_SESSION_BUS_ADDRESS`), and
/// `XAUTHORITY` are simply absent. The environment is also cleared, so a command
/// is not handed the paths. The X11 socket lives under `/tmp`, which is shared
/// with the host, so it needs an explicit `--tmpfs`.
///
/// Returns the paths that were hidden, for `SandboxedCommand::masked_runtime`.
#[cfg(target_os = "linux")]
fn mask_runtime_sockets(cmd: &mut Command) -> Vec<String> {
    let mut masked = Vec::new();
    if Path::new("/run").is_dir() {
        // Not mounted into the root; report it so the omission is visible.
        masked.push("/run".to_string());
    }
    let x11 = Path::new("/tmp/.X11-unix");
    if x11.is_dir() {
        cmd.arg("--tmpfs").arg(x11);
        masked.push(x11.display().to_string());
    }
    masked
}
