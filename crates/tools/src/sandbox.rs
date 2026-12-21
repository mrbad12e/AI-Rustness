use std::io::{self, Read};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::path::{Path, PathBuf};
#[cfg(not(windows))]
use std::process::Child;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use permissions::AccessGrant;

#[cfg(windows)]
#[path = "sandbox/windows.rs"]
mod windows;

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
    match current
        .iter_mut()
        .find(|existing| existing.path == grant.path)
    {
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

/// How often to look at a long-running command's exit status and at the caller's
/// hand-off request, as a function of how long it has already been running.
///
/// `POLL_INTERVAL` is the right cadence for a command expected to finish in
/// milliseconds; asking 100 times a second for ten minutes is not. The ceiling
/// stays well under a tenth of a second, because this is also how long Ctrl-B can
/// take to be noticed — a third of a second before a keystroke does anything is
/// past the point where it reads as responsive.
fn poll_interval(waited: Duration) -> Duration {
    if waited < Duration::from_secs(1) {
        POLL_INTERVAL
    } else if waited < Duration::from_secs(10) {
        Duration::from_millis(50)
    } else {
        Duration::from_millis(100)
    }
}

/// How waiting for one command ended.
///
/// Kept separate from `Result<Output, io::Error>` because "the caller took this
/// command away" is neither a result nor a failure: the command is still running
/// and simply has a new owner.
pub enum Ended {
    /// The command exited (successfully or not); the status is in the `Output`.
    Finished(Output),
    /// Whoever was waiting walked away. **The child is still running** — this is
    /// the difference between a hand-off and a timeout, so nothing here kills it.
    ///
    /// Reachable two ways: the caller's predicate returned `true` (Ctrl-B), or the
    /// waiting period elapsed. Both leave an alive process, and only the caller
    /// knows which of the two happened and what to do about it.
    HandedOff {
        /// The live child and its reader threads, ready to be adopted.
        child: SpawnedCommand,
        /// The same buffers the runners are still filling, so an adopting registry
        /// reports everything from here on without losing what this call saw.
        stdout: Arc<Mutex<Vec<u8>>>,
        stderr: Arc<Mutex<Vec<u8>>>,
        readers: Arc<AtomicUsize>,
    },
}

impl Ended {
    /// The output of a command that finished, for a caller that cannot act on a
    /// hand-off. Returns `None` when the command is still running.
    pub fn into_finished(self) -> Option<Output> {
        match self {
            Self::Finished(output) => Some(output),
            Self::HandedOff { mut child, .. } => {
                // The caller has nowhere to put a live child, and dropping it would
                // leak a process group that references only the harness. Killing it
                // is the only ending that is not a leak.
                child.kill();
                None
            }
        }
    }
}

/// Hard cap on the stdout/stderr buffer per stream. The output is clipped to
/// `MAX_TOOL_OUTPUT_CHARS` before the model sees it, but without this cap a
/// command that produces gigabytes of output (e.g. `cat` on a large file,
/// `find /`) would grow the buffer unboundedly in memory before the clip
/// happens — spiking RSS and risking an OOM kill of the user's editor.
/// 10 MB is generous for any output the model would usefully read; larger
/// output should be written to a file and read with `read_lines`.
const MAX_STREAM_BUFFER_BYTES: usize = 10 * 1024 * 1024;

/// Ceilings applied to every sandboxed command; `0` disables a dimension.
///
/// Wall-clock time is bounded separately ([`COMMAND_TIMEOUT`]); these are what
/// `bwrap` does not bound. On Linux `prlimit` applies them *before* `bwrap`, so
/// the kernel inherits them across `exec` into everything the command starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceLimits {
    /// `RLIMIT_AS`, in bytes. Generous on purpose: the JVM, Go's runtime and some
    /// allocators reserve far more address space than they touch.
    pub address_space_bytes: u64,
    /// `RLIMIT_CPU`: CPU *seconds summed across every thread*, not wall time. Off
    /// by default — a 16-core build burns it 16x faster than a single-threaded one.
    pub cpu_seconds: u64,
    /// `RLIMIT_NPROC`: processes, counted **per uid**, so the user's other
    /// processes count against it too. Off by default: a value low enough to stop
    /// a fork bomb can also stop the desktop session from starting the next app.
    pub processes: u64,
}

/// Default `RLIMIT_AS` in MiB: 8 GiB. Generous on purpose — see
/// [`ResourceLimits`] — and overridable through `HARNESS_SANDBOX_MEMORY_MB`.
pub const DEFAULT_MEMORY_MB: u64 = 8 * 1024;

impl Default for ResourceLimits {
    fn default() -> Self {
        Self::from_values(None, None, None)
    }
}

