//! Action kinds, rules, and policy storage.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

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

/// What a rule says about a matching action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
	Allow,
	Deny,
	Ask,
}

impl Decision {
	/// The verdict this decision produces.
	pub fn verdict(self) -> Verdict {
		match self {
			Decision::Allow => Verdict::Allowed,
			Decision::Deny => Verdict::Denied,
			Decision::Ask => Verdict::Ask,
		}
	}
}

/// A single permission rule: an action kind, a glob pattern, and a decision.
///
/// Stored JSON keeps the historical `{"kind", "pattern", "allow": true|false}`
/// shape; `"allow": "ask"` adds the third decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
	pub kind: ActionKind,
	pub pattern: String,
	pub decision: Decision,
}

impl Rule {
	/// Builds a rule from its parts.
	pub fn new(kind: ActionKind, pattern: impl Into<String>, decision: Decision) -> Self {
		Self {
			kind,
			pattern: pattern.into(),
			decision,
		}
	}

	/// Returns true when this rule grants access.
	pub fn is_allow(&self) -> bool {
		self.decision == Decision::Allow
	}

	/// Allow matching reads.
	pub fn allow_read(pattern: impl Into<String>) -> Self {
		Self::new(ActionKind::ReadFile, pattern, Decision::Allow)
	}

	/// Deny matching reads.
	pub fn deny_read(pattern: impl Into<String>) -> Self {
		Self::new(ActionKind::ReadFile, pattern, Decision::Deny)
	}

	/// Ask before matching reads.
	pub fn ask_read(pattern: impl Into<String>) -> Self {
		Self::new(ActionKind::ReadFile, pattern, Decision::Ask)
	}

	/// Allow matching writes.
	pub fn allow_write(pattern: impl Into<String>) -> Self {
		Self::new(ActionKind::WriteFile, pattern, Decision::Allow)
	}

	/// Deny matching writes.
	pub fn deny_write(pattern: impl Into<String>) -> Self {
		Self::new(ActionKind::WriteFile, pattern, Decision::Deny)
	}

	/// Ask before matching writes.
	pub fn ask_write(pattern: impl Into<String>) -> Self {
		Self::new(ActionKind::WriteFile, pattern, Decision::Ask)
	}

	/// Allow matching commands.
	pub fn allow_command(pattern: impl Into<String>) -> Self {
		Self::new(ActionKind::RunCommand, pattern, Decision::Allow)
	}

	/// Deny matching commands.
	pub fn deny_command(pattern: impl Into<String>) -> Self {
		Self::new(ActionKind::RunCommand, pattern, Decision::Deny)
	}

	/// Ask before matching commands.
	pub fn ask_command(pattern: impl Into<String>) -> Self {
		Self::new(ActionKind::RunCommand, pattern, Decision::Ask)
	}

	/// Allow matching network requests.
	pub fn allow_network(pattern: impl Into<String>) -> Self {
		Self::new(ActionKind::Network, pattern, Decision::Allow)
	}

	/// Deny matching network requests.
	pub fn deny_network(pattern: impl Into<String>) -> Self {
		Self::new(ActionKind::Network, pattern, Decision::Deny)
	}

	/// Ask before matching network requests.
	pub fn ask_network(pattern: impl Into<String>) -> Self {
		Self::new(ActionKind::Network, pattern, Decision::Ask)
	}

	/// Allow a named tool.
	pub fn allow_tool(pattern: impl Into<String>) -> Self {
		Self::new(ActionKind::Tool, pattern, Decision::Allow)
	}

	/// Deny a named tool.
	pub fn deny_tool(pattern: impl Into<String>) -> Self {
		Self::new(ActionKind::Tool, pattern, Decision::Deny)
	}

	/// Ask before a named tool.
	pub fn ask_tool(pattern: impl Into<String>) -> Self {
		Self::new(ActionKind::Tool, pattern, Decision::Ask)
	}

	/// Build an allow rule that repeats the exact action, used for an
	/// "allow in this session" grant.
	pub fn allow_action(action: &Action) -> Self {
		Self::new(action.kind.clone(), action.target.clone(), Decision::Allow)
	}

