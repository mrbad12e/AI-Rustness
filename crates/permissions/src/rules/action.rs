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
	/// The shell policy only reads the *command string* ([`super::parse_program_sites`]),
	/// so it sees `python3` and never the child that `python3 -c
	/// 'subprocess.run([...])'` starts. An allowed interpreter, compiler driver, or
	/// process launcher is therefore not "one program": it runs anything, including
	/// programs the policy denies, with no second prompt. `bash` can already run
	/// shell syntax, but a session with no `bash` rule must still be warned that
	/// `python3` is the same door.
	pub fn invokes_interpreter(&self) -> bool {
		match self.kind {
			ActionKind::RunCommand => {
				let pattern = self.target.split_whitespace().next().unwrap_or("");
				let program = pattern.rsplit('/').next().unwrap_or(pattern);
				program_runs_arbitrary_code(program)
			}
			// The file tools read one path with no process behind them, but
			// `bash` is the shell itself: it accepts whole pipelines and loops.
			ActionKind::Tool => self.target.eq_ignore_ascii_case("bash"),
			// A URL or a path cannot spawn a process.
			ActionKind::ReadFile | ActionKind::WriteFile | ActionKind::Network => false,
		}
	}
}

/// Programs that execute code the policy never inspects.
///
/// A deny-list is the wrong direction here — this decides whether to *warn*, and
/// a missing entry only stays silent — so the list errs wide: language runtimes,
/// shell wrappers, and the launchers that exist to start another program.
fn program_runs_arbitrary_code(program: &str) -> bool {
	if program.is_empty() {
		return false;
	}
	matches!(
		program,
		"python"
			| "python2"
			| "python3"
			| "pypy"
			| "perl"
			| "ruby"
			| "node"
			| "nodejs"
			| "bun"
			| "deno"
			| "php"
			| "lua"
			| "luajit"
			| "tclsh"
			| "Rscript"
			| "osascript"
			| "sh"
			| "bash"
			| "zsh"
			| "dash"
			| "ksh"
			| "fish"
			| "cargo"
			| "rustc"
			| "go"
			| "javac"
			| "java"
			| "dotnet"
			| "make"
			| "cmake"
			| "ninja"
			| "npm"
			| "npx"
			| "pnpm"
			| "yarn"
			| "git"
			| "docker"
			| "podman"
			| "kubectl"
			| "ssh"
			| "uv"
			| "pip"
			| "pip3"
			| "poetry"
			| "pipenv"
			| "conda"
			// Launchers: every one of these exists to start another program.
			| "env"
			| "nohup"
			| "xargs"
			| "watch"
			| "timeout"
			| "sudo"
			| "eval"
	) // A versioned interpreter (`python3.12`, `python3.14`) is the same door as
	  // the unversioned name; a repository's virtualenv highlights the spelled-out
	  // path, but the basename is what the policy keys on.
	|| program.starts_with("python") && program[6..].chars().all(|c| c == '.' || c.is_ascii_digit())
		|| program.starts_with("ruby") && program[4..].chars().all(|c| c == '.' || c.is_ascii_digit())
		|| program.starts_with("php") && program[3..].chars().all(|c| c == '.' || c.is_ascii_digit())
}

