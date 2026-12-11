//! The Windows backend: an AppContainer profile plus a Job Object.
//!
//! Windows has no `bwrap`/`sandbox-exec` equivalent, so this module builds the
//! confinement itself:
//!
//! * **AppContainer** is the filesystem and network boundary. A profile SID is
//!   granted access to the launch directory, the temp directory and the
//!   session's `AccessGrant`s, and nothing else. With no `internetClient` /
//!   `privateNetworkClientServer` capability the child cannot open a socket,
//!   which is the `--unshare-net` equivalent. `%USERPROFILE%` is *not* granted,
//!   so the home directory is denied rather than removed — the same shape as
//!   the Landlock backend.
//! * **Job Object** is the lifecycle and resource boundary. It is the Windows
//!   term for `--die-with-parent` (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`), the
//!   process ceiling and the memory ceiling, and `TerminateJobObject` kills the
//!   whole tree on a timeout.
//!
//! `std::process::Command` cannot be used to spawn the child: an AppContainer
//! token travels in a `PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES` attribute,
//! and `CommandExt::raw_attribute` is still unstable. Everything below therefore
//! goes through `CreateProcessW` directly. Pipes, the environment block and the
//! argument quoting are all explicit for the same reason.
//!
//! AppContainer has no "mask": a path outside every grant simply fails with
//! `ACCESS_DENIED`. Grants are additive ACL entries, so — exactly like Landlock
//! — a read-only grant inside a writable directory cannot narrow it.

use super::*;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{FromRawHandle, RawHandle};
use std::os::windows::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

use windows_sys::Win32::{
    Foundation::{
        CloseHandle, GetLastError, LocalFree, SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Security::{
        Authorization::{ConvertSidToStringSidW, ConvertStringSidToSidW},
        PSID, SECURITY_ATTRIBUTES, SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES,
    },
    Security::Isolation::{
        CreateAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
    },
    Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    },
    System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_JOB_TIME,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
    },
    System::Pipes::CreatePipe,
    System::SystemServices::SE_GROUP_ENABLED,
    System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
        InitializeProcThreadAttributeList, ResumeThread, TerminateProcess, UpdateProcThreadAttribute,
        WaitForSingleObject, CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
        EXTENDED_STARTUPINFO_PRESENT, INFINITE, PROCESS_INFORMATION,
        PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, STARTF_USESTDHANDLES, STARTUPINFOEXW,
        STARTUPINFOW,
    },
};

/// The profile name. Stable so every command reuses one profile instead of
/// creating a new one (and a new set of ACL entries) per spawn.
const APP_CONTAINER_NAME: &str = "my-rust-harness-sandbox";

/// `HRESULT_FROM_WIN32(ERROR_ALREADY_EXISTS)`; `CreateAppContainerProfile`
/// reports a second creation of the same name this way.
const HRESULT_ALREADY_EXISTS: i32 = 0x8007_00B7u32 as i32;

/// Capability SIDs an explicit network grant turns on:
/// `internetClient` and `privateNetworkClientServer`. The harness's network
/// grant is all-or-nothing, so both are added together.
const NETWORK_CAPABILITIES: [&str; 2] = ["S-1-15-3-1", "S-1-15-3-2"];

static PROFILE: OnceLock<Result<Profile, String>> = OnceLock::new();

fn profile() -> Result<&'static Profile, String> {
    PROFILE
        .get_or_init(Profile::create)
        .as_ref()
        .map_err(|error| error.clone())
}

/// The AppContainer profile, created once per process.
///
/// The SIDs are process-lifetime allocations: `FreeSid` would invalidate the
/// pointer a running command's attribute list still references, and freeing at
/// exit buys nothing. A handful of bytes for the life of the harness.
struct Profile {
    sid: PSID,
    sid_string: String,
    /// One entry per capability, only used when a network grant is present.
    capability_sids: Vec<SID_AND_ATTRIBUTES>,
}

// SAFETY: the SIDs are immutable after `Profile::create` and are only read by
// `CreateProcessW`; a `OnceLock` needs the value to be `Send + Sync`.
unsafe impl Send for Profile {}
unsafe impl Sync for Profile {}

