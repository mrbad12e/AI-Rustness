use super::*;

#[test]
fn installed_skills_are_readable_but_credentials_are_not() {
	// A skill is an instruction a session is expected to follow, and it lives in
	// `~/.agents/skills/<name>/SKILL.md` — outside the launch directory, so
	// without this rule every read fell through to `deny_read("/**")` and a model
	// could see `/skill list` work while being unable to read the file it named.
	let policy = Policy::new().with_rules(default_session_rules("/repo"));

	// Build the rule the way the profile does, so the test follows the real home
	// directory instead of pinning one machine's path.
	let home = home_dir();
	assert!(!home.trim().is_empty(), "a test machine needs a home directory");
	let skill = format!("{home}/.agents/skills/find-skills/SKILL.md");
	assert_eq!(
		policy.allows(&Action::read_file(&skill)).unwrap(),
		Verdict::Allowed,
		"a skill must be readable: {skill}"
	);
	// Listing the skills directory is how a child discovers what is installed, so
	// the directory itself is granted too — the same shape `scoped_path_rules`
	// uses for the launch directory. What must stay denied is the `~/.agents`
	// parent above it.
	assert_eq!(
		policy
			.allows(&Action::read_file(&format!("{home}/.agents/skills")))
			.unwrap(),
		Verdict::Allowed,
		"a child must be able to list the installed skills"
	);
	assert_eq!(
		policy
			.allows(&Action::read_file(&format!("{home}/.agents/skills/")))
			.unwrap(),
		Verdict::Allowed
	);
	assert_eq!(
		policy
			.allows(&Action::read_file(&format!("{home}/.agents")))
			.unwrap(),
		Verdict::Denied,
		"the grant stops below ~/.agents"
	);

	// The point of stopping at `skills/`: the same directory holds the provider
	// API keys, and a readable `config.json` would turn a prompt-injected
	// sentence into a working credential.
	for target in [
		format!("{home}/.agents/config.json"),
		format!("{home}/.agents/memory/note.md"),
		format!("{home}/.agents/agents/explorer.json"),
		format!("{home}/.agents/harness.db"),
	] {
		assert_eq!(
			policy.allows(&Action::read_file(&target)).unwrap(),
			Verdict::Denied,
			"{target} must stay unreadable"
		);
	}

	// A skill is an input, never something a model writes.
	assert_eq!(
		policy.allows(&Action::write_file(&skill)).unwrap(),
		Verdict::Denied,
		"the skills grant is read-only"
	);
}

#[test]
fn a_skills_grant_with_no_home_directory_adds_no_rules() {
	// `home_dir()` returning "" must not decay into the *relative* pattern
	// `.agents/skills/**`, which any project could satisfy by creating that
	// directory. The same reasoning as `scoped_path_rules("")`.
	assert!(skill_read_rules("").is_empty());
	assert!(skill_read_rules("   ").is_empty());
	assert!(skill_read_rules("/").is_empty());

	// A real home yields the directory and its subtree, both absolute reads, and
	// nothing relative.
	let rules = skill_read_rules("/home/x");
	assert_eq!(rules.len(), 2);
	for rule in &rules {
		assert_eq!(rule.kind, ActionKind::ReadFile);
		assert_eq!(rule.decision, Decision::Allow);
		assert!(rule.pattern.starts_with('/'), "{}", rule.pattern);
	}
	assert_eq!(rules[0].pattern, "/home/x/.agents/skills");
	assert_eq!(rules[1].pattern, "/home/x/.agents/skills/**");

	// A trailing slash is trimmed rather than producing `//`, which no path
	// would ever match textually.
	assert_eq!(
		skill_read_rules("/home/x/")[1].pattern,
		"/home/x/.agents/skills/**"
	);
}

#[test]
fn default_policy_denies_everything() {
	let policy = Policy::new();
	assert_eq!(
		policy.allows(&Action::read_file("src/lib.rs")).unwrap(),
		Verdict::Denied
	);
	assert_eq!(
		policy.allows(&Action::write_file("src/lib.rs")).unwrap(),
		Verdict::Denied
	);
	assert_eq!(
		policy.allows(&Action::run_command("echo hi")).unwrap(),
		Verdict::Denied
	);
	assert_eq!(
		policy.allows(&Action::network("https://example.com")).unwrap(),
		Verdict::Denied
	);
}

