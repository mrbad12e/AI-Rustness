//! Administrative requests: the model asks the user to perform an OS operation.
//!
//! An [`AccessGrant`](super::AccessGrant) widens what a *sandboxed* command can
//! see. An [`AdminRequest`] is a different thing: it names an operation a human
//! must perform outside the harness, and it never grants the model a privileged
//! shell. The two deliberately share no storage and no lifetime.
//!
//! Three rules shape this module:
//!
//! - **Structured, not a command line.** The model describes *what* it needs
//!   (`install_package`, `restart_service`) and the user decides. There is no
//!   field for a shell, a script, a password or a run-as user, so a single
//!   approval can never amount to arbitrary root execution.
//! - **Fail closed.** Nothing is enabled until `~/.agents/config.toml` says so,
//!   and an [`Approver`](super::Approver) that does not implement
//!   [`Approver::poll_admin`](super::Approver::poll_admin) answers
//!   [`AdminOutcome::Unavailable`] — which is how a schedule, `--prompt` or a
//!   sub-agent refuses without a second check.
//! - **The project cannot enable it.** [`AdminSettings`] is read from the user's
//!   own file only; a repository's config may not switch administration on.
//!
//! Three modes exist. [`AdminMode::Manual`] asks the user, who performs the
//! operation themselves. [`AdminMode::OsManaged`] has the harness run the exact
//! operation through the host's own privileged interface (`sudo -n`) — a fixed
//! argv this crate's caller builds, never a shell — so the host's policy, not
//! the harness, decides whether it may happen.
//!
//! [`AdminMode::Privileged`] is the loudest one: the model names a program and
//! its arguments, and the harness shows the user that exact `sudo -n` command
//! line and runs it only if they approve **that one request**. It is still not a
//! shell — [`AdminCommand`] holds argv words, the program must be a bare name from
//! the user's own `privileged_programs` list, and nothing is ever stored. The
//! two quieter modes must not be a step towards this one: `mode` is a single
//! value, so a user who enables `manual` or `os-managed` has not widened anything.

use serde::{Deserialize, Serialize};

/// The longest `target` this module accepts, in characters.
///
/// A package or service name is short. A cap keeps a model from smuggling a
/// paragraph (or a terminal escape sequence split across lines) into a prompt
/// the user is asked to trust.
pub const ADMIN_TARGET_MAX_CHARS: usize = 200;

/// The longest `reason` this module accepts, in characters.
pub const ADMIN_REASON_MAX_CHARS: usize = 1000;

/// The operations this version knows how to describe.
///
/// Two named operations plus the `privileged` mode's own kind. The two are a
/// sentence a user can judge; a command line is not, which is why
/// [`AdminOperation::RunCommand`] is reachable only through
/// [`AdminRequest::from_command_args`] and is deliberately absent from
/// [`AdminOperation::ALL`] — `allowed_operations` cannot name it, and
/// [`AdminOperation::parse`] never returns it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdminOperation {
    /// Install a system package (`apt install`, `dnf install`, …).
    InstallPackage,
    /// Restart a system service.
    RestartService,
    /// Run one named program with fixed argv words, in `privileged` mode only.
    RunCommand,
}

impl AdminOperation {
    /// Every *named* operation, in the order `/admin` lists them.
    ///
    /// [`Self::RunCommand`] is not here on purpose: this list is what an empty
    /// `allowed_operations` allows, and a list that silently included "run any
    /// allowlisted program" would make the quieter modes a step towards the
    /// loudest one.
    pub const ALL: [AdminOperation; 2] = [Self::InstallPackage, Self::RestartService];