impl ResourceLimits {
    /// Reads `HARNESS_SANDBOX_MEMORY_MB`, `HARNESS_SANDBOX_CPU_SECS` and
    /// `HARNESS_SANDBOX_MAX_PROCS`. `0` disables that dimension.
    pub fn from_env() -> Self {
        Self::from_values(
            std::env::var("HARNESS_SANDBOX_MEMORY_MB").ok().as_deref(),
            std::env::var("HARNESS_SANDBOX_CPU_SECS").ok().as_deref(),
            std::env::var("HARNESS_SANDBOX_MAX_PROCS").ok().as_deref(),
        )
    }

    /// The pure form of [`from_env`](Self::from_env), so the parsing is testable
    /// without mutating process-wide state that other tests run alongside.
    ///
    /// `None` keeps the default and an unparseable value also keeps it: a typo
    /// must not silently *remove* a ceiling. Only an explicit `0` disables one.
    pub(crate) fn from_values(
        memory_mb: Option<&str>,
        cpu_seconds: Option<&str>,
        processes: Option<&str>,
    ) -> Self {
        let memory_mb = parse_u64(memory_mb).unwrap_or(DEFAULT_MEMORY_MB);
        Self {
            address_space_bytes: memory_mb.saturating_mul(1024 * 1024),
            cpu_seconds: parse_u64(cpu_seconds).unwrap_or(0),
            processes: parse_u64(processes).unwrap_or(0),
        }
    }

    /// Every dimension disabled. Used where the newer backend cannot enforce the
    /// ceilings, so nothing reports a limit that is not applied.
    pub fn none() -> Self {
        Self {
            address_space_bytes: 0,
            cpu_seconds: 0,
            processes: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.address_space_bytes == 0 && self.cpu_seconds == 0 && self.processes == 0
    }

    /// The `prlimit` flags, one per enabled dimension.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn prlimit_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if self.address_space_bytes > 0 {
            args.push(format!("--as={}", self.address_space_bytes));
        }
        if self.cpu_seconds > 0 {
            args.push(format!("--cpu={}", self.cpu_seconds));
        }
        if self.processes > 0 {
            args.push(format!("--nproc={}", self.processes));
        }
        args
    }

    /// One line for `/doctor`, so the effective ceiling is visible instead of
    /// being something only the kernel knows.
    pub fn describe(&self) -> String {
        let memory = if self.address_space_bytes == 0 {
            "no memory limit".to_string()
        } else {
            format!(
                "{} MiB address space",
                self.address_space_bytes / (1024 * 1024)
            )
        };
        let cpu = if self.cpu_seconds == 0 {
            "no CPU limit".to_string()
        } else {
            format!("{} CPU seconds", self.cpu_seconds)
        };
        let processes = if self.processes == 0 {
            "no process limit".to_string()
        } else {
            format!("{} processes", self.processes)
        };
        format!("{memory}, {cpu}, {processes}")
    }
}

fn parse_u64(value: Option<&str>) -> Option<u64> {
    value?.trim().parse().ok()
}

/// A command configured for sandboxed execution.
///
/// There is deliberately no unsandboxed variant: [`new`](Self::new) returns an
/// error when no backend can confine the command, so a value of this type always
/// represents a command a real sandbox built.
pub struct SandboxedCommand {
    command: Command,
    timeout: Duration,
    /// The ceilings this command was built with; empty when none are enforced.
    limits: ResourceLimits,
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
/// [`SandboxedCommand::new`] uses — including the resource-limit resolution — so
/// a green check cannot promise a shell that the next `bash` call would refuse.
/// The error text is the sentence the user needs, not a platform identifier.
pub fn availability() -> Result<String, String> {
    #[cfg(target_os = "linux")]
    {
        let limits = ResourceLimits::from_env();
        let backend = choose_backend().map_err(|error| error.to_string())?;
        let prlimit = resolve_prlimit(&limits).map_err(|error| error.to_string())?;
        let limits_line = match &prlimit {
            Some(prlimit) => format!("{} via {}", limits.describe(), prlimit.display()),
            None => "no resource limits".to_string(),
        };
        Ok(match backend {
            Backend::Bwrap(path) => format!(
                "bubblewrap is available ({}); {limits_line}",
                path.display()
            ),
            Backend::Landlock { abi } => format!(
                "landlock (ABI {abi}) is available; network denied for TCP, no PID namespace; \
                 {limits_line}"
            ),
        })
    }
    #[cfg(target_os = "macos")]
    {
        check_macos_backend_override()?;
        match find_in_path("sandbox-exec") {
            Some(path) => Ok(format!(
                "sandbox-exec is available ({}); resource limits are not applied on macOS",
                path.display()
            )),
            None => {
                Err("sandbox-exec is not installed; every bash call will be refused".to_string())
            }
        }
    }
    #[cfg(windows)]
    {
        windows::availability()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        Err(PLATFORM_UNSUPPORTED.to_string())
    }
}

/// The one sentence every no-backend path returns. It names the platforms that
/// do work, because "operation not supported" tells a user nothing they can act
/// on — and this refusal must never be mistaken for a transient failure.
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
const PLATFORM_UNSUPPORTED: &str = "sandbox unavailable: this platform has no sandbox backend, so the command was not run; use Linux (bubblewrap), macOS (sandbox-exec) or Windows (AppContainer)";

impl SandboxedCommand {
    /// Builds a command with the current working directory as the writable project root.
    pub fn new(command: impl AsRef<str>, args: &[impl AsRef<str>]) -> io::Result<Self> {
        Self::new_with_limits(command, args, ResourceLimits::from_env())
    }

