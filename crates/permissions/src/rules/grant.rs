use super::*;

/// A capability the user made available to sandboxed commands for one session.
///
/// A [`Rule`] decides whether a built-in tool call may run; a grant is the
/// sandbox counterpart, naming a directory `bash` may see beyond the launch
/// directory and `/tmp`, or the network the sandbox otherwise removes entirely.
/// `write` implies read.
///
/// A network grant carries no path: the `network` flag is the whole grant, and
/// `path` is empty. It rides the same storage (the session row, the user's
/// project approvals) because a grant with no path would be a second type to
/// persist, merge, and approval-record beside this one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessGrant {
    pub path: String,
    pub write: bool,
    /// Whether the sandbox's network namespace is kept instead of removed.
    /// Omitted from the serialized form when false, so a directory grant keeps
    /// the shape it had in approvals files written before this field existed.
    #[serde(default, skip_serializing_if = "is_false")]
    pub network: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl AccessGrant {
    /// Read-only access to `path`.
    pub fn read(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            write: false,
            network: false,
        }
    }

    /// Read and write access to `path`.
    pub fn write(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            write: true,
            network: false,
        }
    }

    /// The network the sandbox denies by default.
    pub fn network() -> Self {
        Self {
            path: String::new(),
            write: false,
            network: true,
        }
    }

    /// How the grant is shown to the user.
    pub fn mode_label(&self) -> &'static str {
        if self.network {
            "network"
        } else if self.write {
            "read+write"
        } else {
            "read"
        }
    }

    /// What the grant applies to, for messages: the path, or the network.
    pub fn target_label(&self) -> &str {
        if self.network {
            "the network"
        } else {
            &self.path
        }
    }

    /// True when this grant already satisfies `other`: the same directory or a
    /// parent of it, with at least as much access. A network grant satisfies only
    /// another network grant, because it is not a path and cannot be nested.
    pub fn covers(&self, other: &AccessGrant) -> bool {
        if self.network || other.network {
            return self.network && other.network;
        }
        let own = self.path.trim_end_matches('/');
        let wanted = other.path.trim_end_matches('/');
        if own.is_empty() {
            return false;
        }
        let inside = wanted == own
            || (wanted.len() > own.len()
                && wanted.starts_with(own)
                && wanted.as_bytes()[own.len()] == b'/');
        inside && (self.write || !other.write)
    }
}

/// How the user answered an `ask` rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approval {
    /// Allow this call only.
    Once,
    /// Allow this action for the rest of the session.
    Session,
    /// Allow this action for every session started in this directory, by
    /// recording it in the user's approvals file
    /// (`~/.agents/projects/<key>.json`).
    ///
    /// Only the writing side lives here; `chat` decides what to record and where,
    /// because it owns the approvals file. This is the answer a user gives for a
    /// project that always needs the same program (`bun`, `java`, `gradle`), which
    /// is otherwise re-approved on every launch. A `request_access` answered this
    /// way records an `access` entry, so the directory grant is project-scoped
    /// too rather than only lasting for the session.
    Project,
    /// Refuse the call.
    Deny,
}

/// What the approver is shown when a call needs confirmation.
pub struct ApprovalRequest<'a> {
    /// The tool that requested the call.
    pub tool: &'a str,
    /// The concrete action(s) that asked.
    pub actions: &'a [Action],
    /// The target action, when there is one, for display.
    pub target: Option<&'a Action>,
}

impl ApprovalRequest<'_> {
    /// A one-line description for the prompt.
    pub fn summary(&self) -> String {
        match self.target {
            Some(action) => format!("{} {}", action.kind_label(), action.target),
            None => format!("tool {}", self.tool),
        }
    }

    /// What "allow for this session" actually grants. The policy asks about a
    /// whole command line but grants the individual programs it reports in
    /// `actions`, so this is usually narrower or broader than `summary()`.
    /// Showing it keeps the prompt from implying that only that line is allowed.
    pub fn grant_summary(&self) -> String {
        if self.actions.is_empty() {
            return self.summary();
        }
        let mut parts: Vec<String> = Vec::new();
        for action in self.actions {
            let label = format!("{} {}", action.kind_label(), action.target);
            if !parts.contains(&label) {
                parts.push(label);
            }
        }
        parts.join(", ")
    }

    /// A warning when answering `y`/`a` runs arbitrary code, empty otherwise.
    ///
    /// The shell policy reads a command *string*, so an allowed interpreter is a
    /// launcher: `python3 -c 'subprocess.run(["ls"])'` runs a denied program
    /// without a prompt. The prompt used to look identical whether the grant was
    /// `read_file` (one path, no process) or `python3` (anything at all), which
    /// made the wider answer the easy one to give by reflex. Naming the
    /// consequence is the only place it can be said, because by the time the
    /// command runs the choice has already been made.
    pub fn warning(&self) -> Option<String> {
        let culprits: Vec<&str> = self
            .actions
            .iter()
            .filter(|action| action.invokes_interpreter())
            .map(|action| action.command_program())
            .collect();
        if culprits.is_empty() {
            return None;
        }
        let mut names: Vec<&str> = Vec::new();
        for name in culprits {
            // `Vec::dedup` only removes *adjacent* duplicates, so
            // `python3, ls, python3` would keep both interpreters.
            if !names.contains(&name) {
                names.push(name);
            }
        }
        Some(format!(
            "allowing {} runs arbitrary code: it can start any program, including ones this session denies",
            names.join(", ")
        ))
    }
}

/// Resolves `ask` verdicts.
///
/// `poll` is called repeatedly while the turn waits, so a UI can show a prompt
/// and answer it without blocking its own event loop. Returning `None` means
/// "not answered yet"; the caller yields and polls again.
pub trait Approver: Send {
    fn poll(&mut self, request: &ApprovalRequest<'_>) -> Option<Approval>;

    /// Resolves an administrative request: `None` while the user is still
    /// deciding, `Some(outcome)` once they are done.
    ///
    /// The default **refuses**. Administration is the one capability an approver
    /// must opt into explicitly: the schedules, `--prompt` runs and sub-agent runs
    /// reuse [`DenyApprover`](crate::DenyApprover), and a default of "allowed" here
    /// would hand an unattended 3am job the ability to ask for root operations with
    /// nobody there to answer. `Unavailable` says exactly that in the transcript.
    fn poll_admin(
        &mut self,
        _request: &crate::admin::AdminRequest,
    ) -> Option<crate::admin::AdminOutcome> {
        Some(crate::admin::AdminOutcome::Unavailable)
    }

    /// Whether a human is attached who could answer an administrative request.
    ///
    /// `os-managed` mode does not ask anybody: the host's policy decides whether
    /// the operation may run. But a run with nobody attached — `--prompt`, a
    /// schedule, a sub-agent — must still not be able to *start* one, so the
    /// default is `false` and only the two interactive front ends opt in. That is
    /// the same fail-closed shape as [`Approver::poll_admin`]: forgetting to
    /// implement it refuses, it does not grant.
    fn admin_interactive(&self) -> bool {
        false
    }
}

/// An approver for non-interactive runs: every `ask` becomes a denial.
#[derive(Debug, Default, Clone, Copy)]
pub struct DenyApprover;

impl Approver for DenyApprover {
    fn poll(&mut self, _request: &ApprovalRequest<'_>) -> Option<Approval> {
        Some(Approval::Deny)
    }
}