    /// The wire/message spelling, which is what `allowed_operations` holds.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InstallPackage => "install_package",
            Self::RestartService => "restart_service",
            Self::RunCommand => "run_command",
        }
    }

    /// Parses the model's `operation` argument.
    ///
    /// Hyphens, spaces and case are tolerated because a model that says
    /// `Install Package` means the same thing; anything else is `None`, which
    /// the caller turns into a correctable error rather than a silent default.
    pub fn parse(value: &str) -> Option<Self> {
        let normalized = value.trim().to_ascii_lowercase().replace(['-', ' '], "_");
        Self::ALL
            .into_iter()
            .find(|operation| operation.as_str() == normalized)
    }

    /// How the operation is named in a prompt: a verb phrase, not a token.
    pub fn label(self) -> &'static str {
        match self {
            Self::InstallPackage => "install system package",
            Self::RestartService => "restart system service",
            Self::RunCommand => "run privileged command",
        }
    }

    /// The noun for what `target` holds, for a prompt line.
    pub fn target_label(self) -> &'static str {
        match self {
            Self::InstallPackage => "package",
            Self::RestartService => "service",
            Self::RunCommand => "command line",
        }
    }
}

/// The longest `command` (program) name this module accepts, in characters.
pub const COMMAND_PROGRAM_MAX_CHARS: usize = 64;

/// The longest single argument `privileged` mode accepts, in characters.
pub const COMMAND_ARG_MAX_CHARS: usize = 200;

/// How many arguments a privileged command may carry.
pub const COMMAND_MAX_ARGS: usize = 32;

/// One program and its argv words, for [`AdminMode::Privileged`].
///
/// Not a command line: `program` and each entry of `args` is one word that is
/// executed directly, never joined into a string and never handed to a shell. So
/// there is no quoting to get wrong, and a `;` inside an argument is a `;` in
/// that argument rather than a second command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminCommand {
    /// A bare program name (`apt-get`), resolved by the host's privileged
    /// wrapper through its own search path — never a path the model supplied.
    pub program: String,
    pub args: Vec<String>,
}