    /// [`new`](Self::new) with explicit ceilings.
    ///
    /// `new` reads the environment once; a test — or a caller with its own
    /// policy — passes them here instead of mutating process-wide variables that
    /// every other concurrently running command would observe.
    pub fn new_with_limits(
        command: impl AsRef<str>,
        args: &[impl AsRef<str>],
        limits: ResourceLimits,
    ) -> io::Result<Self> {
        let command = command.as_ref();
        let args: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
        // `sandbox-exec` cannot apply these, so only Linux and Windows read them.
        #[cfg(not(any(target_os = "linux", windows)))]
        let _ = limits;

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let project = std::env::current_dir()?.canonicalize()?;
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        let _ = (command, &args);

        #[cfg(target_os = "macos")]
        {
            check_macos_backend_override()
                .map_err(|message| io::Error::new(io::ErrorKind::InvalidInput, message))?;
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
                timeout: COMMAND_TIMEOUT,
                // Reported as empty on purpose: `sandbox-exec` has no `prlimit`,
                // and claiming a ceiling the platform ignores is worse than no
                // ceiling at all.
                limits: ResourceLimits::none(),
                masked_home: Vec::new(),
                masked_runtime: Vec::new(),
            });
        }

        #[cfg(target_os = "linux")]
        {
            // The backend is chosen once, here, so `/doctor` and this call cannot
            // disagree about what is protecting the command. `choose_backend`
            // fails closed: no usable backend means no command.
            let backend = choose_backend()?;
            let grants = access_grants();
            // The ceiling is applied before the sandbox program, by the same kind
            // of external util `kill_process_group` already shells out to.
            // `prlimit` execs the next program, so the PID and the process group
            // are unchanged and everything the command starts inherits the limit.
            let prlimit = resolve_prlimit(&limits)?;
            let program = match &backend {
                Backend::Bwrap(bwrap) => bwrap.clone(),
                Backend::Landlock { .. } => PathBuf::from(command),
            };
            let mut cmd = match &prlimit {
                Some(prlimit) => {
                    let mut cmd = Command::new(prlimit);
                    cmd.args(limits.prlimit_args()).arg("--").arg(&program);
                    cmd
                }
                None => Command::new(&program),
            };
            // The harness process itself carries provider tokens and session
            // sockets (`SSH_AUTH_SOCK`, `DBUS_*`, `KAGGLE_API_TOKEN`, ...). A
            // granted interpreter can read every inherited variable, so only
            // the allowlist reaches the command.
            apply_sandbox_env(&mut cmd);
            let (masked_home, masked_runtime) = match &backend {
                Backend::Bwrap(_) => {
                    // A whitelist root, not `--ro-bind / /`. The old read-only
                    // root left the whole filesystem readable, so a granted
                    // interpreter could read every world-readable path — other
                    // checkouts, `/mnt`, `/var` — even though the built-in file
                    // tools were scoped. Here `/` is a throwaway tmpfs and only
                    // the system tree, the project, `/tmp`, the toolchain caches,
                    // and explicit grants are mounted into it.
                    cmd.args(["--die-with-parent", "--new-session"])
                        // Own PID namespace: `/proc` then lists only the sandbox,
                        // so the harness process's `/proc/<pid>/environ` (tokens,
                        // sockets) is not readable from a command.
                        .arg("--unshare-pid");
                    // The network is removed unless the session approved it
                    // through `request_access`. It stays all-or-nothing: a
                    // namespace is created at `exec`, so there is no per-host rule
                    // to install here.
                    if !grants.iter().any(|grant| grant.network) {
                        cmd.arg("--unshare-net");
                    }
                    cmd.arg("--tmpfs").arg("/");
                    bind_system_roots(&mut cmd);
                    cmd.args(["--dev", "/dev"])
                        .args(["--proc", "/proc"])
                        // The host `/tmp` stays shared and writable so temp files
                        // behave like the host and are visible to the file tools
                        // and Ctrl-B.
                        .args(["--bind", "/tmp", "/tmp"])
                        .arg("--bind")
                        .arg(&project)
                        .arg(&project);
                    // Hide the private part of the home directory from every
                    // command.
                    //
                    // Even the whitelist root still has the home directory's
                    // re-bound entries, and no path rule can reach inside a shell
                    // command: `python3 -c 'open(...).read()'` (an allow-listed
                    // program) could read the API keys, and `cargo run` can run
                    // code that does the same. Only removing the home directory
                    // from the namespace closes that.
                    let masked_home = mask_home(&mut cmd, &project);
                    // Bind allow-listed program prefixes after the home mask so a
                    // toolchain installed under `$HOME` (a `~/.local/bin/git`) is
                    // not hidden by the `--tmpfs`.
                    bind_allowed_programs(&mut cmd);
                    // `/run` is absent from the whitelist root (which hides the
                    // ssh-agent and session bus); `/tmp` is bound, so the X11
                    // socket directory needs an explicit mask. Report what is
                    // unreachable.
                    let masked_runtime = mask_runtime_sockets(&mut cmd);
                    // Session grants: directories the user approved through
                    // request_access. Applied after the whitelist root, the
                    // project bind, and the home mask, so they overlay all of
                    // them. A network grant has no mount and was handled above.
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
                    (masked_home, masked_runtime)
                }
                Backend::Landlock { abi } => {
                    // No namespaces and no mounts: the child restricts itself with
                    // rules just before `exec`, and a path outside every rule is
                    // simply inaccessible. The argv is the command's own, so the
                    // wrapper stays command-agnostic.
                    cmd.args(&args);
                    // Own process group: without `--die-with-parent` this is the
                    // only thing that lets a timeout kill the whole tree.
                    {
                        use std::os::unix::process::CommandExt;
                        cmd.process_group(0);
                    }
                    let ruleset = landlock_ruleset(
                        &project,
                        &grants,
                        grants.iter().any(|grant| grant.network),
                        *abi,
                    )?;
                    // Fails closed: a restriction that does not apply aborts the
                    // exec, so the command never starts unconfined.
                    attach_landlock(&mut cmd, ruleset);
                    (landlock_masked_home(), landlock_masked_runtime())
                }
            };
            return Ok(Self {
                command: cmd,
                timeout: COMMAND_TIMEOUT,
                limits,
                masked_home,
                masked_runtime,
            });
        }