#[test]
fn allow_all_permits_everything() {
	let policy = Policy::allow_all();
	assert_eq!(
		policy.allows(&Action::read_file("src/lib.rs")).unwrap(),
		Verdict::Allowed
	);
	assert_eq!(
		policy.allows(&Action::write_file("src/lib.rs")).unwrap(),
		Verdict::Allowed
	);
	assert_eq!(
		policy.allows(&Action::run_command("echo hi")).unwrap(),
		Verdict::Allowed
	);
	assert_eq!(
		policy.allows(&Action::network("https://example.com")).unwrap(),
		Verdict::Allowed
	);
}

#[test]
fn default_session_rules_allow_project_reads() {
	let policy = Policy::new().with_rules(default_session_rules("/repo"));

	for target in [
		".",
		"src/main.rs",
		"crates/permissions/src/lib.rs",
		"test/schedule_cli.rs",
		"AGENTS.md",
		"Cargo.toml",
	] {
		assert_eq!(
			policy.allows(&Action::read_file(target)).unwrap(),
			Verdict::Allowed,
			"expected read of {target} to be allowed"
		);
	}

	for target in ["..", "../secret", "crates/../../secret", "/etc/passwd"] {
		assert_eq!(
			policy.allows(&Action::read_file(target)).unwrap(),
			Verdict::Denied,
			"expected read of {target} to be denied"
		);
	}

	// The in-memory TODO list is allowed by both axes.
	assert_eq!(
		policy.allows(&Action::read_file("todo:todos")).unwrap(),
		Verdict::Allowed
	);
	assert_eq!(
		policy.allows(&Action::write_file("todo:todos")).unwrap(),
		Verdict::Allowed
	);

	// Writes inside the project are allowed by the target axis; the tool axis
	// is what asks before a write. Escaping writes stay denied.
	assert_eq!(
		policy.allows(&Action::write_file("src/main.rs")).unwrap(),
		Verdict::Allowed
	);
	assert_eq!(
		policy
			.allows(&Action::write_file("crates/permissions/src/lib.rs"))
			.unwrap(),
		Verdict::Allowed
	);
	assert_eq!(
		policy.allows(&Action::write_file("../outside")).unwrap(),
		Verdict::Denied
	);

	assert_eq!(
		policy.allows(&Action::network("https://example.com")).unwrap(),
		Verdict::Allowed
	);
}

#[test]
fn default_tool_axis_uses_builtins_and_asks_before_writes() {
	let policy = Policy::new().with_rules(default_session_rules("/repo"));
	for tool in [
		"read_file",
		"read_lines",
		"list_dir",
		"find_files",
		"grep",
		"bash",
		"todo_add",
		"recall",
	] {
		assert_eq!(
			policy.allows(&Action::tool(tool)).unwrap(),
			Verdict::Allowed,
			"expected tool {tool} to be allowed"
		);
	}
	for tool in ["str_replace", "write_file", "future_tool"] {
		assert_eq!(
			policy.allows(&Action::tool(tool)).unwrap(),
			Verdict::Ask,
			"expected tool {tool} to ask"
		);
	}
	assert_eq!(
		policy.allows(&Action::tool("web_fetch")).unwrap(),
		Verdict::Allowed
	);
	assert_eq!(
		policy.allows(&Action::tool("web_search")).unwrap(),
		Verdict::Allowed
	);
	assert_eq!(
		policy.allows(&Action::network("https://example.com")).unwrap(),
		Verdict::Allowed
	);
}

#[test]
fn tool_axis_does_not_strip_tools_from_a_policy_that_never_mentions_them() {
	// Agents written before the tool axis only carry path rules. They must keep
	// every tool, or adding the axis would break every existing agent.
	let policy = Policy::new().with_rule(Rule::allow_read("src/**"));
	assert_eq!(
		policy.allows(&Action::tool("bash")).unwrap(),
		Verdict::Allowed
	);
	// The target axis is still deny-by-default.
	assert_eq!(
		policy.allows(&Action::read_file("README.md")).unwrap(),
		Verdict::Denied
	);
}

