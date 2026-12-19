/// Kinds of actions the model can request permission for.
///
/// Serialize as the Rust variant (`RunCommand`) because stored session rules
/// already use that spelling and the format must not change under them. Every
/// variant also accepts snake_case, so a hand-written
/// `<cwd>/.agents/settings.json` can say `run_command` — the spelling a person
/// writes — without splitting the enum into two types.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ActionKind {
    /// Read a file at `path`.
    #[serde(alias = "read_file")]
    ReadFile,
    /// Write a file at `path`.
    #[serde(alias = "write_file")]
    WriteFile,
    /// Run `command` (e.g. `bash -c ...` or a program + args).
    #[serde(alias = "run_command")]
    RunCommand,
    /// Make a network request to `url`.
    #[serde(alias = "network")]
    Network,
    /// Use a built-in tool by name, regardless of what it touches.
    #[serde(alias = "tool")]
    Tool,
}

/// A concrete permission request: an action kind plus its target (path,
/// command, URL, or tool name).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Action {
    pub kind: ActionKind,
    pub target: String,
}

impl Action {
    /// A human-readable label for the action kind, used in error messages.
    pub fn kind_label(&self) -> &'static str {
        match self.kind {
            ActionKind::ReadFile => "read",
            ActionKind::WriteFile => "write",
            ActionKind::RunCommand => "command",
            ActionKind::Network => "network",
            ActionKind::Tool => "tool",
        }
    }

    /// Read a file at `path`.
    pub fn read_file(path: impl Into<String>) -> Self {
        Self {
            kind: ActionKind::ReadFile,
            target: path.into(),
        }
    }

    /// Write a file at `path`.
    pub fn write_file(path: impl Into<String>) -> Self {
        Self {
            kind: ActionKind::WriteFile,
            target: path.into(),
        }
    }

    /// Run `command` (e.g. `bash -c ...` or a program + args).
    pub fn run_command(command: impl Into<String>) -> Self {
        Self {
            kind: ActionKind::RunCommand,
            target: command.into(),
        }
    }

    /// Make a network request to `url`.
    pub fn network(url: impl Into<String>) -> Self {
        Self {
            kind: ActionKind::Network,
            target: url.into(),
        }
    }

    /// Use the built-in tool named `name`.
    pub fn tool(name: impl Into<String>) -> Self {
        Self {
            kind: ActionKind::Tool,
            target: name.into(),
        }
    }

    /// True when allowing this action hands over arbitrary code execution.
    ///
    /// The shell policy only reads the *command string* (see [`Command::parse`]),
    /// so it sees `bash -c '…'` and never the children that script starts: a shell
    /// is not "one program", it runs anything the policy denies with no second
    /// prompt. Every other program that execs sits behind `ask_command("*")` in
    /// the default profile, so the prompt already asks about it.
    pub fn invokes_interpreter(&self) -> bool {
        match self.kind {
            ActionKind::RunCommand => self.is_shell(),
            // The file tools read one path with no process behind them, but
            // `bash` is the shell itself: it accepts whole pipelines and loops.
            ActionKind::Tool => self.target.eq_ignore_ascii_case("bash"),
            // A URL or a path cannot spawn a process.
            ActionKind::ReadFile | ActionKind::WriteFile | ActionKind::Network => false,
        }
    }

    /// The program a command starts: its first word, without a directory.
    ///
    /// The same reading [`super::is_program_pattern`] uses, so the name a warning
    /// reports is the name a rule matches.
    pub fn command_program(&self) -> &str {
        let first = self.target.split_whitespace().next().unwrap_or("");
        first.rsplit('/').next().unwrap_or(first)
    }

    /// True when the command's program *is* a shell.
    pub fn is_shell(&self) -> bool {
        super::action::is_interpreter(self.command_program())
    }
}

/// The programs that *are* the shell.
///
/// Narrow on purpose: the warning is for the door the policy cannot see through,
/// and a language runtime the session approved is already behind an `ask` rule.
pub(super) fn is_interpreter(program: &str) -> bool {
    matches!(program, "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish")
}