        #[cfg(windows)]
        {
            // The command is only a carrier for the program, its arguments, its
            // cwd and its allowlisted environment; `spawn_output` reads those
            // back and starts it with `CreateProcessW` inside an AppContainer.
            let project = std::env::current_dir()?.canonicalize()?;
            let mut cmd = Command::new(command);
            cmd.args(&args).current_dir(&project);
            apply_sandbox_env_windows(&mut cmd);
            // Fail closed here, not at spawn: `/doctor` and `new` must agree
            // that the backend is usable before a turn is accepted.
            windows::prepare(&project)?;
            return Ok(Self {
                command: cmd,
                timeout: COMMAND_TIMEOUT,
                limits,
                // AppContainer denies `%USERPROFILE%` by withholding the grant;
                // the path still exists but is inaccessible.
                masked_home: std::env::home_dir()
                    .filter(|home| home.is_dir())
                    .map(|home| vec![home.display().to_string()])
                    .unwrap_or_default(),
                masked_runtime: Vec::new(),
            });
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        {
            // The silent-widening bug this branch used to be: a plain
            // `Command::new` with `sandboxed: false`. On a target without a
            // backend that was the *implemented* behaviour, so every `bash` call
            // ran with the real `$HOME`, the network, and the inherited
            // environment while the docs said the platform was unsupported.
            // Refuse.
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                PLATFORM_UNSUPPORTED,
            ))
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
            Err(exit_error(output.status, &stderr))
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
        match self.run_or_hand_off(Instant::now() + self.timeout, || false)? {
            Ended::Finished(output) => Ok(output),
            // `hand_off` returned `false` for the whole wait, so the only other
            // ending is the deadline — and a caller that cannot act on a live
            // child must not leak one. This is exactly the old timeout path:
            // kill the group, let the readers hit EOF, then report both tails.
            Ended::HandedOff {
                mut child,
                stdout,
                stderr,
                readers,
            } => {
                child.kill();
                drain(&readers);
                let stdout = take_buffer(&stdout);
                let stderr = take_buffer(&stderr);
                Err(self.timed_out_error(&stdout, &stderr))
            }
        }
    }

    /// [`run_output`](Self::run_output), except that the command can be *taken
    /// away* from the caller instead of killed.
    ///
    /// This is what makes `bash` escapable: the tool call polls a predicate — "has
    /// the user asked for this to move to the background?" — and when it returns
    /// `true`, or when `deadline` passes, the child is handed over live. Nothing
    /// is killed, nothing restarts, and no elapsed work is lost, because the
    /// [`SpawnedCommand`] the caller receives is the same process with the same
    /// two reader threads still filling the same buffers.
    ///
    /// Two endings deliberately share one variant: past the deadline the child is
    /// *still running*, and whether that becomes a timeout or a job is the
    /// caller's decision. A `bash` call turns it into the timeout error; a caller
    /// that would rather keep the work turns it into a job. Killing it here would
    /// make that decision impossible to express.
    ///
    /// Output is *not* drained on either hand-off path. Taking it would report
    /// what this call saw and throw away the rest, and the hand-off caller either
    /// reports a tail it takes itself or leaves the buffer for the registry's next
    /// poll.
    pub fn run_or_hand_off(
        &mut self,
        deadline: Instant,
        hand_off: impl Fn() -> bool,
    ) -> io::Result<Ended> {
        let mut spawned = self.spawn_output()?;
        let (stdout, stderr, readers) = (
            spawned.stdout.clone(),
            spawned.stderr.clone(),
            spawned.readers.clone(),
        );

        // `POLL_INTERVAL` is 10 ms, which is right for a command expected to
        // finish and wasteful for a ten-minute build; the predicate is a lock and
        // an atomic read, so it can be asked less often the longer the wait.
        let mut waited = Duration::ZERO;
        loop {
            if let Some(status) = spawned.child.try_wait()? {
                // A child that backgrounded a process inheriting stdout leaves the
                // reader blocked after the shell exits. Do not wait for it.
                drain(&readers);
                let output = Output {
                    status,
                    stdout: take_buffer(&stdout),
                    stderr: take_buffer(&stderr),
                };
                return Ok(Ended::Finished(output));
            }
            if hand_off() || Instant::now() >= deadline {
                return Ok(Ended::HandedOff {
                    child: spawned,
                    stdout,
                    stderr,
                    readers,
                });
            }
            let interval = poll_interval(waited);
            thread::sleep(interval);
            waited += interval;
        }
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
        // Windows cannot go through `Command::spawn`: the AppContainer token is
        // a process attribute, so `sandbox/windows.rs` owns the pipes and calls
        // `CreateProcessW` itself. Every other target keeps the std path.
        #[cfg(windows)]
        {
            return windows::spawn(&mut self.command, self.limits);
        }
        #[cfg(not(windows))]
        {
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
                child: ChildProcess { inner: child },
                stdout,
                stderr,
                readers,
            })
        }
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

    /// The ceilings this command was built with. Empty when none are enforced
    /// (macOS, or every dimension disabled).
    pub fn limits(&self) -> ResourceLimits {
        self.limits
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

    pub fn set_workdir(&mut self, path: &Path) {
        self.command.current_dir(path);
        #[cfg(target_os = "linux")]
        if self
            .command
            .get_program()
            .to_str()
            .is_some_and(|p| p.contains("bwrap"))
        {
            let path = path.to_string_lossy().to_string();
            self.command
                .args(["--bind", &path, &path, "--chdir", &path]);
        }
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

/// The child behind a [`SpawnedCommand`].
///
/// A newtype rather than a bare `Child` because the Windows backend cannot use
/// `std::process::Command`: an AppContainer token is a process attribute and
/// `CommandExt::raw_attribute` is still unstable, so `sandbox/windows.rs` calls
/// `CreateProcessW` and owns raw handles instead.
pub struct ChildProcess {
    #[cfg(not(windows))]
    inner: Child,
    #[cfg(windows)]
    inner: windows::WinChild,
}

impl ChildProcess {
    pub fn try_wait(&mut self) -> io::Result<Option<std::process::ExitStatus>> {
        self.inner.try_wait()
    }

    pub fn id(&self) -> u32 {
        self.inner.id()
    }

    /// Kills the whole process tree and reaps the child.
    pub fn kill_tree(&mut self) {
        #[cfg(not(windows))]
        {
            // Own process group, so the group id covers everything the command
            // started; `--new-session`/`process_group(0)` made it the leader.
            let _ = Command::new("kill")
                .args(["-KILL", &format!("-{}", self.inner.id())])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = self.inner.kill();
            let _ = self.inner.wait();
        }
        #[cfg(windows)]
        {
            self.inner.kill();
        }
    }
}

/// A started command whose streams are being captured, owned by whoever will
/// reap it — a tool call reading to completion, or the background registry.
pub struct SpawnedCommand {
    pub child: ChildProcess,
    pub stdout: Arc<Mutex<Vec<u8>>>,
    pub stderr: Arc<Mutex<Vec<u8>>>,
    pub readers: Arc<AtomicUsize>,
}

impl SpawnedCommand {
    /// Kills the whole process tree and reaps the shell.
    pub fn kill(&mut self) {
        self.child.kill_tree();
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

/// The error a command that ran to completion but failed produces.
///
/// A signal exit gets its own sentence. A resource ceiling (or the OOM killer)
/// kills the process rather than letting it time out, and a bare
/// `exit status: 1` left the model unable to tell "your command was too big"
/// from "your command had a bug" — while a `SIGKILL` reported as a timeout would
/// send it looking for a larger `timeout_secs` that cannot help.
fn exit_error(status: std::process::ExitStatus, stderr: &str) -> io::Error {
    let detail = match status.code() {
        Some(code) => format!("command exited with status {code}"),
        None => "command was killed by a signal before it finished. This is not a timeout; look \
                 for a resource limit, the OOM killer, or an external kill"
            .to_string(),
    };
    let stderr = stderr.trim();
    let message = if stderr.is_empty() {
        detail
    } else {
        format!("{detail}: {stderr}")
    };
    io::Error::new(io::ErrorKind::Other, message)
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
    path.to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\\\"")
}

/// Finds a program on `PATH`, then in the usual bin directories.
///
/// Shared because both backends and the Linux resource-limit wrapper need the
/// same walk: a sandbox helper must be found even when the harness was started
/// with a narrowed `PATH`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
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
        PathBuf::from("/bin").join(name),
        PathBuf::from("/usr/local/bin").join(name),
    ]
    .into_iter()
    .find(|candidate| candidate.is_file())
}

/// The `prlimit` wrapper for `limits`, or `None` when nothing is limited.
///
/// Fails closed. A ceiling the user asked for but the host cannot apply refuses
/// the command rather than running it unbounded — silently dropping a limit is
/// the same failure as silently dropping the sandbox, and here it would look
/// exactly like a successful run.
#[cfg(target_os = "linux")]
fn resolve_prlimit(limits: &ResourceLimits) -> io::Result<Option<PathBuf>> {
    if limits.is_empty() {
        return Ok(None);
    }
    match find_in_path("prlimit") {
        Some(path) => Ok(Some(path)),
        None => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "sandbox unavailable: resource limits are configured ({}) but prlimit is not \
                 installed, so the command was not run; install util-linux or disable the limits \
                 (HARNESS_SANDBOX_MEMORY_MB=0)",
                limits.describe()
            ),
        )),
    }
}

