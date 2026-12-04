/// Kinds of actions the model can request permission for.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ActionKind {
	/// Read a file at `path`.
	ReadFile,
	/// Write a file at `path`.
	WriteFile,
	/// Run `command` (e.g. `bash -c ...` or a program + args).
	RunCommand,
	/// Make a network request to `url`.
	Network,
	/// Use a built-in tool by name, regardless of what it touches.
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