impl Profile {
    fn create() -> Result<Self, String> {
        let name = wide(APP_CONTAINER_NAME);
        let mut sid: PSID = std::ptr::null_mut();
        // SAFETY: `name` is NUL-terminated, the optional pointers are null, and
        // `sid` is a valid out-parameter.
        let created = unsafe {
            CreateAppContainerProfile(
                name.as_ptr(),
                name.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                &mut sid,
            )
        };
        if created == HRESULT_ALREADY_EXISTS {
            // SAFETY: same arguments as above; deriving an existing profile.
            let derived = unsafe {
                DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid)
            };
            if derived < 0 {
                return Err(format!(
                    "sandbox unavailable: the AppContainer profile '{APP_CONTAINER_NAME}' exists but \
                     its SID could not be resolved (error {}), so the command was not run",
                    last_error()
                ));
            }
        } else if created < 0 {
            return Err(format!(
                "sandbox unavailable: could not create the AppContainer profile \
                 '{APP_CONTAINER_NAME}' (HRESULT {created:#x}, error {}), so the command was not \
                 run; AppContainers require Windows 8 or newer",
                last_error()
            ));
        }
        if sid.is_null() {
            return Err(
                "sandbox unavailable: the AppContainer profile has no SID, so the command was not \
                 run"
                    .to_string(),
            );
        }
        let sid_string = sid_to_string(sid)?;
        let mut capability_sids = Vec::new();
        for value in NETWORK_CAPABILITIES {
            // SAFETY: `value` is NUL-terminated and `capability` is a valid
            // out-parameter.
            let mut capability: PSID = std::ptr::null_mut();
            let converted = unsafe {
                ConvertStringSidToSidW(wide(value).as_ptr(), &mut capability)
            };
            if converted != 0 && !capability.is_null() {
                capability_sids.push(SID_AND_ATTRIBUTES {
                    Sid: capability,
                    Attributes: SE_GROUP_ENABLED as u32,
                });
            }
        }
        Ok(Self {
            sid,
            sid_string,
            capability_sids,
        })
    }

    /// A `SECURITY_CAPABILITIES` that keeps its capability array alive.
    fn capabilities(&self, network: bool) -> Capabilities {
        let mut sids = if network {
            self.capability_sids.clone()
        } else {
            Vec::new()
        };
        let caps = SECURITY_CAPABILITIES {
            AppContainerSid: self.sid,
            Capabilities: sids.as_mut_ptr(),
            CapabilityCount: sids.len() as u32,
            Reserved: 0,
        };
        Capabilities { _sids: sids, caps }
    }
}

/// A `SECURITY_CAPABILITIES` together with the array it points into. Moving the
/// struct moves the `Vec`'s pointer, not the heap allocation, so the pointer
/// inside `caps` stays valid.
struct Capabilities {
    _sids: Vec<SID_AND_ATTRIBUTES>,
    caps: SECURITY_CAPABILITIES,
}

/// Checks that the backend is usable and applies the grants for `project`.
///
/// Called from [`SandboxedCommand::new`](super::SandboxedCommand::new) so a
/// missing profile or an ungrantable directory refuses the command up front,
/// the same place the other backends resolve theirs. `/doctor` shares
/// [`availability`], which performs the same profile lookup.
pub(super) fn prepare(project: &Path) -> io::Result<()> {
    profile().map_err(unsupported)?;
    grant_paths(project, &access_grants()).map_err(unsupported)
}

/// Describes the backend for `/doctor`, without touching any grant.
pub(super) fn availability() -> Result<String, String> {
    profile()?;
    let limits = ResourceLimits::from_env();
    Ok(format!(
        "appcontainer (profile {APP_CONTAINER_NAME}); {} via a job object",
        limits.describe()
    ))
}