impl AdminCommand {
    /// Builds a command from a tool call's `command` and `args` arguments.
    pub fn from_args(args: &serde_json::Value) -> Result<Self, String> {
        let program = args
            .get("command")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|program| !program.is_empty())
            .ok_or_else(|| {
                "missing 'command' argument: name one program from the user's privileged_programs \
                 list, for example \"apt-get\""
                    .to_string()
            })?;
        let raw = args.get("args");
        let mut words: Vec<String> = Vec::new();
        match raw {
            None | Some(serde_json::Value::Null) => {}
            Some(serde_json::Value::Array(items)) => {
                for item in items {
                    let word = item.as_str().ok_or_else(|| {
                        "'args' must be an array of strings: one entry per argument, and no \
                         command line"
                            .to_string()
                    })?;
                    words.push(word.to_string());
                }
            }
            Some(_) => {
                return Err(
                    "'args' must be an array of strings, not a single string: pass one \
                            array entry per argument"
                        .to_string(),
                );
            }
        }
        Self::validated(program, &words)?;
        Ok(Self {
            program: program.to_string(),
            args: words,
        })
    }

    /// Rejects a program or argv a user should never be asked to approve.
    ///
    /// Called twice on purpose: once while parsing a tool call, and again in the
    /// builder that turns this into a privileged argv, because that function must
    /// not depend on a caller that forgot.
    pub fn validated(program: &str, args: &[String]) -> Result<(), String> {
        Self::validate_program(program)?;
        if args.len() > COMMAND_MAX_ARGS {
            return Err(format!(
                "'args' has {} entries; a privileged command takes at most {COMMAND_MAX_ARGS}",
                args.len()
            ));
        }
        let mut total = program.chars().count();
        for arg in args {
            Self::validate_arg(arg)?;
            total += arg.chars().count() + 1;
        }
        if total > COMMAND_MAX_ARGS * 8 {
            // Not a length the user could read on one band line: a command that
            // does not fit the prompt cannot be approved meaningfully.
            return Err(format!(
                "the command line is too long to show in full ({total} characters); keep it \
                 under {} characters",
                COMMAND_MAX_ARGS * 8
            ));
        }
        Ok(())
    }

    /// A program is a **bare name**: no path, no option, no shell word.
    ///
    /// The no-`/` rule is the important one. `sudo -n` resolves a bare name
    /// through its own `secure_path`, so a name the model invents cannot resolve
    /// to `/tmp/apt-get`; allowing a path would hand the model the choice of
    /// which binary root executes.
    pub fn validate_program(program: &str) -> Result<(), String> {
        if program.chars().count() > COMMAND_PROGRAM_MAX_CHARS {
            return Err(format!(
                "'command' is longer than {COMMAND_PROGRAM_MAX_CHARS} characters"
            ));
        }
        if program.contains('/') {
            return Err(
                "'command' must be a bare program name (no '/'): the host resolves it, so \
                 a path you supply can never be executed"
                    .to_string(),
            );
        }
        if program.starts_with('-') {
            return Err("'command' must not start with '-'; name the program".to_string());
        }
        let bad = program
            .chars()
            .find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+')));
        match bad {
            Some(bad) => Err(format!(
                "'command' contains {:?}, which is not allowed; give a bare program name",
                bad
            )),
            None if program.is_empty() => Err("'command' is empty".to_string()),
            None => Ok(()),
        }
    }

    /// One argv word: printable, bounded, and never empty.
    ///
    /// Metacharacters are allowed because there is no shell to interpret them:
    /// `--field=%s` and `a;b` are ordinary arguments to a program executed
    /// directly. Control characters are not, because they would reach the band
    /// and the audit trail.
    pub fn validate_arg(arg: &str) -> Result<(), String> {
        if arg.chars().count() > COMMAND_ARG_MAX_CHARS {
            return Err(format!(
                "an 'args' entry is longer than {COMMAND_ARG_MAX_CHARS} characters"
            ));
        }
        if arg.is_empty() {
            return Err("an 'args' entry is empty; omit it instead".to_string());
        }
        if let Some(bad) = arg.chars().find(|c| c.is_control()) {
            return Err(format!(
                "an 'args' entry contains the control character {:?}",
                bad
            ));
        }
        Ok(())
    }

    /// `apt-get install -y jq`: what the user reads, and what the audit names.
    pub fn line(&self) -> String {
        let mut parts = vec![self.program.clone()];
        parts.extend(self.args.iter().cloned());
        parts.join(" ")
    }

    /// The whole thing as it will run, for the prompt: `sudo -n apt-get install jq`.
    pub fn summary_line(&self) -> String {
        format!("sudo -n {}", self.line())
    }
}

/// One administrative request, as the model described it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminRequest {
    pub operation: AdminOperation,
    /// The package or service name. Validated by [`AdminRequest::validate_target`].
    /// For a [`AdminOperation::RunCommand`] request this is the command line as
    /// the user reads it (`sudo -n apt-get install jq`), already validated by
    /// [`AdminCommand`].
    pub target: String,
    /// Why the operation is needed, in the model's words.
    pub reason: String,
    /// Present only for `privileged` mode: the argv the harness would run.
    ///
    /// Its absence is what makes `r` mean "I will perform it" rather than "run
    /// it now", so the front ends must key off this and not off the mode text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<AdminCommand>,
}