#[test]
fn default_shell_policy_denies_builtin_replacements() {
	let policy = Policy::new().with_rules(default_session_rules("/repo"));

	let sed = policy.allows_bash("sed -n '1,20p' src/main.rs").unwrap();
	assert_eq!(sed.verdict, Verdict::Denied);
	assert!(sed.asks.is_empty());

	let pipeline = policy.allows_bash("cat Cargo.toml | grep name").unwrap();
	assert_eq!(pipeline.verdict, Verdict::Denied);

	// Builds and language runtimes are not in the basic profile: they can run
	// arbitrary code, so they ask like any other unlisted program.
	let build = policy.allows_bash("cd crates/tools && cargo test").unwrap();
	assert_eq!(build.verdict, Verdict::Ask);
	assert_eq!(build.asks, vec![Action::run_command("cargo")]);

	let python = policy.allows_bash("python3 -c 'print(1)'").unwrap();
	assert_eq!(python.verdict, Verdict::Ask);
	assert_eq!(python.asks, vec![Action::run_command("python3")]);

	let rustc = policy.allows_bash("rustc --version").unwrap();
	assert_eq!(rustc.verdict, Verdict::Ask);

	// Basic shell tooling is still allowed without a prompt.
	let git = policy.allows_bash("git status --short").unwrap();
	assert_eq!(git.verdict, Verdict::Allowed);

	// A program with no rule asks and reports what to grant.
	let unknown = policy.allows_bash("rm -rf target").unwrap();
	assert_eq!(unknown.verdict, Verdict::Ask);
	assert_eq!(unknown.asks, vec![Action::run_command("rm")]);

	// `sh -c` is parsed so the inner program is still checked.
	let inner = policy.allows_bash("sh -c 'sed -i s/a/b/ x'").unwrap();
	assert_eq!(inner.verdict, Verdict::Denied);
}

#[test]
fn a_denied_bash_call_reports_which_program_was_denied() {
	// The verdict alone cannot tell `bash ls` from a session with no `bash` tool
	// at all, and the refusal message used to guess wrong. Naming the program is
	// what lets the model switch program instead of abandoning the shell.
	let policy = Policy::new().with_rules(default_session_rules("/repo"));

	let ls = policy.allows_bash("ls -la").unwrap();
	assert_eq!(ls.verdict, Verdict::Denied);
	assert_eq!(ls.denied, vec!["ls".to_string()]);

	// Every denied program is reported, in command order, and only once.
	let both = policy.allows_bash("cd /tmp && ls && cat Cargo.toml").unwrap();
	assert_eq!(both.verdict, Verdict::Denied);
	assert_eq!(both.denied, vec!["ls".to_string(), "cat".to_string()]);

	// An allowed command reports nothing: the shell is fine, so the message must
	// not imply a program was refused.
	let ok = policy.allows_bash("cd crates/tools && git status").unwrap();
	assert_eq!(ok.verdict, Verdict::Allowed);
	assert!(ok.denied.is_empty(), "{:?}", ok.denied);

	// A program that merely asks is not denied, so it must not be named either.
	let ask = policy.allows_bash("rm -rf target").unwrap();
	assert_eq!(ask.verdict, Verdict::Ask);
	assert!(ask.denied.is_empty(), "{:?}", ask.denied);
}

#[test]
fn default_session_rules_allow_absolute_paths_inside_the_project_and_tmp() {
	let policy = Policy::new().with_rules(default_session_rules("/work/repo"));

	for target in [
		"/work/repo",
		"/work/repo/src/main.rs",
		"/tmp/scratch.txt",
		"/tmp/build/out",
	] {
		assert_eq!(
			policy.allows(&Action::read_file(target)).unwrap(),
			Verdict::Allowed,
			"expected read of {target} to be allowed"
		);
	}
	assert_eq!(
		policy
			.allows(&Action::write_file("/work/repo/src/main.rs"))
			.unwrap(),
		Verdict::Allowed
	);
	assert_eq!(
		policy.allows(&Action::write_file("/tmp/scratch.txt")).unwrap(),
		Verdict::Allowed
	);

	// A scoped allow must not become a traversal or reach outside both roots.
	for target in [
		"/etc/passwd",
		"/work/repo/../secret",
		"/work/repo/../../etc/passwd",
		"/tmp/../etc/passwd",
	] {
		assert_eq!(
			policy.allows(&Action::read_file(target)).unwrap(),
			Verdict::Denied,
			"expected read of {target} to be denied"
		);
	}
}