/// Grants the AppContainer SID access to the directories a command may see, and
/// refuses if any grant cannot be applied.
///
/// `icacls` is used deliberately for the first implementation: it is present on
/// every supported Windows and reads far more clearly than
/// `SetNamedSecurityInfoW` with a hand-built ACL. An ACE left behind by a grant
/// is a permanent, per-directory side effect of running a confined command; the
/// profile name is stable so the same ACE is reused rather than duplicated.
pub(super) fn grant_paths(
    project: &Path,
    grants: &[AccessGrant],
) -> Result<(), String> {
    let profile = profile()?;
    grant(profile, project, true)?;
    // The child needs a writable temp directory; `%TEMP%` lives under the user
    // profile, which is otherwise denied.
    grant(profile, &std::env::temp_dir(), true)?;
    for grant_request in grants.iter().filter(|grant| !grant.network) {
        let path = Path::new(&grant_request.path);
        // A stale grant is skipped, exactly like the bwrap backend: bubblewrap
        // cannot bind a missing path, and `icacls` cannot grant one.
        if path.exists() {
            grant(profile, path, grant_request.write)?;
        }
    }
    // Read-only access to what a build needs. They live under `%USERPROFILE%`,
    // which the AppContainer otherwise cannot read.
    if let Some(home) = std::env::home_dir() {
        let cargo_home = std::env::var_os("CARGO_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".cargo"));
        let rustup_home = std::env::var_os("RUSTUP_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".rustup"));
        // `skills/` stops below `.agents`, because `config.json` beside it holds
        // the provider API keys.
        for path in [home.join(".agents").join("skills"), cargo_home, rustup_home] {
            if path.is_dir() {
                grant(profile, &path, false)?;
            }
        }
    }
    Ok(())
}

/// One `icacls` call per path, remembered process-wide. The ACE persists, so a
/// second command does not need to touch the ACL again.
fn grant(profile: &Profile, path: &Path, write: bool) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    let key = format!("{}\u{0}{write}", path.display());
    {
        let mut granted = granted_paths()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if granted.contains(&key) {
            return Ok(());
        }
        // Kept under the lock so two threads cannot run `icacls` on the same
        // path at once; the call is short and only happens once per directory.
        let permission = if write { "(OI)(CI)M" } else { "(OI)(CI)RX" };
        let rule = format!("*{}:{}", profile.sid_string, permission);
        let output = Command::new("icacls")
            .arg(path)
            .arg("/grant")
            .arg(&rule)
            .arg("/Q")
            .stdin(Stdio::null())
            .output()
            .map_err(|error| {
                format!(
                    "sandbox unavailable: could not run icacls to grant '{}' to the AppContainer: \
                     {error}",
                    path.display()
                )
            })?;
        if !output.status.success() {
            let detail = String::from_utf8_lossy(&output.stderr);
            let detail = detail.trim();
            return Err(format!(
                "sandbox unavailable: icacls could not grant '{}' to the AppContainer{}",
                path.display(),
                if detail.is_empty() {
                    String::new()
                } else {
                    format!(": {detail}")
                }
            ));
        }
        granted.insert(key);
    }
    Ok(())
}

static GRANTED: OnceLock<Mutex<std::collections::HashSet<String>>> = OnceLock::new();

fn granted_paths() -> &'static Mutex<std::collections::HashSet<String>> {
    GRANTED.get_or_init(|| Mutex::new(std::collections::HashSet::new()))
}