impl AdminRequest {
    /// Builds a request from a tool call's arguments.
    ///
    /// Every failure is a sentence the model can act on, because this is the
    /// only validation between a model-written string and a prompt the user is
    /// asked to trust.
    pub fn from_args(args: &serde_json::Value) -> Result<Self, String> {
        let text = |key: &str| args.get(key).and_then(serde_json::Value::as_str);
        let operation = text("operation").ok_or_else(|| {
            "missing 'operation' argument (one of: install_package, restart_service)".to_string()
        })?;
        let operation = AdminOperation::parse(operation).ok_or_else(|| {
            format!(
                "unsupported operation '{}'; this harness supports {}",
                operation,
                AdminOperation::ALL
                    .iter()
                    .map(|operation| operation.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;
        let target = text("target")
            .map(str::trim)
            .filter(|target| !target.is_empty())
            .ok_or_else(|| {
                format!(
                    "missing 'target' argument (the {} to act on)",
                    operation.target_label()
                )
            })?;
        Self::validate_target(target)?;
        let reason = Self::parse_reason(args.get("reason"))?;
        Ok(Self {
            operation,
            target: target.to_string(),
            reason,
            command: None,
        })
    }

    /// Builds a `privileged`-mode request: a program and its argv words.
    ///
    /// Separate from [`AdminRequest::from_args`] rather than a branch inside it,
    /// because the two shapes must not be interchangeable: a call in `manual` or
    /// `os-managed` mode that carries a `command` is refused as an unsupported
    /// operation instead of being quietly run.
    pub fn from_command_args(args: &serde_json::Value) -> Result<Self, String> {
        let command = AdminCommand::from_args(args)?;
        let reason = Self::parse_reason(args.get("reason"))?;
        Ok(Self {
            operation: AdminOperation::RunCommand,
            target: command.summary_line(),
            reason,
            command: Some(command),
        })
    }

    /// The `reason` argument, shared by both shapes.
    fn parse_reason(value: Option<&serde_json::Value>) -> Result<String, String> {
        let reason = value
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if reason.is_empty() {
            return Err(
                "missing 'reason' argument: say why the operation is needed, in one sentence"
                    .to_string(),
            );
        }
        if reason.chars().count() > ADMIN_REASON_MAX_CHARS {
            return Err(format!(
                "'reason' is longer than {ADMIN_REASON_MAX_CHARS} characters; summarize it"
            ));
        }
        if reason
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t')
        {
            return Err("'reason' contains control characters".to_string());
        }
        Ok(reason.to_string())
    }

    /// Whether the harness would run this itself, so `r` means "run it now".
    pub fn runs(&self) -> bool {
        self.command.is_some()
    }

    /// Rejects a target a user should never be asked to approve.
    ///
    /// An allowlist, not a denylist: package and service names are made of ASCII
    /// letters, digits and a few separators. Everything else — whitespace, `;`,
    /// `$`, backticks, quotes, newlines, escape sequences — is refused, so the
    /// text that reaches the prompt cannot look like a shell command.
    pub fn validate_target(target: &str) -> Result<(), String> {
        if target.chars().count() > ADMIN_TARGET_MAX_CHARS {
            return Err(format!(
                "'target' is longer than {ADMIN_TARGET_MAX_CHARS} characters"
            ));
        }
        // A leading hyphen makes a package name an *option*: `-rf` or
        // `--allow-unauthenticated` would be read by `apt` as flags on the
        // command the user runs, which turns "install this package" into
        // "change how the install behaves".
        if target.starts_with('-') {
            return Err("'target' must not start with '-';
                 give the bare package or service name"
                .to_string());
        }
        let bad = target.chars().find(|c| {
            !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+' | '@' | ':' | '/'))
        });
        match bad {
            Some(bad) => Err(format!(
                "'target' contains {:?}, which is not allowed; give the bare {} name",
                bad, "package or service"
            )),
            None => Ok(()),
        }
    }

    /// One line for a prompt or a log: `install system package libssl-dev`.
    pub fn summary(&self) -> String {
        format!("{} {}", self.operation.label(), self.target)
    }
}

/// Which administrative workflow this build implements.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminMode {
    /// The user performs the operation themselves and reports the outcome.
    Manual,
    /// The harness runs the exact operation through the host's privileged
    /// interface, and the host's own policy authorizes it.
    OsManaged,
    /// The harness runs a program and argv the model named, after the user
    /// approved that exact command line.
    Privileged,
}

impl AdminMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::OsManaged => "os-managed",
            Self::Privileged => "privileged",
        }
    }

