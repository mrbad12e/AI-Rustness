use super::*;

use permissions::admin::{AdminCommand, AdminOperation, AdminSettings};

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The `[administration]` settings, installed once at startup from the **user's**
/// `~/.agents/config.toml`.
///
/// A process-wide handle for the same reason `disabled_tools` is one: the turn
/// loop, the tool catalog and `/admin` must agree, and `execute_tool`'s
/// signature stays stable. Never set from the project file — that file may
/// narrow access, not grant it.
static ADMIN: OnceLock<AdminSettings> = OnceLock::new();

/// Installs the settings. The first call wins; a second is a no-op.
pub fn set_admin_settings(settings: AdminSettings) -> bool {
    ADMIN.set(settings).is_ok()
}

/// The settings in effect. Disabled until the binary installs the user's own.
pub fn admin_settings() -> &'static AdminSettings {
    ADMIN.get_or_init(AdminSettings::default)
}

/// Renders the result of one request as a `key=value` line the model can parse.
///
/// A target with whitespace in it (a `privileged` command line) is quoted: the
/// line's whole point is that the model can split it without guessing, and
/// `target=sudo -n apt-get install jq status=...` cannot be split.
fn quoted_target(target: &str) -> String {
    if target.chars().any(char::is_whitespace) {
        format!("{target:?}")
    } else {
        target.to_string()
    }
}

/// Whether the user enabled administrative requests.
pub fn admin_enabled() -> bool {
    admin_settings().enabled
}

/// Renders one administrative request for the transcript and the audit log.
///
/// A fixed key=value line rather than prose, because the model reads it back and
/// must be able to tell "the user did it" from "the user refused" without
/// interpreting a sentence.
pub fn admin_result(
    operation: AdminOperation,
    target: &str,
    outcome: permissions::admin::AdminOutcome,
    verified: bool,
) -> String {
    format!(
        "operation={} target={} status={} verified={}",
        operation.as_str(),
        quoted_target(target),
        outcome.as_str(),
        verified
    )
}

/// A package manager this build knows how to drive in `os-managed` mode.
///
/// The set is closed on purpose. Each variant is one program with one fixed
/// argument list per operation, so "which package manager" can never become
/// "which command line": the model chooses an operation and a target, and this
/// type chooses the rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageManager {
    AptGet,
    Dnf,
    Pacman,
    Zypper,
}

impl PackageManager {
    /// Every manager [`PackageManager::parse`] accepts, in the order `/admin`
    /// and an error message list them.
    pub const ALL: [PackageManager; 4] = [Self::AptGet, Self::Dnf, Self::Pacman, Self::Zypper];