	/// Returns true if this rule's kind and glob pattern match `action`.
	pub fn matches(&self, action: &Action) -> bool {
		self.kind == action.kind && glob_matches(&self.pattern, &action.target)
	}
}

impl Serialize for Rule {
	fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
		#[derive(Serialize)]
		struct Repr<'a> {
			kind: &'a ActionKind,
			pattern: &'a str,
			allow: AllowValue<'a>,
		}
		#[derive(Serialize)]
		#[serde(untagged)]
		enum AllowValue<'a> {
			Bool(bool),
			Word(&'a str),
		}

		let allow = match self.decision {
			Decision::Allow => AllowValue::Bool(true),
			Decision::Deny => AllowValue::Bool(false),
			Decision::Ask => AllowValue::Word("ask"),
		};
		Repr {
			kind: &self.kind,
			pattern: &self.pattern,
			allow,
		}
		.serialize(serializer)
	}
}

impl<'de> Deserialize<'de> for Rule {
	fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		#[derive(Deserialize)]
		struct Repr {
			kind: ActionKind,
			pattern: String,
			allow: AllowValue,
		}
		#[derive(Deserialize)]
		#[serde(untagged)]
		enum AllowValue {
			Bool(bool),
			Word(String),
		}

		let repr = Repr::deserialize(deserializer)?;
		let decision = match repr.allow {
			AllowValue::Bool(true) => Decision::Allow,
			AllowValue::Bool(false) => Decision::Deny,
			AllowValue::Word(word) if word.eq_ignore_ascii_case("ask") => Decision::Ask,
			AllowValue::Word(word) => {
				return Err(serde::de::Error::custom(format!(
					"permission rule 'allow' must be true, false, or \"ask\", got {word:?}"
				)));
			}
		};
		Ok(Self {
			kind: repr.kind,
			pattern: repr.pattern,
			decision,
		})
	}
}

/// The result of evaluating a shell command against a policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BashVerdict {
	/// The combined verdict for the whole command.
	pub verdict: Verdict,
	/// The individual actions that asked for confirmation, used to build a
	/// session grant when the user approves.
	pub asks: Vec<Action>,
}

/// Combines two verdicts, with deny winning over ask and ask over allow.
pub fn combine(left: Verdict, right: Verdict) -> Verdict {
	if left == Verdict::Denied || right == Verdict::Denied {
		Verdict::Denied
	} else if left == Verdict::Ask || right == Verdict::Ask {
		Verdict::Ask
	} else {
		Verdict::Allowed
	}
}