    /// Parses the config's `mode`. An unknown spelling is reported by the loader
    /// rather than silently treated as one of these.
    ///
    /// `sudo` still means `os-managed`: that was its spelling before a third mode
    /// existed, and a file that says `mode = "sudo"` asked for the fixed argv, not
    /// for arbitrary commands.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "manual" | "user" => Some(Self::Manual),
            "os-managed" | "os_managed" | "os" | "managed" | "sudo" => Some(Self::OsManaged),
            "privileged" | "privileged-commands" | "privileged_commands" | "generic" => {
                Some(Self::Privileged)
            }
            _ => None,
        }
    }

    /// One sentence for `/admin`, so the mode is never just a token on screen.
    pub fn describe(self) -> &'static str {
        match self {
            Self::Manual => "the user performs the operation themselves",
            Self::OsManaged => "the harness runs it; the host's sudo policy decides",
            Self::Privileged => "the harness runs one command you approve, each time",
        }
    }
}

/// The `[administration]` section of `~/.agents/config.toml`.
///
/// Disabled by default. Only the user's own file is read for this section: a
/// project's `.agents/config.toml` may narrow access, never grant it, and this
/// is the one setting where widening means "the model may ask a human to run
/// commands as root".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AdminSettings {
    /// Whether `request_admin` may ask the user anything at all.
    pub enabled: bool,
    /// `manual`, `os-managed` or `privileged`.
    pub mode: String,
    /// How long a request waits for an answer before it is denied.
    pub request_timeout_secs: u64,
    /// Operations the model may request. Empty means [`AdminOperation::ALL`],
    /// so a user who only writes `enabled = true` still gets a working
    /// allowlist rather than a feature that silently does nothing.
    pub allowed_operations: Vec<String>,
    /// Which package manager `os-managed` mode uses for `install_package`:
    /// `auto` (or empty, detected from `/etc/os-release`), `apt-get`, `dnf`,
    /// `pacman` or `zypper`. It names a *program*, never a command line, and it
    /// is read from the user's file only, like the rest of this section.
    pub package_manager: String,
    /// The programs `privileged` mode may name, one bare name each.
    ///
    /// **Empty means none**, which is the opposite of `allowed_operations` on
    /// purpose: there the empty list is "no opinion", and here it would be "any
    /// program at all". A typo in one entry narrows (that entry is reported and
    /// ignored), so the list can only ever be as wide as the user wrote it.
    pub privileged_programs: Vec<String>,
}

/// How long a request waits by default: five minutes is long enough to read the
/// request and act on it, and short enough that a walked-away terminal recovers.
pub const ADMIN_TIMEOUT_DEFAULT_SECS: u64 = 300;

impl Default for AdminSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: AdminMode::Manual.as_str().to_string(),
            request_timeout_secs: ADMIN_TIMEOUT_DEFAULT_SECS,
            allowed_operations: Vec::new(),
            package_manager: String::new(),
            privileged_programs: Vec::new(),
        }
    }
}

impl AdminSettings {
    /// Whether the config enables administration at all.
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// The mode, once parsed. An unknown mode is a misconfiguration and behaves
    /// as `manual` with a warning from the loader, because refusing every request
    /// with "unknown mode" would be less useful than the workflow the binary has.
    pub fn mode(&self) -> AdminMode {
        AdminMode::parse(&self.mode).unwrap_or(AdminMode::Manual)
    }

    /// The timeout, clamped so a config typo cannot mean "wait forever" or "deny
    /// before the prompt is painted".
    pub fn timeout_secs(&self) -> u64 {
        self.request_timeout_secs.clamp(10, 3600)
    }

    /// The operations in effect.
    ///
    /// An **empty list** means "no opinion" and therefore every operation, which
    /// is what `enabled = true` alone should give. A list that names only
    /// unknown operations is different: it narrows to nothing, because a typo
    /// must never widen what the model may ask for.
    pub fn operations(&self) -> Vec<AdminOperation> {
        if self.allowed_operations.is_empty() {
            return AdminOperation::ALL.to_vec();
        }
        self.allowed_operations
            .iter()
            .filter_map(|name| AdminOperation::parse(name))
            .collect()
    }

    /// Whether the model may request `operation`.
    pub fn allows(&self, operation: AdminOperation) -> bool {
        self.operations().contains(&operation)
    }