    /// The config/`sudoers` spelling, which is also the program name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AptGet => "apt-get",
            Self::Dnf => "dnf",
            Self::Pacman => "pacman",
            Self::Zypper => "zypper",
        }
    }

    /// Parses a config value, tolerating the common short spellings (`apt`,
    /// `yum`). Anything else is `None`, so a typo is a warning rather than a
    /// silent fallback to a manager this host does not have.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "apt" | "apt-get" | "aptget" => Some(Self::AptGet),
            "dnf" | "yum" => Some(Self::Dnf),
            "pacman" => Some(Self::Pacman),
            "zypper" => Some(Self::Zypper),
            _ => None,
        }
    }

    /// Picks a manager from the text of `/etc/os-release`.
    ///
    /// `ID` is tried before `ID_LIKE`, because a derivative (`linuxmint`) names
    /// its own family in `ID_LIKE` and a distribution that lists several parents
    /// should be read in the order it wrote them.
    pub fn detect(os_release: &str) -> Option<Self> {
        let field = |key: &str| {
            os_release
                .lines()
                .find_map(|line| line.trim().strip_prefix(key))
                .map(|rest| {
                    rest.trim_start_matches(['=', ' '])
                        .trim_matches(['"', '\''])
                        .to_ascii_lowercase()
                })
                .unwrap_or_default()
        };
        let words = |value: &str| {
            value
                .split_whitespace()
                .map(str::to_string)
                .collect::<Vec<String>>()
        };
        for token in words(&field("ID"))
            .into_iter()
            .chain(words(&field("ID_LIKE")))
        {
            let manager = match token.as_str() {
                "debian" | "ubuntu" | "linuxmint" | "pop" | "kali" | "raspbian" | "elementary" => {
                    Self::AptGet
                }
                "fedora" | "rhel" | "centos" | "rocky" | "almalinux" | "ol" => Self::Dnf,
                "arch" | "manjaro" | "endeavouros" | "garuda" => Self::Pacman,
                "opensuse" | "suse" | "sles" | "opensuse-tumbleweed" | "opensuse-leap" => {
                    Self::Zypper
                }
                _ => continue,
            };
            return Some(manager);
        }
        None
    }

    /// The program `operation` runs, before the privilege wrapper.
    ///
    /// A service is restarted by `systemctl` on every distribution this build
    /// knows a package manager for, so that one is not the manager at all — a
    /// restart command sent to `apt-get` would be a bug with a root prompt.
    fn operation_program(self, operation: AdminOperation) -> &'static str {
        match operation {
            AdminOperation::InstallPackage => self.as_str(),
            AdminOperation::RestartService => "systemctl",
            // `os_plan` refuses this kind before it gets here: the argv of a
            // `privileged` request is the model's, not this table's.
            AdminOperation::RunCommand => unreachable!("os_plan refuses run_command"),
        }
    }

    /// The arguments after the program, ending with the target.
    ///
    /// Fixed per operation, and `target` always occupies one argument, never a
    /// shell word: [`permissions::admin::AdminRequest::validate_target`] has
    /// already refused whitespace, separators, control characters and a leading
    /// `-`, so a target here cannot become an option or a second command.
    fn operation_args(self, operation: AdminOperation, target: &str) -> Vec<String> {
        let parts: &[&str] = match (self, operation) {
            (Self::AptGet, AdminOperation::InstallPackage) => {
                &["install", "-y", "--no-install-recommends"]
            }
            (Self::Dnf, AdminOperation::InstallPackage) => &["install", "-y"],
            (Self::Pacman, AdminOperation::InstallPackage) => &["-S", "--noconfirm", "--needed"],
            (Self::Zypper, AdminOperation::InstallPackage) => &["--non-interactive", "install"],
            (_, AdminOperation::RestartService) => &["--no-ask-password", "restart"],
            (_, AdminOperation::RunCommand) => unreachable!("os_plan refuses run_command"),
        };
        let mut args: Vec<String> = parts.iter().map(|part| (*part).to_string()).collect();
        args.push(target.to_string());
        args
    }
}

/// The exact command an `os-managed` request becomes.
///
/// It is built entirely by this module — the model supplies an operation and a
/// target, never any of these fields — and it is executed directly, not through
/// a shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsPlan {
    /// The privilege wrapper, `sudo` in production.
    pub program: String,
    /// Its arguments: `-n`, then the operation's program and its fixed argv.
    pub args: Vec<String>,
    /// The package manager `os-managed` mode used, for the failure advice. `None`
    /// for a `privileged` plan, which has no manager: its argv came from the model
    /// and was approved by a person.
    pub manager: Option<PackageManager>,
    /// One line for the transcript: what is about to run, for a human to read.
    pub summary: String,
}

