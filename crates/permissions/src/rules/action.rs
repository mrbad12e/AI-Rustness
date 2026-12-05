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
}