/// Spawns a command under the AppContainer profile and a Job Object.
pub(super) fn spawn(
    command: &mut Command,
    limits: ResourceLimits,
) -> io::Result<SpawnedCommand> {
    let profile = profile().map_err(unsupported)?;
    let project = command
        .get_current_dir()
        .map(Path::to_path_buf)
        .unwrap_or(std::env::current_dir()?);
    let grants = access_grants();
    grant_paths(&project, &grants).map_err(unsupported)?;

    let network = grants.iter().any(|grant| grant.network);
    if network && profile.capability_sids.is_empty() {
        return Err(unsupported(
            "sandbox unavailable: a network grant was requested, but this system could not \
             resolve the AppContainer network capability SIDs, so the command was not run"
                .to_string(),
        ));
    }
    let capabilities = profile.capabilities(network);
    let mut attributes = AttributeList::new(&capabilities.caps)?;

    // Pipes: the read ends stay in the harness; the write ends are inherited by
    // the child and closed here after the spawn so EOF arrives when it exits.
    let (stdout_read, stdout_write) = pipe()?;
    let (stderr_read, stderr_write) = pipe()?;
    let stdin = nul()?;

    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = stdin;
    startup.StartupInfo.hStdOutput = stdout_write;
    startup.StartupInfo.hStdError = stderr_write;
    startup.lpAttributeList = attributes.ptr();

    let mut command_line = command_line(command);
    let environment = environment_block(command);
    let cwd = wide_os(project.as_os_str());
    let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

    // SAFETY: every pointer is valid for the duration of the call: the command
    // line and environment are NUL-terminated buffers, the startup block and
    // attribute list are built above, and `process` is a valid out-parameter.
    let created = unsafe {
        CreateProcessW(
            std::ptr::null(),
            command_line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
            // Suspended so the job is attached before the command can start a
            // child or exit: assigning an already-finished process fails, and a
            // fast command would then look like a backend failure.
            EXTENDED_STARTUPINFO_PRESENT
                | CREATE_UNICODE_ENVIRONMENT
                | CREATE_NO_WINDOW
                | CREATE_SUSPENDED,
            environment.as_ptr() as *const std::ffi::c_void,
            cwd.as_ptr(),
            &startup as *const STARTUPINFOEXW as *const STARTUPINFOW,
            &mut process,
        )
    };

    close(stdin);
    close(stdout_write);
    close(stderr_write);
    drop(attributes);

    if created == 0 {
        close(stdout_read);
        close(stderr_read);
        let error = last_error();
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!(
                "sandbox unavailable: CreateProcessW refused to start the command in an \
                 AppContainer (error {error}); the command was not run"
            ),
        ));
    }
    let job = match create_job(limits).and_then(|job| assign_job(job, process.hProcess)) {
        Ok(job) => job,
        Err(error) => {
            // A process without its job has no tree kill and no ceiling. Refuse
            // rather than run with less than the backend promises.
            let _ = unsafe { TerminateProcess(process.hProcess, 1) };
            let _ = unsafe { WaitForSingleObject(process.hProcess, 1_000) };
            close(process.hThread);
            close(process.hProcess);
            close(stdout_read);
            close(stderr_read);
            return Err(error);
        }
    };
    // SAFETY: `hThread` is the suspended thread of the child just created.
    if unsafe { ResumeThread(process.hThread) } == u32::MAX {
        let error = io::Error::last_os_error();
        let _ = unsafe { TerminateJobObject(job, 1) };
        let _ = unsafe { TerminateProcess(process.hProcess, 1) };
        let _ = unsafe { WaitForSingleObject(process.hProcess, 1_000) };
        close(job);
        close(process.hThread);
        close(process.hProcess);
        close(stdout_read);
        close(stderr_read);
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!("sandbox unavailable: the confined command could not be resumed: {error}"),
        ));
    }
    close(process.hThread);

    let stdout = Arc::new(Mutex::new(Vec::new()));
    let stderr = Arc::new(Mutex::new(Vec::new()));
    let readers = Arc::new(AtomicUsize::new(0));

    // SAFETY: the pipe read handles are owned by this process and are handed to
    // exactly one reader thread each.
    let stdout_pipe = unsafe { std::fs::File::from_raw_handle(stdout_read as RawHandle) };
    let stderr_pipe = unsafe { std::fs::File::from_raw_handle(stderr_read as RawHandle) };
    readers.fetch_add(1, Ordering::SeqCst);
    read_in_background(stdout_pipe, Arc::clone(&stdout), Arc::clone(&readers));
    readers.fetch_add(1, Ordering::SeqCst);
    read_in_background(stderr_pipe, Arc::clone(&stderr), Arc::clone(&readers));

    Ok(SpawnedCommand {
        child: ChildProcess {
            inner: WinChild {
                process: process.hProcess,
                job: Some(job),
                id: process.dwProcessId,
            },
        },
        stdout,
        stderr,
        readers,
    })
}

fn unsupported(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, message)
}

/// The child process, as the backend owns it.
pub(super) struct WinChild {
    process: HANDLE,
    job: Option<HANDLE>,
    id: u32,
}

impl WinChild {
    pub(super) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        // SAFETY: `process` is an open process handle owned by this value.
        match unsafe { WaitForSingleObject(self.process, 0) } {
            WAIT_OBJECT_0 => Ok(Some(self.exit_status()?)),
            WAIT_TIMEOUT => Ok(None),
            _ => Err(io::Error::last_os_error()),
        }
    }

    fn exit_status(&self) -> io::Result<ExitStatus> {
        let mut code: u32 = 0;
        // SAFETY: `process` is an open handle and `code` is a valid out-parameter.
        if unsafe { GetExitCodeProcess(self.process, &mut code) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(ExitStatus::from_raw(code))
    }

    fn wait(&mut self) -> io::Result<ExitStatus> {
        // SAFETY: an open process handle.
        if unsafe { WaitForSingleObject(self.process, INFINITE) } != WAIT_OBJECT_0 {
            return Err(io::Error::last_os_error());
        }
        self.exit_status()
    }

    pub(super) fn kill(&mut self) {
        // Terminating the job closes every process it contains; the direct
        // `TerminateProcess` covers the window before the assignment (and a job
        // the system refused to nest).
        if let Some(job) = self.job {
            // SAFETY: an open job handle owned by this value.
            let _ = unsafe { TerminateJobObject(job, 1) };
        }
        // SAFETY: an open process handle owned by this value.
        let _ = unsafe { TerminateProcess(self.process, 1) };
        let _ = self.wait();
    }

    pub(super) fn id(&self) -> u32 {
        self.id
    }
}