/// A collection of rules. When no rule matches, `default` decides the verdict;
/// `Policy::new()` defaults to deny, `Policy::allow_all()` defaults to allow.
///
/// `ActionKind::Tool` is the exception: a policy that says nothing about a tool
/// (every agent written before the tool axis existed) allows it, so adding the
/// axis cannot silently strip tools from existing agents. A default policy
/// closes that hole with its own `Tool("*")` rule.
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

	/// Checks whether `action` is permitted. Returns the first matching rule's
	/// verdict, or the policy default when nothing matches.
	pub fn allows(&self, action: &Action) -> anyhow::Result<Verdict> {
		for rule in &self.rules {
			if rule.matches(action) {
				return Ok(rule.decision.verdict());
			}
		}
		if action.kind == ActionKind::Tool {
			return Ok(Verdict::Allowed);
		}
		Ok(self.default)
	}

	/// Evaluates a shell command.
	///
	/// Two kinds of `RunCommand` rules are considered:
	/// - **command rules** (a pattern containing whitespace or shell syntax) are
	///   matched against the whole command, so `allow_command("cargo test")`
	///   keeps working;
	/// - **program rules** (a bare name such as `sed`, `cargo`, or `*`) are
	///   matched against every program the command invokes, so a deny for `sed`
	///   also catches `cd x && sed -i ...` and `sh -c 'sed ...'`.
	///
	/// The verdicts are combined with deny winning over ask and ask over allow.
	pub fn allows_bash(&self, command: &str) -> anyhow::Result<BashVerdict> {
		let mut verdict: Option<Verdict> = None;
		let mut asks = Vec::new();

		for rule in &self.rules {
			if rule.kind != ActionKind::RunCommand || !is_command_pattern(&rule.pattern) {
				continue;
			}
			if glob_matches(&rule.pattern, command) {
				let decision = rule.decision.verdict();
				if decision == Verdict::Ask {
					asks.push(Action::run_command(command));
				}
				verdict = Some(decision);
				break;
			}
		}

		let sites: Vec<(String, bool, Option<Verdict>)> = parse_program_sites(command)
			.into_iter()
			.map(|(program, piped)| {
				let decision = self.program_verdict(&program);
				(program, piped, decision)
			})
			.collect();

		// A downstream filter (`... | head`, `... | grep`) is trimming the
		// output of a program that is already allowed. Its read-replacement rule
		// exists to stop a *file read* through the shell, so it must not veto the
		// pipeline: `cargo build 2>&1 | tail -5` was denied because of `tail`.
		// The producer has to be a non-filter program that is allowed outright,
		// so `cat x | grep y` and `ls | head` keep their deny.
		let producer_allowed = sites.iter().any(|(program, piped, decision)| {
			!*piped && !is_output_filter(program) && *decision == Some(Verdict::Allowed)
		});

		for (program, piped, decision) in sites {
			let Some(decision) = decision else { continue };
			if piped && is_output_filter(&program) && producer_allowed {
				continue;
			}
			if decision == Verdict::Ask {
				asks.push(Action::run_command(&program));
			}
			verdict = Some(match verdict {
				Some(current) => combine(current, decision),
				None => decision,
			});
		}

		Ok(BashVerdict {
			verdict: verdict.unwrap_or(self.default),
			asks,
		})
	}

	/// The verdict of the first program-level rule that matches `program`.
	fn program_verdict(&self, program: &str) -> Option<Verdict> {
		self.rules
			.iter()
			.find(|rule| {
				rule.kind == ActionKind::RunCommand
					&& is_program_pattern(&rule.pattern)
					&& glob_matches(&rule.pattern, program)
			})
			.map(|rule| rule.decision.verdict())
	}
}

impl Default for Policy {
	fn default() -> Self {
		Self::new()
	}
}

/// A pattern that names a program, not a whole command line.
fn is_program_pattern(pattern: &str) -> bool {
	!pattern.is_empty()
		&& !pattern.chars().any(|c| {
			c.is_whitespace() || matches!(c, ';' | '|' | '&' | '<' | '>' | '(' | ')' | '/')
		})
}

/// A pattern that describes a whole command line.
fn is_command_pattern(pattern: &str) -> bool {
	!is_program_pattern(pattern)
}

/// Programs that read stdin and write stdout. Downstream of a pipe they trim
/// another program's output; they are in the deny list because using them on a
/// *file* duplicates `read_file`/`read_lines`/`grep`.
fn is_output_filter(program: &str) -> bool {
	matches!(
		program,
		"head" | "tail" | "wc" | "sort" | "uniq" | "cut" | "tr" | "nl" | "grep"
	)
}

/// Splits a shell command into the programs it invokes, each tagged with
/// whether it sits downstream of a pipe.
///
/// This is a heuristic that backs a nudge, not a shell parser. It handles the
/// common `a && b`, `a | b`, `a; b`, `sudo`, `env`, `xargs`, and `sh -c` forms.
/// Obfuscation (`eval`, encoded strings, aliases) can still bypass it; the
/// sandbox remains the real boundary.
pub fn parse_program_sites(command: &str) -> Vec<(String, bool)> {
	// A heredoc body is data for the program, not shell syntax. Splitting it as
	// commands made `python3 - <<'PY'` look like it invoked every identifier at
	// the start of a script line (`tail = """` was read as `tail`).
	let command = strip_heredocs(command);
	let mut sites = Vec::new();
	for (segment, piped) in split_segments(&command) {
		let mut programs = Vec::new();
		collect_programs(&segment, &mut programs, 0);
		sites.extend(programs.into_iter().map(|program| (program, piped)));
	}
	sites
}