    /// Names that are not an operation this version knows, for a startup warning.
    pub fn unknown_operations(&self) -> Vec<&str> {
        self.allowed_operations
            .iter()
            .map(String::as_str)
            .filter(|name| AdminOperation::parse(name).is_none())
            .collect()
    }

    /// The programs a `privileged` request may name, in the order written.
    ///
    /// An entry that is not a bare program name is dropped rather than trusted:
    /// the list is a narrowing control, so a malformed entry must cost that one
    /// program and never widen the set. [`Self::unknown_programs`] reports them.
    pub fn programs(&self) -> Vec<&str> {
        self.privileged_programs
            .iter()
            .map(|program| program.trim())
            .filter(|program| !program.is_empty())
            .filter(|program| AdminCommand::validate_program(program).is_ok())
            .collect()
    }

    /// Entries that are not a bare program name, for a startup warning.
    pub fn unknown_programs(&self) -> Vec<&str> {
        self.privileged_programs
            .iter()
            .map(|program| program.trim())
            .filter(|program| {
                !program.is_empty() && AdminCommand::validate_program(program).is_err()
            })
            .collect()
    }

    /// Whether `privileged` mode may name `program`.
    ///
    /// An empty list allows nothing: with no programs configured the mode is
    /// enabled but inert, which is the state a user who only wrote `mode =
    /// "privileged"` should be in.
    pub fn allows_program(&self, program: &str) -> bool {
        let program = program.trim();
        self.programs().iter().any(|allowed| *allowed == program)
    }
}

/// What a running turn may ask, independent of the permission policy.
///
/// This is an **eligibility** check, not authorization: passing it only lets the
/// request be shown to a human. An empty permission list (an unrestricted
/// session) must not imply administrative authority, which is why this type is
/// consulted separately and first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdminContext {
    /// Whether the user enabled the feature.
    pub enabled: bool,
    /// Whether this run is a delegated child.
    pub is_subagent: bool,
}

impl AdminContext {
    /// Whether the request may be shown to a human.
    pub fn can_request(&self) -> bool {
        self.enabled && !self.is_subagent
    }

    /// Why it may not, as a sentence for the tool result. `None` when it may.
    pub fn refusal(&self) -> Option<&'static str> {
        if self.is_subagent {
            return Some(
                "administrative requests are not available to a sub-agent: only the top-level \
                 session can ask the user, so report what you need and let it ask",
            );
        }
        if !self.enabled {
            return Some(
                "administrative requests are disabled. The user must enable them in \
                 ~/.agents/config.toml ([administration] enabled = true); a project config \
                 cannot enable them",
            );
        }
        None
    }
}

/// How a request ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminOutcome {
    /// The user refused it, including a request that timed out.
    Denied,
    /// The user dismissed the prompt (Esc) before deciding.
    Cancelled,
    /// The user says they performed the operation. Not verified.
    UserReportedCompleted,
    /// The user tried and it failed.
    UserReportedFailed,
    /// The host ran the operation itself (`os-managed`) and it exited zero.
    OsManagedCompleted,
    /// The host ran the operation itself (`os-managed`) and it failed, or the
    /// host's policy refused it.
    OsManagedFailed,
    /// The user approved this exact command line (`privileged`), so the harness
    /// may run it. Never the last word: the run's own outcome follows.
    UserApprovedRun,
    /// The user approved a `privileged` command and the host ran it successfully.
    PrivilegedCompleted,
    /// The user approved a `privileged` command and the run failed, or it could
    /// not start at all.
    PrivilegedFailed,
    /// No interactive session is attached, so there is nobody to ask.
    Unavailable,
}

