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

/// Replaces the active grant set. Called at the start of a turn so a resumed
/// session only sees the directories recorded on its own row.
pub fn set_access_grants(grants: Vec<AccessGrant>) {
    *lock_grants() = grants;
}

/// The directories currently granted, in insertion order.
pub fn access_grants() -> Vec<AccessGrant> {
    lock_grants().clone()
}

/// Adds a grant, widening an existing entry for the same path instead of
/// duplicating it. Returns the resulting set.
pub fn add_access_grant(grant: AccessGrant) -> Vec<AccessGrant> {
    let mut current = lock_grants();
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
/// exist are skipped rather than failing the whole command in bubblewrap.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn ordered_grants(grants: &[AccessGrant]) -> Vec<AccessGrant> {
    let mut ordered: Vec<AccessGrant> = grants
        .iter()
        .filter(|grant| std::path::Path::new(&grant.path).exists())
        .cloned()
        .collect();
    ordered.sort_by_key(|grant| grant.path.matches('/').count());
    ordered
}

/// Hard cap on a model-authored command. A command that outlives this is killed
/// and reported as timed out instead of blocking the turn forever.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(300);

/// How long to keep reading after the command itself exits. A background child
/// that inherited stdout can hold the pipe open, so this wait must be bounded
/// (see `run_output`).
const DRAIN_GRACE: Duration = Duration::from_millis(250);

const POLL_INTERVAL: Duration = Duration::from_millis(10);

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
}

impl SandboxedCommand {
    /// Builds a command with the current working directory as the writable project root.
    pub fn new(command: impl AsRef<str>, args: &[impl AsRef<str>]) -> io::Result<Self> {
        let project = std::env::current_dir()?.canonicalize()?;
        let command = command.as_ref();
        let args: Vec<&str> = args.iter().map(AsRef::as_ref).collect();

        #[cfg(target_os = "macos")]
        {
            let mut cmd = Command::new("sandbox-exec");
            cmd.arg("-p")
                .arg(seatbelt_profile(&project, &access_grants()))
                .arg(command)
                .args(&args);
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
            });
        }

        #[cfg(target_os = "linux")]
        {
            if let Some(bwrap) = find_bwrap() {
                let mut cmd = Command::new(bwrap);
                // Set once `mask_home` replaces parts of the home directory;
                // read back as `SandboxedCommand::masked_home`.
                let masked_home;
                // Default: let the command see the real /tmp (still read-only via --ro-bind / /).
                // Make it writable so temp files behave like the host and are shared with the file tools.
                cmd.args(["--die-with-parent", "--new-session", "--unshare-net"])
                    .args(["--ro-bind", "/", "/"])
                    .args(["--dev", "/dev"])
                    .args(["--proc", "/proc"])
                    // Make /tmp writable by binding host /tmp through (instead of a private tmpfs).
                    .args(["--bind", "/tmp", "/tmp"])
                    .arg("--bind")
                    .arg(&project)
                    .arg(&project);
                // Hide the private part of the home directory from every
                // command.
                //
                // `--ro-bind / /` makes the filesystem read-only but leaves it
                // *readable*, and no path rule can reach inside a shell command:
                // `python3 -c 'open(...).read()'` (an allow-listed program) read
                // the API keys, and `cargo run` can run code that does the same.
                // Only removing the files from the namespace closes that.
                masked_home = mask_home(&mut cmd, &project);
                // Session grants: directories the user approved through
                // request_access. Applied after the read-only `/` and the
                // project bind, so they overlay both.
                for grant in ordered_grants(&access_grants()) {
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
                });
            }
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

        let deadline = Instant::now() + self.timeout;
        let mut timed_out = false;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break Some(status);
            }
            if Instant::now() >= deadline {
                timed_out = true;
                kill_process_group(&mut child);
                break child.wait().ok();
            }
            thread::sleep(POLL_INTERVAL);
        };

        // A child that backgrounded a process inheriting stdout leaves the
        // reader blocked after the shell exits. Do not wait for it.
        let drain_deadline = Instant::now() + DRAIN_GRACE;
        while readers.load(Ordering::SeqCst) > 0 && Instant::now() < drain_deadline {
            thread::sleep(Duration::from_millis(5));
        }

        let stdout = take_buffer(&stdout);
        let stderr = take_buffer(&stderr);

        if timed_out {
            let mut message = format!(
                "command timed out after {} and was killed",
                describe_timeout(self.timeout)
            );
            let detail = String::from_utf8_lossy(&stderr);
            let detail = detail.trim();
            if !detail.is_empty() {
                message.push_str(": ");
                message.push_str(tail(detail, 2_000));
            }
            return Err(io::Error::new(io::ErrorKind::TimedOut, message));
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

    pub fn is_sandboxed(&self) -> bool {
        self.sandboxed
    }

    /// Home entries this command could not see, because `mask_home` removed
    /// them. Empty when nothing was masked.
    pub fn masked_home(&self) -> &[String] {
        &self.masked_home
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
                        buffer.extend_from_slice(&chunk[..n]);
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        readers.fetch_sub(1, Ordering::SeqCst);
    });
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
    let mut cmd = SandboxedCommand::new(command, args)?;
    cmd.run()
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
    profile.push_str("(deny network*)\n");
    profile
}

#[cfg(target_os = "macos")]
fn escape_seatbelt(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\\\"")
}

#[cfg(target_os = "linux")]
fn find_bwrap() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join("bwrap"))
        .find(|candidate| candidate.is_file())
}

/// Removes the private part of the home directory from the command's view.
///
/// Returns the entries that were hidden, or `None` when there was no home
/// directory to hide.
///
/// `--ro-bind / /` leaves the whole filesystem *readable*, and no path rule can
/// reach inside a shell command: `python3 -c 'open(...).read()'` (an
/// allow-listed program) read the API keys, and `cargo run` can run code that
/// does the same. Only removing the files from the namespace closes that.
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
/// - `--bind <cargo home> …` and `--ro-bind <host>/.cargo …` put the build caches
///   back. Without the first, `cargo` is unusable: its registry would live in the
///   empty tmpfs, so every command would try to re-download crates into a
///   network-isolated namespace and fail with "attempting to make an HTTP
///   request, but --offline was specified". This is the deliberate trade-off of
///   masking: a command can read the repository and `/tmp` but not its own cache,
///   except for Cargo's, which a repository build cannot work without.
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
    if cargo_home.starts_with(&home) && cargo_home.is_dir() {
        cmd.arg("--bind").arg(&cargo_home).arg(&cargo_home);
    }
    // The toolchain installed by rustup lives outside the cargo home, usually in
    // `~/.rustup`; a `--ro-bind` is enough because a build only reads it.
    let rustup_home = std::env::var_os("RUSTUP_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".rustup"));
    if rustup_home.starts_with(&home) && rustup_home.is_dir() {
        cmd.arg("--ro-bind").arg(&rustup_home).arg(&rustup_home);
    }
    masked
}

/// The variable Cargo itself uses to relocate its home directory.
#[cfg(target_os = "linux")]
fn cargo_home_var() -> &'static str {
    "CARGO_HOME"
}