#[test]
fn an_allowed_pipeline_is_not_vetoed_by_its_downstream_filter() {
	let policy = Policy::new().with_rules(default_session_rules("/repo"));

	// The producer is allowed; the filter only trims its output. Before this,
	// one denied `tail`/`head`/`grep` turned the whole line into a denial.
	for command in [
		"git diff 2>&1 | tail -5",
		"git diff src/main.rs | head -50",
		"git status 2>&1 | grep -c warning",
		"git diff --stat | head -c 100",
		"cd crates/tools && git status | tail -20",
	] {
		assert_eq!(
			policy.allows_bash(command).unwrap().verdict,
			Verdict::Allowed,
			"{command}"
		);
	}

	// A filter used as the reader is still a shell replacement, and a denied
	// producer is not rescued by piping it into an allowed filter.
	for command in [
		"grep -n permission src/main.rs",
		"cat Cargo.toml | grep name",
		"ls | head",
	] {
		assert_eq!(
			policy.allows_bash(command).unwrap().verdict,
			Verdict::Denied,
			"{command}"
		);
	}

	// The bounded filters are ordinary pipeline tools now, not prompts.
	for command in ["head -5 src/main.rs", "wc -l src/main.rs", "sort Cargo.toml"] {
		assert_eq!(
			policy.allows_bash(command).unwrap().verdict,
			Verdict::Allowed,
			"{command}"
		);
	}
}

#[test]
fn a_heredoc_body_is_not_parsed_as_programs() {
	let policy = Policy::new().with_rules(default_session_rules("/repo"));

	// The script starts lines with `tail` and `head`, which used to be read as
	// programs and veto the whole `python3 - <<'PY'` command. `python3` is not in
	// the basic profile any more, so the verdict is Ask — but the body must still
	// contribute no programs, or the ask would name `tail`/`head` instead.
	let script = "python3 - <<'PY'\ntail = \"\"\"\nhead = 1\nPY\n";
	assert_eq!(policy.allows_bash(script).unwrap().verdict, Verdict::Ask);
	assert_eq!(parse_programs(script), vec!["python3"]);

	// The line that opens the heredoc is still checked.
	let denied = "cat <<'EOF' > x\nhello\nEOF\n";
	assert_eq!(policy.allows_bash(denied).unwrap().verdict, Verdict::Denied);
}

#[test]
fn parse_programs_handles_pipelines_wrappers_and_shell_c() {
	assert_eq!(parse_programs("cargo test"), vec!["cargo"]);
	assert_eq!(
		parse_programs("cd x && cargo build"),
		vec!["cd", "cargo"]
	);
	assert_eq!(
		parse_programs("cat a | grep b | wc -l"),
		vec!["cat", "grep", "wc"]
	);
	assert_eq!(
		parse_programs("sudo env FOO=1 python3 script.py"),
		vec!["python3"]
	);
	assert_eq!(
		parse_programs("xargs -n 1 sed -i"),
		vec!["sed"]
	);
	assert_eq!(
		parse_programs("sh -c 'cargo test && sed -n 1p x'"),
		vec!["sh", "cargo", "sed"]
	);
	assert_eq!(
		parse_programs("echo 'sed is not a program here'"),
		vec!["echo"]
	);
}

#[test]
fn parse_programs_skips_shell_keywords_and_redirect_targets() {
	// Keywords are syntax, not programs. `for` and `done` used to contribute
	// their own asks, so one loop raised three separate permission questions.
	assert_eq!(
		parse_programs("for i in 1 2 3; do echo $i; done"),
		vec!["echo"]
	);
	assert_eq!(
		parse_programs("if true; then echo ok; else echo no; fi"),
		vec!["true", "echo", "echo"]
	);
	assert_eq!(
		parse_programs("while test -f x; do sleep 1; done"),
		vec!["test", "sleep"]
	);
	assert_eq!(parse_programs("! grep x y"), vec!["grep"]);

	// The `1` in `2>&1` is a redirect target split off by `&`.
	assert_eq!(
		parse_programs("nohup sleep 8 >/tmp/x 2>&1 &"),
		vec!["sleep"]
	);
}