impl Drop for WinChild {
    fn drop(&mut self) {
        if let Some(job) = self.job.take() {
            // `KILL_ON_JOB_CLOSE`: a dropped job takes any surviving child with
            // it, which is the `--die-with-parent` equivalent.
            close(job);
        }
        close(self.process);
    }
}

fn create_job(limits: ResourceLimits) -> io::Result<HANDLE> {
    // SAFETY: both optional arguments are null, so the defaults apply.
    let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if job.is_null() {
        return Err(unsupported(format!(
            "sandbox unavailable: could not create the job object (error {}), so the command was \
             not run",
            last_error()
        )));
    }
    // SAFETY: all-zero is a valid `JOBOBJECT_EXTENDED_LIMIT_INFORMATION`.
    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if limits.processes > 0 {
        info.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
        info.BasicLimitInformation.ActiveProcessLimit = limits.processes.min(u32::MAX as u64) as u32;
    }
    if limits.address_space_bytes > 0 {
        info.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY;
        info.ProcessMemoryLimit = limits.address_space_bytes.min(usize::MAX as u64) as usize;
        // A job-wide ceiling keeps a fork bomb from multiplying the per-process
        // one.
        info.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
        info.JobMemoryLimit = limits.address_space_bytes.min(usize::MAX as u64) as usize;
    }
    if limits.cpu_seconds > 0 {
        // `PerJobUserTimeLimit` is in 100 ns units and sums across the job.
        info.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_JOB_TIME;
        info.BasicLimitInformation.PerJobUserTimeLimit = limits
            .cpu_seconds
            .saturating_mul(10_000_000)
            .min(i64::MAX as u64) as i64;
    }
    // SAFETY: `info` is a fully initialized struct of the size passed.
    let set = unsafe {
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    if set == 0 {
        close(job);
        return Err(unsupported(format!(
            "sandbox unavailable: could not apply the configured resource limits to the job \
             object (error {}), so the command was not run; disable them with \
             HARNESS_SANDBOX_MEMORY_MB=0 and the other HARNESS_SANDBOX_* variables",
            last_error()
        )));
    }
    Ok(job)
}

fn assign_job(job: HANDLE, process: HANDLE) -> io::Result<HANDLE> {
    // SAFETY: both handles are open and owned by the caller.
    if unsafe { AssignProcessToJobObject(job, process) } == 0 {
        let error = last_error();
        close(job);
        return Err(unsupported(format!(
            "sandbox unavailable: could not place the command in a job object (error {error}), so \
             it was killed instead of being run without the timeout and resource guarantees"
        )));
    }
    Ok(job)
}

/// Builds and applies a `PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES` list.
struct AttributeList {
    /// `usize` storage so the buffer is pointer-aligned, which
    /// `InitializeProcThreadAttributeList` requires.
    raw: Vec<usize>,
}

impl AttributeList {
    fn new(capabilities: &SECURITY_CAPABILITIES) -> io::Result<Self> {
        let mut size: usize = 0;
        // SAFETY: the first call with a null list only reports the required size.
        unsafe {
            InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size);
        }
        if size == 0 {
            return Err(io::Error::last_os_error());
        }
        let words = size.div_ceil(std::mem::size_of::<usize>());
        let mut raw = vec![0usize; words];
        let list = raw.as_mut_ptr() as *mut std::ffi::c_void;
        // SAFETY: `list` points at `words * size_of::<usize>() >= size` bytes.
        if unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut size) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `capabilities` outlives the list (both live until the spawn),
        // and `list` was initialized successfully above.
        let updated = unsafe {
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
                capabilities as *const _ as *const std::ffi::c_void,
                std::mem::size_of::<SECURITY_CAPABILITIES>(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if updated == 0 {
            // SAFETY: `list` was initialized above.
            unsafe { DeleteProcThreadAttributeList(list) };
            return Err(io::Error::last_os_error());
        }
        Ok(Self { raw })
    }

    fn ptr(&mut self) -> *mut std::ffi::c_void {
        self.raw.as_mut_ptr() as *mut std::ffi::c_void
    }
}

impl Drop for AttributeList {
    fn drop(&mut self) {
        // SAFETY: this is the initialized list allocated by `new`.
        unsafe { DeleteProcThreadAttributeList(self.ptr()) };
    }
}

/// `KEY=VALUE\0…\0\0`, built from the command's allowlisted environment. The
/// harness's own environment carries provider keys, so `env_clear` plus the
/// Windows allowlist is what reaches the child — the same rule the Unix
/// backends follow.
fn environment_block(command: &Command) -> Vec<u16> {
    let mut block = Vec::new();
    for (key, value) in command.get_envs() {
        let Some(value) = value else {
            continue;
        };
        block.extend(key.encode_wide());
        block.push(b'=' as u16);
        block.extend(value.encode_wide());
        block.push(0);
    }
    // A block ends with a double NUL; an empty one is just the pair.
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    block
}

/// The `lpCommandLine` string: argv[0] followed by every argument, quoted with
/// the MSVC CRT rules so a path containing spaces or quotes survives.
fn command_line(command: &Command) -> Vec<u16> {
    let mut line = String::new();
    quote_into(&mut line, &command.get_program().to_string_lossy());
    for argument in command.get_args() {
        line.push(' ');
        quote_into(&mut line, &argument.to_string_lossy());
    }
    wide(&line)
}

fn quote_into(line: &mut String, argument: &str) {
    if !argument.is_empty() && !argument.chars().any(|ch| ch == ' ' || ch == '\t' || ch == '"') {
        line.push_str(argument);
        return;
    }
    line.push('"');
    let mut backslashes = 0usize;
    for ch in argument.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                // Backslashes before a quote are escaped, then the quote itself.
                line.extend(std::iter::repeat('\\').take(backslashes * 2 + 1));
                line.push('"');
                backslashes = 0;
            }
            _ => {
                line.extend(std::iter::repeat('\\').take(backslashes));
                line.push(ch);
                backslashes = 0;
            }
        }
    }
    line.extend(std::iter::repeat('\\').take(backslashes * 2));
    line.push('"');
}