// ---------------------------------------------------------------------------
// Backend selection
// ---------------------------------------------------------------------------

/// Which confinement backend a Linux command will use.
///
/// The choice is made once per command by [`choose_backend`], so `/doctor` and
/// `bash` cannot disagree about what is protecting the command. There is
/// deliberately no third variant for "none": a host with no usable backend gets
/// an error.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Backend {
    /// `bwrap`: namespaces, a whitelist mount root and a PID namespace.
    Bwrap(PathBuf),
    /// Landlock: unprivileged, self-imposed rules with no namespace. `abi` is the
    /// kernel's Landlock level, used only for the report and the network gate.
    Landlock { abi: i32 },
}

/// The switch that opts into Landlock. `auto` (the default) never selects it:
/// a backend that cannot hide `/proc` must be a deliberate choice, not something
/// a missing `bwrap` falls into.
#[cfg(target_os = "linux")]
const BACKEND_ENV: &str = "HARNESS_SANDBOX_BACKEND";

/// Picks the backend, and refuses rather than widening when it cannot.
///
/// `auto` prefers `bwrap`. `landlock` is an explicit opt-in that also wins over
/// an installed `bwrap`, because otherwise the switch could not be tried on a
/// host that has both — and an explicit request that is silently ignored is the
/// same failure as a silent fallback.
#[cfg(target_os = "linux")]
fn choose_backend() -> io::Result<Backend> {
    let requested = std::env::var(BACKEND_ENV).ok();
    let requested = requested
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    resolve_backend(requested, find_bwrap(), landlock_abi())
}