#[test]
fn grant_summary_names_the_actions_a_session_allow_would_store() {
	let actions = vec![
		Action::run_command("mkdir"),
		Action::run_command("sleep"),
		Action::run_command("sleep"),
	];
	let target = Action::run_command("mkdir -p /tmp/x; sleep 1");
	let request = ApprovalRequest {
		tool: "bash",
		actions: &actions,
		target: Some(&target),
	};

	assert_eq!(request.summary(), "command mkdir -p /tmp/x; sleep 1");
	// A session grant is per program, so the prompt must not pretend it covers
	// only the command line the user was shown.
	assert_eq!(request.grant_summary(), "command mkdir, command sleep");
	// Neither program can start another one, so there is nothing to warn about.
	assert_eq!(request.warning(), None);
}

#[test]
fn an_interpreter_grant_is_flagged_as_arbitrary_code() {
	// The policy only reads the command string, so `python3` stands for whatever
	// it execs. This is the case that made a denied `sed`/`ls` run anyway.
	assert!(Action::run_command("python3 -c 'print(1)'").invokes_interpreter());
	// Versioned interpreters are the same door; a virtualenv is just a path.
	assert!(Action::run_command("python3.12 x.py").invokes_interpreter());
	assert!(Action::run_command("/repo/myenv/bin/python x.py").invokes_interpreter());
	assert!(Action::run_command("~/myenv/bin/python").invokes_interpreter());
	assert!(Action::run_command("cargo test").invokes_interpreter());
	// The shell itself is the widest case, and the tool axis is the same door.
	assert!(Action::tool("bash").invokes_interpreter());

	// A single-purpose program is not a launcher, so the warning would be noise.
	assert!(!Action::run_command("mkdir -p x").invokes_interpreter());
	assert!(!Action::run_command("grep -n x file").invokes_interpreter());
	assert!(!Action::read_file("src/main.rs").invokes_interpreter());
	assert!(!Action::network("https://example.com").invokes_interpreter());
	assert!(!Action::tool("read_file").invokes_interpreter());
	// `git` is deliberately included: a pager, a hook, and `git -c core.pager=…`
	// all start another program.
	assert!(Action::run_command("git log").invokes_interpreter());

	let actions = vec![
		Action::run_command("mkdir"),
		Action::run_command("python3"),
	];
	let target = Action::run_command("mkdir x && python3 y.py");
	let request = ApprovalRequest {
		tool: "bash",
		actions: &actions,
		target: Some(&target),
	};
	let warning = request.warning().expect("an interpreter grant must warn");
	assert!(warning.contains("python3"), "{warning}");
	// The plain program in the same command must not be named as the culprit.
	assert!(!warning.contains("mkdir"), "{warning}");
}

#[test]
fn an_interpreter_warning_names_each_program_once() {
	// `Vec::dedup` only removes adjacent duplicates, so a command that mentions
	// the same interpreter twice used to print "python3, ls, python3".
	let actions = vec![
		Action::run_command("python3"),
		Action::run_command("cargo"),
		Action::run_command("python3"),
	];
	let target = Action::run_command("python3 a && cargo b && python3 c");
	let request = ApprovalRequest {
		tool: "bash",
		actions: &actions,
		target: Some(&target),
	};
	let warning = request.warning().expect("an interpreter grant must warn");
	assert_eq!(warning.matches("python3").count(), 1, "{warning}");
	assert_eq!(warning.matches("cargo").count(), 1, "{warning}");
}