/// Splits a shell command into the program names it invokes.
pub fn parse_programs(command: &str) -> Vec<String> {
	parse_program_sites(command)
		.into_iter()
		.map(|(program, _)| program)
		.collect()
}

fn split_segments(command: &str) -> Vec<(String, bool)> {
	let mut segments = Vec::new();
	let mut current = String::new();
	let mut quote: Option<char> = None;
	let mut escaped = false;
	// Whether the segment being collected follows a pipe. The flag is set by
	// the separator that *ended* the previous segment, not by this one.
	let mut piped = false;

	for ch in command.chars() {
		if escaped {
			current.push(ch);
			escaped = false;
			continue;
		}
		if ch == '\\' && quote != Some('\'') {
			current.push(ch);
			escaped = true;
			continue;
		}
		if let Some(active) = quote {
			current.push(ch);
			if ch == active {
				quote = None;
			}
			continue;
		}
		if ch == '\'' || ch == '"' {
			quote = Some(ch);
			current.push(ch);
			continue;
		}
		if matches!(ch, ';' | '|' | '&' | '\n' | '(' | ')') {
			if !current.trim().is_empty() {
				segments.push((std::mem::take(&mut current), piped));
			}
			piped = ch == '|';
			continue;
		}
		current.push(ch);
	}
	if !current.trim().is_empty() {
		segments.push((current, piped));
	}
	segments
}

/// Removes `<<'EOF' … EOF` bodies, keeping the line that opens them.
fn strip_heredocs(command: &str) -> String {
	let mut out = String::with_capacity(command.len());
	let mut lines = command.split('\n');
	while let Some(line) = lines.next() {
		out.push_str(line);
		out.push('\n');
		let Some(delimiter) = heredoc_delimiter(line) else {
			continue;
		};
		for body in lines.by_ref() {
			if body.trim() == delimiter {
				break;
			}
		}
	}
	out
}

/// The closing delimiter of a heredoc opened on `line`, if there is one.
fn heredoc_delimiter(line: &str) -> Option<String> {
	let chars: Vec<char> = line.chars().collect();
	let mut index = 0;
	let mut quote: Option<char> = None;

	while index < chars.len() {
		let ch = chars[index];
		if let Some(active) = quote {
			if ch == active {
				quote = None;
			}
			index += 1;
			continue;
		}
		if ch == '\'' || ch == '"' {
			quote = Some(ch);
			index += 1;
			continue;
		}
		if ch != '<' || chars.get(index + 1) != Some(&'<') {
			index += 1;
			continue;
		}

		let mut next = index + 2;
		// `<<<` is a here-string, not a heredoc.
		if chars.get(next) == Some(&'<') {
			index = next + 1;
			continue;
		}
		// `<<-` allows a tab-indented terminator.
		if chars.get(next) == Some(&'-') {
			next += 1;
		}
		while chars.get(next).is_some_and(|ch| ch.is_whitespace()) {
			next += 1;
		}
		let closing = match chars.get(next) {
			Some(&ch) if ch == '\'' || ch == '"' => {
				next += 1;
				Some(ch)
			}
			_ => None,
		};
		let mut delimiter = String::new();
		while let Some(&ch) = chars.get(next) {
			if let Some(active) = closing {
				if ch == active {
					break;
				}
			} else if ch.is_whitespace() || matches!(ch, ';' | '|' | '&' | ')' | '>') {
				break;
			}
			delimiter.push(ch);
			next += 1;
		}
		if !delimiter.is_empty() {
			return Some(delimiter);
		}
		index = next;
	}
	None
}