/// The pure form of [`choose_backend`], so every rule below is testable without
/// mutating process-wide state or uninstalling a program.
#[cfg(target_os = "linux")]
pub(crate) fn resolve_backend(
    requested: Option<&str>,
    bwrap: Option<PathBuf>,
    landlock: Option<i32>,
) -> io::Result<Backend> {
    match requested.unwrap_or("auto") {
        "auto" => bwrap.map(Backend::Bwrap).ok_or_else(bwrap_missing),
        "bwrap" => bwrap.map(Backend::Bwrap).ok_or_else(bwrap_missing),
        "landlock" => match landlock {
            Some(abi) if abi >= 4 => Ok(Backend::Landlock { abi }),
            Some(abi) => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "sandbox unavailable: {BACKEND_ENV}=landlock was requested, but this kernel's Landlock \
					 ABI {abi} cannot confine the network (ABI 4, Linux 6.7, is the minimum), so the \
					 command was not run; install bubblewrap or update the kernel"
                ),
            )),
            None => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "sandbox unavailable: {BACKEND_ENV}=landlock was requested, but this kernel does not \
					 provide Landlock, so the command was not run; install bubblewrap, boot a kernel with \
					 Landlock, or unset {BACKEND_ENV}"
                ),
            )),
        },
        other => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unknown {BACKEND_ENV} '{other}'; use 'auto', 'bwrap' or 'landlock'"),
        )),
    }
}

#[cfg(target_os = "linux")]
fn bwrap_missing() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        "sandbox unavailable: bubblewrap (bwrap) is not installed, so the command was not run; \
		 install bubblewrap, or set HARNESS_SANDBOX_BACKEND=landlock on a kernel with Landlock ABI 4 \
		 or newer",
    )
}