impl AdminOutcome {
    /// The audit spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Denied => "denied",
            Self::Cancelled => "cancelled",
            Self::UserReportedCompleted => "user_reported_completed",
            Self::UserReportedFailed => "user_reported_failed",
            Self::OsManagedCompleted => "os_managed_completed",
            Self::OsManagedFailed => "os_managed_failed",
            Self::UserApprovedRun => "user_approved_run",
            Self::PrivilegedCompleted => "privileged_completed",
            Self::PrivilegedFailed => "privileged_failed",
            Self::Unavailable => "unavailable",
        }
    }

    /// What was recorded in the audit `decision` column.
    pub fn decision(self) -> &'static str {
        match self {
            Self::Denied | Self::Unavailable => "denied",
            Self::Cancelled => "cancelled",
            Self::UserReportedCompleted | Self::UserReportedFailed => "reviewed",
            // Not `reviewed`: nobody reviewed it. The host's policy decided, and
            // the log must not make that look like a person's approval.
            Self::OsManagedCompleted | Self::OsManagedFailed => "os_managed",
            // These three *were* reviewed: a person read the exact command line
            // and said yes before the harness ran anything.
            Self::UserApprovedRun | Self::PrivilegedCompleted | Self::PrivilegedFailed => {
                "reviewed"
            }
        }
    }

    /// Whether somebody actually performed it (the user, or the host).
    pub fn completed(self) -> bool {
        matches!(
            self,
            Self::UserReportedCompleted
                | Self::UserReportedFailed
                | Self::OsManagedCompleted
                | Self::PrivilegedCompleted
        )
    }

    /// Whether the host ran it for us, so the result is verified by its exit code.
    ///
    /// `os_managed` is narrower: it means the argv came from the harness's own
    /// fixed table, not from the model. Both are verified — in `privileged` mode a
    /// person approved this argv and the host's exit status is still evidence.
    pub fn os_managed(self) -> bool {
        matches!(self, Self::OsManagedCompleted | Self::OsManagedFailed)
    }

    /// Whether the outcome came from a command that actually ran to exit 0.
    pub fn verified(self) -> bool {
        matches!(self, Self::OsManagedCompleted | Self::PrivilegedCompleted)
    }
}

/// What a UI key means while viewing a request.
///
/// Kept here rather than in `tui` so the REPL and the TUI answer with the same
/// vocabulary, and so the approver that turns one into an [`AdminOutcome`] is
/// the single place the mapping lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminReply {
    /// `r`: the user accepts the request and will perform it.
    Review,
    /// `n` / Esc before reviewing.
    Denied,
    /// Esc while waiting.
    Cancelled,
    /// `c` while waiting: done.
    Completed,
    /// `f` while waiting: attempted, did not work.
    Failed,
}

impl AdminReply {
    /// The outcome this answer produces, or `None` while the user is still
    /// deciding.
    ///
    /// `runs` is [`AdminRequest::runs`]: on a request the harness performs, `r`
    /// means "run it now" — the one approval covers one command line, and asking
    /// the user to report a result they never performed would be a lie. On the
    /// manual request it keeps the old meaning, "I will do it myself", which is
    /// answered in the second phase.
    pub fn outcome(self, runs: bool) -> Option<AdminOutcome> {
        match self {
            Self::Review if runs => Some(AdminOutcome::UserApprovedRun),
            Self::Review => None,
            Self::Denied => Some(AdminOutcome::Denied),
            Self::Cancelled => Some(AdminOutcome::Cancelled),
            Self::Completed => Some(AdminOutcome::UserReportedCompleted),
            Self::Failed => Some(AdminOutcome::UserReportedFailed),
        }
    }

    /// Maps a key to a reply for the given stage.
    ///
    /// `reviewing` is the first stage (the user has not yet said they will act).
    /// A key that means nothing in that stage is `None`, so the UI can leave it
    /// alone instead of guessing.
    pub fn from_key(key: char, reviewing: bool) -> Option<Self> {
        if reviewing {
            match key.to_ascii_lowercase() {
                'r' => Some(Self::Review),
                'n' => Some(Self::Denied),
                _ => None,
            }
        } else {
            match key.to_ascii_lowercase() {
                'c' => Some(Self::Completed),
                'f' => Some(Self::Failed),
                _ => None,
            }
        }
    }
}