/// `auto` (or an empty value) means "detect it"; anything else must parse.
///
/// A configured value that does not parse is an error the model can relay to the
/// user, not a quiet fallback: running `apt-get` on a host whose config asked for
/// something else would be the harness deciding to use a manager nobody chose.
pub fn resolve_package_manager(settings: &AdminSettings) -> Result<PackageManager, String> {
    let configured = settings.package_manager.trim();
    if configured.is_empty() || configured.eq_ignore_ascii_case("auto") {
        return detected_package_manager().ok_or_else(|| {
            "os-managed administration could not detect a package manager from /etc/os-release; \
			 set `package_manager = \"apt-get\" | \"dnf\" | \"pacman\" | \"zypper\"` in the \
			 [administration] section of ~/.agents/config.toml"
                .to_string()
        });
    }
    PackageManager::parse(configured).ok_or_else(|| {
        format!(
            "`package_manager = \"{configured}\"` is not one this build knows ({}); fix \
			 ~/.agents/config.toml or use \"auto\"",
            PackageManager::ALL
                .iter()
                .map(|manager| manager.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })
}

/// Builds the plan for one `privileged` request: a program and its argv words.
///
/// This is the only function that turns model-supplied words into a privileged
/// argv, so every check lives here as well as at the tool boundary:
///
/// - the program must be a bare name the user listed in `privileged_programs`;
/// - every argument is one word, re-validated ([`AdminCommand::validated`]);
/// - the wrapper is `sudo -n` and the environment is cleared by the runner, so
///   the harness never reads a password and the authentication boundary stays
///   between the user and the operating system.
///
/// Refusing an unlisted program is what makes the config a narrowing control: a
/// model that can name any program has as much authority as the `sudoers` file
/// grants, and the user's list is the set they have already thought about.
pub fn privileged_plan(command: &AdminCommand, settings: &AdminSettings) -> Result<OsPlan, String> {
    AdminCommand::validated(&command.program, &command.args)?;
    if !settings.allows_program(&command.program) {
        let known = settings.programs();
        return Err(format!(
            "'{}' is not in the user's privileged_programs list ({}); name one of those, or \
			 use install_package/restart_service",
            command.program,
            if known.is_empty() {
                "the list is empty, so no privileged command is allowed".to_string()
            } else {
                known.join(", ")
            }
        ));
    }
    let mut args = vec!["-n".to_string(), command.program.clone()];
    args.extend(command.args.iter().cloned());
    Ok(OsPlan {
        summary: format!("sudo {}", args.join(" ")),
        program: "sudo".to_string(),
        args,
        manager: None,
    })
}

/// The manager this host declares in `/etc/os-release`.
///
/// A missing or unreadable file is `None` rather than an error: the caller turns
/// that into one sentence telling the user to set `package_manager`.
pub fn detected_package_manager() -> Option<PackageManager> {
    let text = std::fs::read_to_string("/etc/os-release").ok()?;
    PackageManager::detect(&text)
}

/// Builds the plan for one request in `os-managed` mode.
pub fn os_plan_for(
    operation: AdminOperation,
    target: &str,
    settings: &AdminSettings,
) -> Result<OsPlan, String> {
    os_plan(operation, target, resolve_package_manager(settings)?)
}

/// Builds the plan for an operation against an explicit manager.
///
/// Separate from [`os_plan_for`] so a test can prove the argv without a
/// `/etc/os-release` or a `OnceLock`.
pub fn os_plan(
    operation: AdminOperation,
    target: &str,
    manager: PackageManager,
) -> Result<OsPlan, String> {
    // The model-written argv has its own builder; this table exists for the two
    // operations whose program and flags the harness chooses.
    if operation == AdminOperation::RunCommand {
        return Err(
            "run_command is built by `privileged_plan`, not by an os-managed plan".to_string(),
        );
    }
    // Re-validated here, not only at the tool boundary: this is the function that
    // turns a string into an argument of a privileged command, so it must not
    // rely on a caller that forgot.
    permissions::admin::AdminRequest::validate_target(target)?;
    let mut args = vec![
        "-n".to_string(),
        manager.operation_program(operation).to_string(),
    ];
    args.extend(manager.operation_args(operation, target));
    let program = "sudo".to_string();
    let summary = format!("{program} {}", args.join(" "));
    Ok(OsPlan {
        program,
        args,
        manager: Some(manager),
        summary,
    })
}

/// What the host's privileged run produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsRun {
    /// Whether the command exited zero.
    pub success: bool,
    /// The exit code, or `None` when a signal ended it.
    pub exit: Option<i32>,
    /// Clipped combined output, for the model and the transcript.
    pub output: String,
}

/// How much of the privileged run's output the model sees.
const OS_OUTPUT_MAX_CHARS: usize = 4_000;

/// How much of the run's log file is read back, from the end.
///
/// The tail is the part a failed package install explains itself in, so the
/// head is what is dropped when the log is long.
const OS_LOG_MAX_BYTES: u64 = 64 * 1024;

/// The file a run's output goes to.
///
/// A file rather than a pipe: `sudo` starts the command as its own child, so a
/// killed run can leave a grandchild holding a pipe open and the reader waits
/// for output that will never come. A file has no such end-of-stream, and it
/// also means a chatty command cannot block on a full pipe buffer.
struct Log {
    path: std::path::PathBuf,
    file: std::fs::File,
}

impl Log {
    fn create() -> Result<Self, String> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "harness-admin-{}-{}.log",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .map_err(|error| {
                format!(
                    "could not create {} for the privileged run's output: {error}",
                    path.display()
                )
            })?;
        Ok(Self { path, file })
    }

    /// A second handle the child inherits; the original stays open so the file is
    /// never unlinked while the command is still writing to it.
    fn handle(&self) -> std::io::Result<std::fs::File> {
        self.file.try_clone()
    }

    /// The last [`OS_LOG_MAX_BYTES`] of what was written.
    fn text(&self) -> String {
        use std::io::{Read, Seek, SeekFrom};
        let Ok(mut file) = std::fs::File::open(&self.path) else {
            return String::new();
        };
        let length = file.metadata().map(|meta| meta.len()).unwrap_or(0);
        let start = length.saturating_sub(OS_LOG_MAX_BYTES);
        let _ = file.seek(SeekFrom::Start(start));
        let mut bytes = Vec::new();
        let _ = file.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

impl Drop for Log {
    fn drop(&mut self) {
        // The child may still hold a handle, but the entry is ours and the bytes
        // are unlinked; a leftover file after a test is the one thing this must
        // not leave behind.
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Runs a plan directly, without a shell, and reports what happened.
///
/// Every property here matters to the security argument:
///
/// - `program` and `args` come from [`os_plan`], so nothing the model wrote can
///   become a word of the command.
/// - The environment is cleared (only `PATH`, `LANG` and `LC_ALL` survive), so a
///   provider key in the harness's environment cannot leak into a root program's
///   output.
/// - stdin is closed, so `sudo` can never read a password from the harness's
///   terminal: `-n` makes it fail instead, which is the whole point. The
///   authentication boundary stays between the user and the operating system.
/// - The run is bounded by `timeout_secs`, and the child is in its own process
///   group so a timeout can end the tree `sudo` started.
pub fn run_os_plan(plan: &OsPlan, timeout_secs: u64) -> Result<OsRun, String> {
    let log = Log::create()?;
    let stdout = log
        .handle()
        .map_err(|error| format!("could not prepare the privileged run's output: {error}"))?;
    let stderr = log
        .handle()
        .map_err(|error| format!("could not prepare the privileged run's output: {error}"))?;
    let mut command = Command::new(&plan.program);
    command
        .args(&plan.args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .env_clear()
        .env(
            "PATH",
            "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        )
        .env("LANG", "C")
        .env("LC_ALL", "C");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("could not start `{}`: {error}", plan.summary))?;

    let timeout = Duration::from_secs(timeout_secs.clamp(5, 3_600));
    let deadline = Instant::now() + timeout;
    let mut killed = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(error) => {
                kill_tree(&mut child);
                let _ = child.wait();
                return Err(format!("could not wait for `{}`: {error}", plan.summary));
            }
        }
        if Instant::now() >= deadline {
            kill_tree(&mut child);
            let _ = child.wait();
            killed = true;
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    let mut output = log.text().trim_end().to_string();
    if killed {
        if !output.is_empty() {
            output.push_str("\n\n");
        }
        output.push_str(&format!(
            "[the operation was killed after {}s]",
            timeout.as_secs()
        ));
    }
    let output = clip_tool_output(output.chars().take(OS_OUTPUT_MAX_CHARS).collect::<String>());
    Ok(OsRun {
        success: status.is_some_and(|status| status.success()),
        exit: status.and_then(|status| status.code()),
        output,
    })
}

/// Ends the child and everything it started.
///
/// `Child::kill` alone is not enough: `sudo` starts the command as its own
/// child, so the command itself would outlive a timeout. The run is spawned in
/// its own process group (above), so a negative pid reaches all of it. `libc` is
/// a Linux-only dependency of this crate, so other Unix targets fall back to
/// killing the direct child.
fn kill_tree(child: &mut std::process::Child) {
    #[cfg(target_os = "linux")]
    {
        let pid = child.id() as i32;
        // Safety: `kill` with a negative pid signals a process group, and the
        // child is that group's leader. The pid cannot have been reused, because
        // the child has not been reaped yet.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn administration_is_off_interactively_until_the_user_turns_it_on() {
        // The `OnceLock` takes the first set only, so this asserts the default the
        // process observes when nothing was installed: no operations in effect
        // until it is enabled, and an `AdminSettings` that never enables itself.
        let mut settings = AdminSettings::default();
        assert!(!settings.is_enabled());
        settings.enabled = true;
        assert_eq!(settings.operations(), AdminOperation::ALL.to_vec());
        assert_eq!(
            settings.timeout_secs(),
            permissions::admin::ADMIN_TIMEOUT_DEFAULT_SECS
        );
        // The process-wide value starts disabled even if the local one was edited.
        assert_eq!(admin_settings(), &AdminSettings::default());
    }

    #[test]
    fn a_result_line_names_the_status_and_whether_it_was_verified() {
        let text = admin_result(
            AdminOperation::InstallPackage,
            "libssl-dev",
            permissions::admin::AdminOutcome::UserReportedCompleted,
            false,
        );
        assert_eq!(
            text,
            "operation=install_package target=libssl-dev status=user_reported_completed verified=false"
        );
        // The os-managed path is the only one the harness can vouch for.
        let text = admin_result(
            AdminOperation::InstallPackage,
            "libssl-dev",
            permissions::admin::AdminOutcome::OsManagedCompleted,
            true,
        );
        assert!(
            text.ends_with("status=os_managed_completed verified=true"),
            "{text}"
        );
    }

    #[test]
    fn the_plan_is_a_fixed_argv_with_the_target_as_one_word() {
        let plan = os_plan(
            AdminOperation::InstallPackage,
            "libssl-dev",
            PackageManager::AptGet,
        )
        .unwrap();
        assert_eq!(plan.program, "sudo");
        assert_eq!(
            plan.args,
            vec![
                "-n",
                "apt-get",
                "install",
                "-y",
                "--no-install-recommends",
                "libssl-dev"
            ]
        );
        assert_eq!(
            plan.summary,
            "sudo -n apt-get install -y --no-install-recommends libssl-dev"
        );
        // `-n` is the argument that makes sudo fail instead of asking for a
        // password, so it can never fall off the front.
        assert_eq!(plan.args[0], "-n");
    }

    #[test]
    fn each_manager_and_operation_has_its_own_argv() {
        let restart = |manager| {
            os_plan(AdminOperation::RestartService, "postgresql", manager)
                .unwrap()
                .args
        };
        let install = |manager| {
            os_plan(AdminOperation::InstallPackage, "jq", manager)
                .unwrap()
                .args
        };
        assert_eq!(
            install(PackageManager::Dnf),
            vec!["-n", "dnf", "install", "-y", "jq"]
        );
        assert_eq!(
            install(PackageManager::Pacman),
            vec!["-n", "pacman", "-S", "--noconfirm", "--needed", "jq"]
        );
        assert_eq!(
            install(PackageManager::Zypper),
            vec!["-n", "zypper", "--non-interactive", "install", "jq"]
        );
        for manager in PackageManager::ALL {
            let args = restart(manager);
            assert_eq!(
                args,
                vec![
                    "-n",
                    "systemctl",
                    "--no-ask-password",
                    "restart",
                    "postgresql"
                ]
            );
        }
    }

    #[test]
    fn a_privileged_plan_runs_one_listed_program_as_argv_words() {
        let settings = AdminSettings {
            enabled: true,
            mode: "privileged".to_string(),
            privileged_programs: vec!["apt-get".to_string()],
            ..AdminSettings::default()
        };
        let command = AdminCommand {
            program: "apt-get".to_string(),
            args: vec!["install".to_string(), "-y".to_string(), "jq".to_string()],
        };
        let plan = privileged_plan(&command, &settings).unwrap();
        // `-n` first, then the model's program and its words, unmangled: no shell
        // joins them, so an argument is one argv entry whatever it contains.
        assert_eq!(plan.args, vec!["-n", "apt-get", "install", "-y", "jq"]);
        assert_eq!(plan.summary, "sudo -n apt-get install -y jq");
        assert!(
            plan.manager.is_none(),
            "there is no package manager in this mode"
        );

        // A program the user did not list never becomes an argv.
        let unlisted = AdminCommand {
            program: "rm".to_string(),
            args: vec!["-rf".to_string(), "/srv".to_string()],
        };
        let error = privileged_plan(&unlisted, &settings).unwrap_err();
        assert!(error.contains("rm"), "{error}");
        assert!(
            error.contains("apt-get"),
            "it must name what is allowed: {error}"
        );

        // No list means no program, not every program.
        let empty = AdminSettings {
            enabled: true,
            mode: "privileged".to_string(),
            ..AdminSettings::default()
        };
        let error = privileged_plan(&command, &empty).unwrap_err();
        assert!(error.contains("empty"), "{error}");
    }

    #[test]
    fn a_privileged_plan_refuses_a_path_or_a_shell_word() {
        let settings = AdminSettings {
            enabled: true,
            mode: "privileged".to_string(),
            privileged_programs: vec!["apt-get".to_string()],
            ..AdminSettings::default()
        };
        // A path would let the model choose *which* binary root executes, so it is
        // refused even when its file name is on the list.
        for program in ["/tmp/apt-get", "./apt-get", "-rf", "apt get"] {
            let command = AdminCommand {
                program: program.to_string(),
                args: Vec::new(),
            };
            assert!(
                privileged_plan(&command, &settings).is_err(),
                "{program:?} must be refused"
            );
        }
    }

    #[test]
    fn the_result_line_quotes_a_command_line_so_the_keys_stay_splittable() {
        let text = admin_result(
            AdminOperation::RunCommand,
            "sudo -n apt-get install jq",
            permissions::admin::AdminOutcome::PrivilegedCompleted,
            true,
        );
        assert_eq!(
            text,
            "operation=run_command target=\"sudo -n apt-get install jq\" status=privileged_completed \
			 verified=true"
        );
    }

    #[test]
    fn a_plan_refuses_a_target_that_could_be_an_option() {
        // The tool boundary checks this too; the builder does it again because it
        // is the function that puts the string into a privileged argv.
        assert!(
            os_plan(
                AdminOperation::InstallPackage,
                "-rf",
                PackageManager::AptGet
            )
            .is_err()
        );
        assert!(
            os_plan(
                AdminOperation::InstallPackage,
                "a b",
                PackageManager::AptGet
            )
            .is_err()
        );
    }

    #[test]
    fn detection_reads_id_before_id_like() {
        let mint = "ID=linuxmint\nID_LIKE=\"ubuntu debian\"\n";
        assert_eq!(PackageManager::detect(mint), Some(PackageManager::AptGet));
        let arch = "ID=arch\n";
        assert_eq!(PackageManager::detect(arch), Some(PackageManager::Pacman));
        let rocky = "NAME=\"Rocky Linux\"\nID=\"rocky\"\nID_LIKE=\"rhel centos fedora\"\n";
        assert_eq!(PackageManager::detect(rocky), Some(PackageManager::Dnf));
        let suse = "ID=opensuse-leap\n";
        assert_eq!(PackageManager::detect(suse), Some(PackageManager::Zypper));
        assert_eq!(PackageManager::detect("ID=madeup\n"), None);
    }

    #[test]
    fn an_unknown_package_manager_is_an_error_not_a_fallback() {
        let settings = AdminSettings {
            enabled: true,
            mode: "os-managed".to_string(),
            package_manager: "apk".to_string(),
            ..AdminSettings::default()
        };
        let error = os_plan_for(AdminOperation::InstallPackage, "jq", &settings).unwrap_err();
        assert!(error.contains("apk"), "{error}");
        assert!(
            error.contains("apt-get"),
            "it must name what is accepted: {error}"
        );
    }

    #[test]
    fn the_runner_reports_the_exit_status_and_clipped_output() {
        let mut plan =
            os_plan(AdminOperation::InstallPackage, "jq", PackageManager::AptGet).unwrap();
        // A plan is just a program and its argv, so a harmless one can be run here
        // without sudo: the runner's own contract is what this test pins.
        plan.program = "/bin/sh".to_string();
        plan.args = vec!["-c".to_string(), "echo installed; exit 0".to_string()];
        let run = run_os_plan(&plan, 10).unwrap();
        assert!(run.success);
        assert_eq!(run.exit, Some(0));
        assert!(run.output.contains("installed"), "{:?}", run.output);

        plan.args = vec!["-c".to_string(), "echo nope >&2; exit 3".to_string()];
        let run = run_os_plan(&plan, 10).unwrap();
        assert!(!run.success);
        assert_eq!(run.exit, Some(3));
        assert!(run.output.contains("nope"), "{:?}", run.output);
    }

    #[test]
    fn the_runner_kills_a_command_that_overruns_its_timeout() {
        let mut plan =
            os_plan(AdminOperation::InstallPackage, "jq", PackageManager::AptGet).unwrap();
        plan.program = "/bin/sh".to_string();
        plan.args = vec!["-c".to_string(), "sleep 30".to_string()];
        let started = Instant::now();
        let run = run_os_plan(&plan, 5).unwrap();
        assert!(!run.success);
        assert!(run.output.contains("killed after 5s"), "{:?}", run.output);
        // The floor of the clamp is 5 s, so this must not wait the 30 s the
        // command asked for.
        assert!(started.elapsed() < Duration::from_secs(15));
    }

    #[test]
    fn a_missing_privilege_wrapper_is_a_sentence_not_a_panic() {
        let mut plan =
            os_plan(AdminOperation::InstallPackage, "jq", PackageManager::AptGet).unwrap();
        plan.program = "harness-no-such-sudo".to_string();
        let error = run_os_plan(&plan, 5).unwrap_err();
        assert!(error.contains("could not start"), "{error}");
    }
}