fn collect_programs(segment: &str, out: &mut Vec<String>, depth: usize) {
	if depth > 4 {
		return;
	}
	let words = shell_words(segment);
	let mut index = 0;

	// Skip leading shell keywords and their syntax. Without this, `for`, `do`,
	// and `done` are reported as programs and each one contributes its own ask.
	// A construct's body is in a later segment, so `for`/`case`/`function` and
	// their terminators have no program here at all.
	loop {
		while index < words.len() && looks_like_assignment(&words[index]) {
			index += 1;
		}
		let Some(word) = words.get(index) else {
			return;
		};
		match basename(word).as_str() {
			"for" | "select" | "case" | "function" | "in" | "done" | "fi" | "esac"
			| "}" => return,
			"if" | "while" | "until" | "elif" | "then" | "else" | "do" | "!" | "{" => {
				index += 1;
			}
			_ => break,
		}
	}

	// Skip wrappers (`sudo`, `env`, `timeout`, ...) and their options.
	while index < words.len() {
		let wrapper = basename(&words[index]);
		if !matches!(
			wrapper.as_str(),
			"sudo"
				| "env"
				| "command"
				| "exec"
				| "time"
				| "nohup"
				| "nice"
				| "stdbuf"
				| "timeout"
				| "builtin"
		) {
			break;
		}
		index += 1;
		while index < words.len() && words[index].starts_with('-') {
			index += 1;
		}
		if wrapper == "timeout" && index < words.len() {
			index += 1;
		}
		while index < words.len() && looks_like_assignment(&words[index]) {
			index += 1;
		}
	}

	let Some(program) = words.get(index) else {
		return;
	};
	let program = basename(program);
	if program.is_empty() {
		return;
	}

	// A bare number is a redirect target (`2>&1`), not a program: `&`, `|`, and
	// `;` split those into their own segments.
	if program.chars().all(|ch| ch.is_ascii_digit()) {
		return;
	}

	if matches!(
		program.as_str(),
		"sh" | "bash" | "zsh" | "dash" | "ksh" | "fish"
	) {
		out.push(program);
		if let Some(position) = words.iter().position(|word| word == "-c") {
			if let Some(script) = words.get(position + 1) {
				// The inner pipelines keep their own split; the outer piped flag
				// is applied by the caller, so dropping the inner one here only
				// makes a filter inside `sh -c` stricter.
				for (inner, _) in split_segments(script) {
					collect_programs(&inner, out, depth + 1);
				}
			}
		}
		return;
	}

	if program == "xargs" {
		let mut next = index + 1;
		while next < words.len() && words[next].starts_with('-') {
			if matches!(
				words[next].as_str(),
				"-n" | "-I" | "-P" | "-d" | "-L" | "-s" | "--max-args" | "--replace"
			) {
				next += 1;
			}
			next += 1;
		}
		if let Some(word) = words.get(next) {
			out.push(basename(word));
		}
		return;
	}

	out.push(program);
}

fn shell_words(segment: &str) -> Vec<String> {
	let mut words = Vec::new();
	let mut current = String::new();
	let mut quote: Option<char> = None;
	let mut escaped = false;

	for ch in segment.chars() {
		if escaped {
			current.push(ch);
			escaped = false;
			continue;
		}
		if ch == '\\' && quote != Some('\'') {
			escaped = true;
			continue;
		}
		if let Some(active) = quote {
			if ch == active {
				quote = None;
			} else {
				current.push(ch);
			}
			continue;
		}
		if ch == '\'' || ch == '"' {
			quote = Some(ch);
			continue;
		}
		if ch.is_whitespace() {
			if !current.is_empty() {
				words.push(std::mem::take(&mut current));
			}
			continue;
		}
		current.push(ch);
	}
	if !current.is_empty() {
		words.push(current);
	}
	words
}

fn basename(word: &str) -> String {
	word.rsplit('/').next().unwrap_or(word).to_string()
}