fn pipe() -> io::Result<(HANDLE, HANDLE)> {
    // The write end is inheritable; the read end is made private immediately so
    // a grandchild cannot keep it open.
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: 1,
    };
    let mut read: HANDLE = std::ptr::null_mut();
    let mut write: HANDLE = std::ptr::null_mut();
    // SAFETY: both out-parameters are valid and `attributes` is initialized.
    if unsafe { CreatePipe(&mut read, &mut write, &mut attributes, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `read` is an open handle.
    unsafe { SetHandleInformation(read, HANDLE_FLAG_INHERIT, 0) };
    Ok((read, write))
}

/// `NUL`, opened for reading and inherited as the child's stdin. A tool must
/// never consume the harness's terminal input, exactly like `/dev/null` on Unix.
fn nul() -> io::Result<HANDLE> {
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: 1,
    };
    let name = wide("NUL");
    // SAFETY: `name` is NUL-terminated and `attributes` is initialized.
    // `GENERIC_READ` is 0x8000_0000.
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            0x8000_0000,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            &mut attributes,
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if handle == (-1isize) as HANDLE {
        return Err(io::Error::last_os_error());
    }
    Ok(handle)
}

fn close(handle: HANDLE) {
    if !handle.is_null() && handle != (-1isize) as HANDLE {
        // SAFETY: callers only pass handles they own.
        unsafe { CloseHandle(handle) };
    }
}

fn sid_to_string(sid: PSID) -> Result<String, String> {
    let mut wide_sid: *mut u16 = std::ptr::null_mut();
    // SAFETY: `sid` is a valid SID and `wide_sid` is a valid out-parameter.
    let converted = unsafe { ConvertSidToStringSidW(sid, &mut wide_sid) };
    if converted == 0 || wide_sid.is_null() {
        return Err(format!(
            "sandbox unavailable: the AppContainer SID could not be formatted (error {}), so the \
             command was not run",
            last_error()
        ));
    }
    // SAFETY: `wide_sid` is a NUL-terminated allocation of at least one u16.
    let value = unsafe {
        let mut length = 0usize;
        while *wide_sid.add(length) != 0 {
            length += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(wide_sid, length))
    };
    // SAFETY: `ConvertSidToStringSidW` allocates with `LocalAlloc`.
    unsafe { LocalFree(wide_sid as *mut std::ffi::c_void) };
    Ok(value)
}

fn last_error() -> u32 {
    // SAFETY: no allocation or FFI after the failing call, so the thread-local
    // last-error value is still the one that call set.
    unsafe { GetLastError() }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_os(value: &std::ffi::OsStr) -> Vec<u16> {
    value.encode_wide().chain(std::iter::once(0)).collect()
}