/// `HARNESS_SANDBOX_BACKEND` names a Linux backend only. On macOS an explicit
/// request for one is an error rather than a silently ignored setting.
#[cfg(target_os = "macos")]
fn check_macos_backend_override() -> Result<(), String> {
    let requested = std::env::var("HARNESS_SANDBOX_BACKEND").ok();
    match requested
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        None | Some("auto" | "sandbox-exec") => Ok(()),
        Some(other) => Err(format!(
            "HARNESS_SANDBOX_BACKEND='{other}' is not supported on macOS; this host uses \
			 sandbox-exec, and 'bwrap'/'landlock' are Linux-only"
        )),
    }
}

/// The Landlock ABI the running kernel reports, or `None` when Landlock is not
/// built in or not enabled.
///
/// This is the module's one direct syscall, and it exists only because the
/// `landlock` crate deliberately hides the number: there, behaviour is driven by
/// the access rights a caller requests, not by a version, because rules that
/// differ between kernels are how a sandbox becomes unpredictable. Here the
/// number is used for the `/doctor` line and for the network gate (network rules
/// do not exist before ABI 4), while every rule itself is expressed through the
/// crate.
#[cfg(target_os = "linux")]
fn landlock_abi() -> Option<i32> {
    const LANDLOCK_CREATE_RULESET_VERSION: u32 = 1;
    // `landlock_create_ruleset(NULL, 0, LANDLOCK_CREATE_RULESET_VERSION)` returns
    // the ABI level, or `-1` with EOPNOTSUPP/ENOSYS when Landlock is unavailable.
    let abi = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<libc::c_void>(),
            0usize,
            LANDLOCK_CREATE_RULESET_VERSION,
        )
    };
    (abi > 0).then_some(abi as i32)
}

/// Builds the ruleset the child will impose on itself.
///
/// Landlock is allow-only: a path that no rule covers is inaccessible, which is
/// the same shape as bwrap's whitelist root. `HardRequirement` makes the kernel
/// refuse the ruleset when it cannot enforce a requested right, so an older
/// kernel fails the command instead of quietly sandboxing less.
#[cfg(target_os = "linux")]
fn landlock_ruleset(
    project: &Path,
    grants: &[AccessGrant],
    network_allowed: bool,
    abi: i32,
) -> io::Result<landlock::RulesetCreated> {
    use landlock::{
        ABI, Access, AccessFs, AccessNet, CompatLevel, Compatible, Ruleset, RulesetAttr,
    };

    let abi = ABI::from(abi);
    let read = AccessFs::from_read(abi);
    let all = AccessFs::from_all(abi);

    let mut ruleset = Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        // Handle every right this ABI defines, so nothing is left outside the
        // ruleset and therefore unconfined.
        .handle_access(all)
        .map_err(landlock_error)?;
    if !network_allowed {
        // A handled right with no rule is a denial. Network rights start at ABI 4,
        // which `choose_backend` has already required.
        ruleset = ruleset
            .handle_access(AccessNet::from_all(ABI::V4))
            .map_err(landlock_error)?;
    }
    let mut ruleset = ruleset.create().map_err(landlock_error)?;

    // The system tree, read and execute only — the same skeleton bwrap mounts
    // read-only. `/proc` is deliberately absent: a path outside every rule is
    // inaccessible, and granting `/proc` would hand back
    // `/proc/<harness-pid>/environ`, the leak `--unshare-pid` closes. Tools that
    // need procfs therefore fail here, which is the narrower boundary rather than
    // an oversight; see `docs/sandbox.md`.
    for dir in ["/usr", "/etc", "/opt", "/sys"] {
        let path = Path::new(dir);
        if path.is_dir() {
            ruleset = add_landlock_rule(ruleset, path, read)?;
        }
    }
    // `/dev/null`, `/dev/urandom`, ... live here, and output redirection needs to
    // open them for writing. `/dev/shm` is writable for the same reason bwrap's
    // `/dev` is: a build that cannot use shared memory fails in confusing ways.
    let dev = Path::new("/dev");
    if dev.is_dir() {
        ruleset = add_landlock_rule(ruleset, dev, read | AccessFs::WriteFile)?;
    }
    let shm = Path::new("/dev/shm");
    if shm.is_dir() {
        ruleset = add_landlock_rule(ruleset, shm, all)?;
    }

    // The launch project and `/tmp` are read-write, like the bwrap binds.
    ruleset = add_landlock_rule(ruleset, project, all)?;
    ruleset = add_landlock_rule(ruleset, Path::new("/tmp"), all)?;

    // The read-only re-binds bwrap performs after masking the home directory.
    if let Some(home) = std::env::home_dir() {
        let cargo_home = std::env::var_os("CARGO_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".cargo"));
        let rustup_home = std::env::var_os("RUSTUP_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".rustup"));
        for path in [home.join(".agents/skills"), cargo_home, rustup_home] {
            if path.is_dir() {
                ruleset = add_landlock_rule(ruleset, &path, read)?;
            }
        }
    }

    // Session grants last. Landlock rules are a union, not a stack, so a read-only
    // grant *inside* the writable project cannot narrow it — a semantic difference
    // from bwrap's deepest-last mounts, and why a read grant here is a grant and
    // never a revoke.
    for grant in ordered_grants(grants) {
        let access = if grant.write { all } else { read };
        ruleset = add_landlock_rule(ruleset, Path::new(&grant.path), access)?;
    }
    Ok(ruleset)
}

#[cfg(target_os = "linux")]
fn add_landlock_rule(
    ruleset: landlock::RulesetCreated,
    path: &Path,
    access: landlock::BitFlags<landlock::AccessFs>,
) -> io::Result<landlock::RulesetCreated> {
    use landlock::{PathBeneath, PathFd, RulesetCreatedAttr};
    let fd = PathFd::new(path).map_err(landlock_error)?;
    ruleset
        .add_rule(PathBeneath::new(fd, access))
        .map_err(landlock_error)
}

#[cfg(target_os = "linux")]
fn landlock_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::Other, format!("landlock: {error}"))
}

