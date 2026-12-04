//! Action kinds, rules, and policy storage.

use crate::{glob_matches, Verdict};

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
}

/// A concrete permission request: an action kind plus its target (path,
/// command, or URL).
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
}

/// A single permission rule: an action kind, a glob pattern, and whether it
/// grants or denies access.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Rule {
	pub kind: ActionKind,
	pub pattern: String,
	pub allow: bool,
}

impl Rule {
	/// Allow matching reads.
	pub fn allow_read(pattern: impl Into<String>) -> Self {
		Self {
			kind: ActionKind::ReadFile,
			pattern: pattern.into(),
			allow: true,
		}
	}

	/// Deny matching reads.
	pub fn deny_read(pattern: impl Into<String>) -> Self {
		Self {
			kind: ActionKind::ReadFile,
			pattern: pattern.into(),
			allow: false,
		}
	}

	/// Allow matching writes.
	pub fn allow_write(pattern: impl Into<String>) -> Self {
		Self {
			kind: ActionKind::WriteFile,
			pattern: pattern.into(),
			allow: true,
		}
	}

	/// Deny matching writes.
	pub fn deny_write(pattern: impl Into<String>) -> Self {
		Self {
			kind: ActionKind::WriteFile,
			pattern: pattern.into(),
			allow: false,
		}
	}

	/// Allow matching commands.
	pub fn allow_command(pattern: impl Into<String>) -> Self {
		Self {
			kind: ActionKind::RunCommand,
			pattern: pattern.into(),
			allow: true,
		}
	}

	/// Deny matching commands.
	pub fn deny_command(pattern: impl Into<String>) -> Self {
		Self {
			kind: ActionKind::RunCommand,
			pattern: pattern.into(),
			allow: false,
		}
	}

	/// Allow matching network requests.
	pub fn allow_network(pattern: impl Into<String>) -> Self {
		Self {
			kind: ActionKind::Network,
			pattern: pattern.into(),
			allow: true,
		}
	}

	/// Deny matching network requests.
	pub fn deny_network(pattern: impl Into<String>) -> Self {
		Self {
			kind: ActionKind::Network,
			pattern: pattern.into(),
			allow: false,
		}
	}

	/// Returns true if this rule's kind and glob pattern match `action`.
	pub fn matches(&self, action: &Action) -> bool {
		self.kind == action.kind && glob_matches(&self.pattern, &action.target)
	}
}

/// The rule set installed on a new interactive session.
///
/// It grants read-only access to the whole launch directory (so the file tools
/// can read, list, and search it) and write access to the in-memory TODO list,
/// and nothing else. There is deliberately no write, command, or network rule,
/// so the deny-by-default policy still blocks all three.
///
/// The path rules are matched against the raw argument the model supplied, so
/// the leading deny rules keep `..` and absolute paths out of the read grant: a
/// policy that means "read this repository" must not also mean "read `/etc`"
/// just because the model can type that path.
pub fn default_session_rules() -> Vec<Rule> {
	vec![
		// Keep reads inside the launch directory. Rules are first-match-wins, so
		// every deny must come before the broad allow below.
		Rule::deny_read("/**"),
		Rule::deny_read("**/.."),
		Rule::deny_read("**/../**"),
		// Read anything in the project: sources, crates, tests, docs, and the
		// directory roots that list_dir/find_files/grep default to (".").
		Rule::allow_read("**"),
		// TODO items live in session memory, not on disk. The read is already
		// covered by "**"; keeping it explicit documents the intent.
		Rule::allow_read("todo:todos"),
		Rule::allow_write("todo:todos"),
	]
}

/// A collection of rules. When no rule matches, `default` decides the verdict;
/// `Policy::new()` defaults to deny, `Policy::allow_all()` defaults to allow.
#[derive(Debug, Clone)]
pub struct Policy {
	rules: Vec<Rule>,
	default: Verdict,
}

impl Policy {
	/// Creates an empty policy that denies everything by default.
	pub fn new() -> Self {
		Self {
			rules: Vec::new(),
			default: Verdict::Denied,
		}
	}

	/// Creates a policy that allows everything by default.
	pub fn allow_all() -> Self {
		Self {
			rules: Vec::new(),
			default: Verdict::Allowed,
		}
	}

	/// Adds a rule to the policy. Rules are evaluated in insertion order; the
	/// first matching rule decides.
	pub fn with_rule(mut self, rule: Rule) -> Self {
		self.rules.push(rule);
		self
	}

	/// Adds a whole rule set at once, preserving its order.
	///
	/// Order is significant, so this appends rather than replacing; callers that
	/// reconstruct a policy from stored JSON (a scheduled job reloading its rules)
	/// depend on the stored order being kept.
	pub fn with_rules(mut self, rules: impl IntoIterator<Item = Rule>) -> Self {
		self.rules.extend(rules);
		self
	}

	/// The policy's rules, in evaluation order.
	pub fn rules(&self) -> &[Rule] {
		&self.rules
	}

	/// Checks whether `action` is permitted. Returns `Ok(Verdict::Allowed)` or
	/// `Ok(Verdict::Denied)`.
	pub fn allows(&self, action: &Action) -> anyhow::Result<Verdict> {
		for rule in &self.rules {
			if rule.matches(action) {
				return Ok(if rule.allow {
					Verdict::Allowed
				} else {
					Verdict::Denied
				});
			}
		}
		Ok(self.default)
	}
}

impl Default for Policy {
	fn default() -> Self {
		Self::new()
	}
}