#[test]
fn rule_serde_accepts_allow_and_ask() {
	let allow: Rule = serde_json::from_str(r#"{"kind":"ReadFile","pattern":"src/**","allow":true}"#)
		.unwrap();
	assert_eq!(allow.decision, Decision::Allow);
	let deny: Rule = serde_json::from_str(r#"{"kind":"WriteFile","pattern":"src/**","allow":false}"#)
		.unwrap();
	assert_eq!(deny.decision, Decision::Deny);
	let ask: Rule = serde_json::from_str(r#"{"kind":"Tool","pattern":"bash","allow":"ask"}"#)
		.unwrap();
	assert_eq!(ask.decision, Decision::Ask);

	let round_trip = serde_json::to_string(&ask).unwrap();
	assert!(round_trip.contains(r#""allow":"ask""#), "{round_trip}");
	assert_eq!(
		serde_json::from_str::<Rule>(&round_trip).unwrap().decision,
		Decision::Ask
	);

	let bad = serde_json::from_str::<Rule>(r#"{"kind":"Tool","pattern":"bash","allow":"maybe"}"#)
		.unwrap_err()
		.to_string();
	assert!(bad.contains("true, false, or \"ask\""), "{bad}");
}

#[test]
fn allow_action_repeats_the_exact_action() {
	let action = Action::tool("write_file");
	let grant = Rule::allow_action(&action);
	assert_eq!(grant.kind, ActionKind::Tool);
	assert_eq!(grant.pattern, "write_file");
	assert_eq!(grant.decision, Decision::Allow);
	assert!(grant.matches(&action));
}

#[test]
fn explicit_allow_rule_matches() {
	let policy = Policy::new().with_rule(Rule::allow_read("src/*.rs"));
	assert_eq!(
		policy.allows(&Action::read_file("src/lib.rs")).unwrap(),
		Verdict::Allowed
	);
	assert_eq!(
		policy.allows(&Action::read_file("README.md")).unwrap(),
		Verdict::Denied
	);
}

#[test]
fn explicit_deny_rule_matches() {
	let policy = Policy::allow_all().with_rule(Rule::deny_write("secrets/*"));
	assert_eq!(
		policy.allows(&Action::write_file("secrets/key.txt")).unwrap(),
		Verdict::Denied
	);
	assert_eq!(
		policy.allows(&Action::write_file("src/lib.rs")).unwrap(),
		Verdict::Allowed
	);
}

#[test]
fn star_matches_within_single_directory() {
	let policy = Policy::new().with_rule(Rule::allow_read("docs/*.md"));
	assert_eq!(
		policy.allows(&Action::read_file("docs/guide.md")).unwrap(),
		Verdict::Allowed
	);
	// `*` does not cross a directory boundary.
	assert_eq!(
		policy.allows(&Action::read_file("docs/sub/guide.md")).unwrap(),
		Verdict::Denied
	);
}

#[test]
fn double_star_crosses_directories() {
	let policy = Policy::new().with_rule(Rule::allow_read("**/*.rs"));
	assert_eq!(
		policy.allows(&Action::read_file("src/lib.rs")).unwrap(),
		Verdict::Allowed
	);
	assert_eq!(
		policy
			.allows(&Action::read_file("crates/tools/src/lib.rs"))
			.unwrap(),
		Verdict::Allowed
	);
}

#[test]
fn double_star_slash_matches_zero_or_more_levels() {
	let policy = Policy::new().with_rule(Rule::allow_read("crates/**/lib.rs"));
	assert_eq!(policy.allows(&Action::read_file("crates/lib.rs")).unwrap(), Verdict::Allowed);
	assert_eq!(
		policy
			.allows(&Action::read_file("crates/tools/src/lib.rs"))
			.unwrap(),
		Verdict::Allowed
	);
}

#[test]
fn first_matching_rule_wins() {
	let policy = Policy::new()
		.with_rule(Rule::deny_read("src/*.rs"))
		.with_rule(Rule::allow_read("src/lib.rs"));
	assert_eq!(
		policy.allows(&Action::read_file("src/lib.rs")).unwrap(),
		Verdict::Denied
	);
}

#[test]
fn action_kinds_do_not_cross_match() {
	let policy = Policy::new().with_rule(Rule::allow_read("*"));
	// A read rule must not match a write action.
	assert_eq!(
		policy.allows(&Action::write_file("anything.txt")).unwrap(),
		Verdict::Denied
	);
}

#[test]
fn read_write_command_network_constructors() {
	assert_eq!(Action::read_file("a/b").target, "a/b");
	assert_eq!(Action::write_file("a/b").target, "a/b");
	assert_eq!(Action::run_command("echo x").target, "echo x");
	assert_eq!(
		Action::network("https://example.com").target,
		"https://example.com"
	);
}

#[test]
fn action_kind_debug_and_equality() {
	assert_eq!(ActionKind::ReadFile, ActionKind::ReadFile);
	assert_ne!(ActionKind::ReadFile, ActionKind::WriteFile);
	let _ = format!("{:?}", ActionKind::Network);
	let _ = format!("{:?}", ActionKind::Tool);
}

#[test]
fn rule_constructors_set_kind_and_decision() {
	assert!(matches!(Rule::allow_read("x").kind, ActionKind::ReadFile));
	assert!(Rule::allow_read("x").is_allow());
	assert!(!Rule::deny_read("x").is_allow());
	assert_eq!(Rule::ask_read("x").decision, Decision::Ask);
	assert!(matches!(Rule::allow_write("x").kind, ActionKind::WriteFile));
	assert!(matches!(Rule::allow_command("x").kind, ActionKind::RunCommand));
	assert!(matches!(Rule::allow_network("x").kind, ActionKind::Network));
	assert!(!Rule::deny_network("x").is_allow());
	assert_eq!(Rule::ask_tool("bash").kind, ActionKind::Tool);
	assert!(Rule::allow_tool("read_file").is_allow());
}

#[test]
fn rule_matches_kind_and_pattern() {
	let read_rule = Rule::allow_read("src/*.rs");
	assert!(read_rule.matches(&Action::read_file("src/lib.rs")));
	assert!(!read_rule.matches(&Action::read_file("README.md")));
	assert!(!read_rule.matches(&Action::write_file("src/lib.rs")));

	let net_rule = Rule::allow_network("https://example.com/*");
	assert!(net_rule.matches(&Action::network("https://example.com/a")));
	assert!(!net_rule.matches(&Action::network("https://other.com/a")));
}

#[test]
fn double_star_slash_matches_optional_leading_directories() {
	assert!(glob_matches("**/foo", "foo"));
	assert!(glob_matches("**/foo", "a/foo"));
	assert!(glob_matches("**/foo", "/foo"));
	assert!(!glob_matches("**/foo", "a/bar"));
}

#[test]
fn star_does_not_cross_a_slash_but_double_star_does() {
	assert!(glob_matches("docs/*.md", "docs/guide.md"));
	assert!(!glob_matches("docs/*.md", "docs/sub/guide.md"));
	assert!(glob_matches("docs/**.md", "docs/sub/guide.md"));
	assert!(glob_matches("**", ""));
	assert!(glob_matches("*", ""));
}

#[test]
fn matching_long_commands_is_iterative() {
	// A recursive `*` matcher overflows the stack on a command this long.
	let command = "a".repeat(100_000);
	assert!(glob_matches("*", &command));
	assert!(!glob_matches("*b", &command));
	assert!(glob_matches("**", &command));
	assert!(!glob_matches("a*a*a*a*a*a*a*a*a*a*b", &command));
}

#[test]
fn session_grant_precedes_the_ask_it_overrides() {
    // The grant is inserted at the front because rules are first-match-wins;
    // appending it would leave the earlier ask in control.
    let tool = Action::tool("write_file");
    let mut rules = default_session_rules("/repo");
    assert_eq!(
        Policy::new().with_rules(rules.clone()).allows(&tool).unwrap(),
        Verdict::Ask
    );
    rules.insert(0, Rule::allow_action(&tool));
    assert_eq!(
        Policy::new().with_rules(rules).allows(&tool).unwrap(),
        Verdict::Allowed
    );

    let mut rules = default_session_rules("/repo");
    assert_eq!(
        Policy::new()
            .with_rules(rules.clone())
            .allows_bash("rm -rf target")
            .unwrap()
            .verdict,
        Verdict::Ask
    );
    rules.insert(0, Rule::allow_action(&Action::run_command("rm")));
    assert_eq!(
        Policy::new()
            .with_rules(rules)
            .allows_bash("rm -rf target")
            .unwrap()
            .verdict,
        Verdict::Allowed
    );
}

#[test]
fn access_grants_cover_nested_paths_and_keep_their_mode() {
	let parent = AccessGrant::write("/var/tmp/work");
	assert!(parent.covers(&AccessGrant::read("/var/tmp/work")));
	assert!(parent.covers(&AccessGrant::write("/var/tmp/work/sub")));
	assert!(parent.covers(&AccessGrant::read("/var/tmp/work/sub/deep")));

	// A read grant cannot satisfy a write request, and a sibling is not covered.
	let read = AccessGrant::read("/var/tmp/work");
	assert!(!read.covers(&AccessGrant::write("/var/tmp/work/sub")));
	assert!(!parent.covers(&AccessGrant::write("/var/tmp/workshop")));
	assert!(!parent.covers(&AccessGrant::write("/var/tmp")));

	// Grants serialize into the session row and read back unchanged.
	let grants = vec![read, AccessGrant::write("/var/tmp/out")];
	let json = serde_json::to_string(&grants).unwrap();
	assert_eq!(
		serde_json::from_str::<Vec<AccessGrant>>(&json).unwrap(),
		grants
	);
}