/// Applies the ruleset in the child, between `fork` and `exec`.
///
/// `pre_exec` runs there, and returning an error aborts the exec: that is the
/// fail-closed property, since the command then never starts unrestricted. Only
/// syscalls happen on the success path; the error path formats a message, which
/// technically may allocate after a fork, and is accepted because the alternative
/// is a silent unconfined child.
#[cfg(target_os = "linux")]
fn attach_landlock(cmd: &mut Command, ruleset: landlock::RulesetCreated) {
    use landlock::RulesetStatus;
    use std::os::unix::process::CommandExt;
    let mut slot = Some(ruleset);
    unsafe {
        cmd.pre_exec(move || {
            let Some(ruleset) = slot.take() else {
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    "landlock: the ruleset was already applied",
                ));
            };
            let status = ruleset.restrict_self().map_err(landlock_error)?;
            if status.ruleset != RulesetStatus::FullyEnforced {
                return Err(landlock_error(format!(
                    "the ruleset was not fully enforced ({:?})",
                    status.ruleset
                )));
            }
            Ok(())
        });
    }
}

/// The home directory is denied rather than removed under Landlock, but it is
/// just as unreachable: no rule covers it. Reported with the same meaning the
/// bwrap mask has — "this command cannot see it".
#[cfg(target_os = "linux")]
fn landlock_masked_home() -> Vec<String> {
    std::env::home_dir()
        .filter(|home| home.is_dir())
        .map(|home| vec![home.display().to_string()])
        .unwrap_or_default()
}

/// `/run` is not granted, so the ssh-agent and session bus are unreachable.
///
/// `/tmp/.X11-unix` is *not* reported: `/tmp` is granted read-write, so the X11
/// socket stays reachable under this backend. Landlock has no deny rule to close
/// it, which is one reason the backend is opt-in; see `docs/sandbox.md`.
#[cfg(target_os = "linux")]
fn landlock_masked_runtime() -> Vec<String> {
    if Path::new("/run").is_dir() {
        vec!["/run".to_string()]
    } else {
        Vec::new()
    }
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
/// commands in the default profile, including the `system-cmd` inspection
/// utilities. `uname` and `df` live under the mounted `/usr` system root on
/// supported Linux installations, so they require no custom-prefix mount.
#[cfg(target_os = "linux")]
const ALLOWED_PROGRAMS: &[&str] = &[
    "git", "pwd", "echo", "printf", "test", "true", "false", "head", "tail", "wc", "sort", "uniq",
    "cut", "tr", "uname", "df",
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
    [
        "/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32", "/etc", "/opt", "/sys",
    ]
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

/// Variables a sandboxed Windows command may inherit.
///
/// Deliberately not the Unix list: Windows cannot start even `cmd.exe` without
/// `SystemRoot` and `ComSpec`, and its shell tooling keys off `PATHEXT`,
/// `ProgramFiles*` and `SystemDrive`. `USERPROFILE` is passed as a *path* even
/// though the AppContainer denies the directory, because tools expect the
/// variable to exist; nothing under it is reachable.
#[cfg(windows)]
const SANDBOX_ENV_WINDOWS: &[&str] = &[
    "SystemRoot",
    "windir",
    "SystemDrive",
    "ComSpec",
    "PATHEXT",
    "PATH",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "HOME",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramData",
    "CommonProgramFiles",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "LANG",
    "LANGUAGE",
    "TZ",
    "CARGO_HOME",
    "RUSTUP_HOME",
];

/// Replaces the child environment with [`SANDBOX_ENV_WINDOWS`] plus `LC_*`.
///
/// The harness carries provider keys, so a deny-list would have to name every
/// secret and a new one would leak until it was added. The environment block is
/// rebuilt from these pairs in `sandbox/windows.rs`.
#[cfg(windows)]
fn apply_sandbox_env_windows(cmd: &mut Command) {
    cmd.env_clear();
    for &name in SANDBOX_ENV_WINDOWS {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    for (name, value) in std::env::vars_os() {
        if name.to_string_lossy().to_uppercase().starts_with("LC_") {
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