fn looks_like_assignment(word: &str) -> bool {
	let Some((name, _)) = word.split_once('=') else {
		return false;
	};
	let mut chars = name.chars();
	let Some(first) = chars.next() else {
		return false;
	};
	(first.is_ascii_alphabetic() || first == '_')
		&& chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

/// The rule set installed on a new interactive session: a "builder" profile.
///
/// The built-in tools are the preferred way to work. Reads and the TODO list are
/// allowed, whole-file writes and edits ask first, and shell commands are gated
/// per program so the shell replacements for the built-ins (`sed`, `cat`,
/// `grep`, `find`, `ls`, ...) are denied while builds, tests, git, and python
/// remain usable. Network access is allowed for the `web_fetch`/`web_search`
/// tools; the shell itself stays network-isolated, so `bash` cannot reach the
/// internet.
///
/// `cwd` is the launch directory. Its absolute form and `/tmp` are part of the
/// read/write grant, because the sandbox already makes both writable: the old
/// leading `deny_read("/**")` matched *every* absolute path, so `write_file` to
/// `/tmp/x` was denied while `bash` could write it. `..` and paths outside the
/// directory (such as `/etc`) stay denied.
///
/// The read/write patterns are matched against the raw argument the model
/// supplied, so the traversal denies must precede the scoped allows: order is
/// load-bearing because the first match wins.
pub fn default_session_rules(cwd: &str) -> Vec<Rule> {
	let (read_scope, write_scope) = scoped_path_rules(cwd);
	let mut rules = vec![
		// ---- tool axis ----
		Rule::allow_tool("read_file"),
		Rule::allow_tool("read_lines"),
		Rule::allow_tool("list_dir"),
		Rule::allow_tool("find_files"),
		Rule::allow_tool("grep"),
		Rule::ask_tool("str_replace"),
		Rule::ask_tool("write_file"),
		Rule::allow_tool("bash"),
		Rule::allow_tool("execute"),
		Rule::allow_tool("todo_add"),
		Rule::allow_tool("todo_list"),
		Rule::allow_tool("todo_toggle"),
		Rule::allow_tool("todo_rename"),
		Rule::allow_tool("todo_remove"),
		Rule::allow_tool("recall"),
		Rule::allow_tool("note_add"),
		Rule::allow_tool("note_search"),
		Rule::allow_tool("memory_add"),
		Rule::allow_tool("memory_search"),
		// Delegation is not a new capability: the sub-agent's own calls are
		// checked against the rules below, so allowing the tool does not widen
		// what this session may touch. Asking first made every delegation open a
		// prompt, which is exactly what a user delegating work to avoid.
		Rule::allow_tool("subagent"),
		// Web research is part of the leader's work: an external scouter or
		// scraper has nothing to do if the session cannot fetch a page. Only the
		// harness's HTTP tools get this; `bash` is still `--unshare-net`.
		Rule::allow_tool("web_fetch"),
		Rule::allow_tool("web_search"),
		// A future tool has to be named; do not let it inherit "allow".
		Rule::ask_tool("*"),
		// The target axis for web tools. A sub-agent's own rules must repeat
		// this: allows are not inherited from the parent (see `bounded_rules`).
		Rule::allow_network("**"),
		// ---- read targets ----
		Rule::deny_read("**/.."),
		Rule::deny_read("**/../**"),
	];
	rules.extend(read_scope);
	rules.extend([
		Rule::deny_read("/**"),
		Rule::allow_read("**"),
		Rule::allow_read("todo:todos"),
		// ---- write targets (the tool axis asks before these run) ----
		Rule::deny_write("**/.."),
		Rule::deny_write("**/../**"),
	]);
	rules.extend(write_scope);
	rules.extend([
		Rule::deny_write("/**"),
		Rule::allow_write("**"),
		Rule::allow_write("todo:todos"),
		// ---- bash programs: use the built-in instead of these ----
		Rule::deny_command("sed"),
		Rule::deny_command("awk"),
		Rule::deny_command("cat"),
		Rule::deny_command("grep"),
		Rule::deny_command("find"),
		Rule::deny_command("ls"),
		Rule::deny_command("touch"),
		Rule::deny_command("more"),
		Rule::deny_command("less"),
		Rule::deny_command("nl"),
		// ---- bash programs the builder needs ----
		// Bounded output filters. `read_lines` still serves a file better, but
		// `| tail -5` on build output is ordinary pipeline trimming, and asking
		// for it was a prompt per command.
		Rule::allow_command("head"),
		Rule::allow_command("tail"),
		Rule::allow_command("wc"),
		Rule::allow_command("sort"),
		Rule::allow_command("uniq"),
		Rule::allow_command("cut"),
		Rule::allow_command("tr"),
		Rule::allow_command("cargo"),
		Rule::allow_command("rustc"),
		Rule::allow_command("git"),
		Rule::allow_command("python3"),
		Rule::allow_command("python"),
		Rule::allow_command("cd"),
		Rule::allow_command("pwd"),
		Rule::allow_command("echo"),
		Rule::allow_command("printf"),
		Rule::allow_command("test"),
		Rule::allow_command("true"),
		Rule::allow_command("false"),
		Rule::allow_command("["),
		// Command-level rules must precede the wildcard program rule.
		Rule::allow_command("cargo test"),
		Rule::allow_command("cargo build"),
		Rule::allow_command("cargo check"),
		Rule::allow_command("cargo clippy"),
		Rule::allow_command("cargo fmt"),
		// Everything else asks; the user can approve it for the session.
		Rule::ask_command("*"),
	]);
	rules
}

/// The absolute spelling of the launch directory and `/tmp`, as `(read, write)`.
///
/// `default_session_rules` installs these immediately before its blanket `/**`
/// denies, so a path the sandbox already makes available is not refused just
/// because the model wrote it absolutely. Delegation re-adds the same pair for
/// the child (see `bounded_rules`), because the child shares the parent's `cwd`
/// and sandbox: the inherited blanket deny would otherwise refuse a path the
/// child can already reach through `bash`.
///
/// An **empty** `cwd` means "unknown project" and yields no rules. It must not
/// decay into `/`, which would allow every absolute path.
pub fn scoped_path_rules(cwd: &str) -> (Vec<Rule>, Vec<Rule>) {
	if cwd.is_empty() {
		return (Vec::new(), Vec::new());
	}
	let trimmed = cwd.trim_end_matches('/');
	// Launching from `/` makes the whole filesystem the project, so the subtree
	// pattern must not become the unreachable `//**`.
	let (root, subtree) = if trimmed.is_empty() {
		("/".to_string(), "/**".to_string())
	} else {
		(trimmed.to_string(), format!("{trimmed}/**"))
	};
	(
		vec![
			Rule::allow_read(root.clone()),
			Rule::allow_read(subtree.clone()),
			Rule::allow_read("/tmp"),
			Rule::allow_read("/tmp/**"),
		],
		vec![
			Rule::allow_write(root),
			Rule::allow_write(subtree),
			Rule::allow_write("/tmp"),
			Rule::allow_write("/tmp/**"),
		],
	)
}

/// A directory the user made available to sandboxed commands for one session.
///
/// A [`Rule`] decides whether a built-in tool call may run; a grant is the
/// sandbox counterpart, naming a directory `bash`/`execute` may see beyond the
/// launch directory and `/tmp`. `write` implies read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessGrant {
	pub path: String,
	pub write: bool,
}

impl AccessGrant {
	/// Read-only access to `path`.
	pub fn read(path: impl Into<String>) -> Self {
		Self {
			path: path.into(),
			write: false,
		}
	}

	/// Read and write access to `path`.
	pub fn write(path: impl Into<String>) -> Self {
		Self {
			path: path.into(),
			write: true,
		}
	}

	/// How the grant is shown to the user.
	pub fn mode_label(&self) -> &'static str {
		if self.write { "read+write" } else { "read" }
	}

	/// True when this grant already satisfies `other`: the same directory or a
	/// parent of it, with at least as much access.
	pub fn covers(&self, other: &AccessGrant) -> bool {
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
}

/// Resolves `ask` verdicts.
///
/// `poll` is called repeatedly while the turn waits, so a UI can show a prompt
/// and answer it without blocking its own event loop. Returning `None` means
/// "not answered yet"; the caller yields and polls again.
pub trait Approver: Send {
	fn poll(&mut self, request: &ApprovalRequest<'_>) -> Option<Approval>;
}

/// An approver for non-interactive runs: every `ask` becomes a denial.
#[derive(Debug, Default, Clone, Copy)]
pub struct DenyApprover;

impl Approver for DenyApprover {
	fn poll(&mut self, _request: &ApprovalRequest<'_>) -> Option<Approval> {
		Some(Approval::Deny)
	}
}