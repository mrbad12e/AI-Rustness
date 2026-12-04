use super::*;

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
fn default_session_rules_allow_project_reads_only() {
	let policy = Policy::new().with_rules(default_session_rules());

	// Every path the file tools resolve, including the "." that list_dir,
	// find_files, and grep default to, is readable.
	for target in [
		".",
		"src/main.rs",
		"src/schedule.rs",
		"crates/permissions/src/lib.rs",
		"crates/permissions/Cargo.toml",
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

	// Reads cannot escape the launch directory.
	for target in ["..", "../secret", "crates/../../secret", "/etc/passwd"] {
		assert_eq!(
			policy.allows(&Action::read_file(target)).unwrap(),
			Verdict::Denied,
			"expected read of {target} to be denied"
		);
	}

	// The in-memory TODO list is the one writable target.
	assert_eq!(
		policy.allows(&Action::read_file("todo:todos")).unwrap(),
		Verdict::Allowed
	);
	assert_eq!(
		policy.allows(&Action::write_file("todo:todos")).unwrap(),
		Verdict::Allowed
	);

	// Writes, commands, and network stay denied (there is no rule for them).
	assert_eq!(
		policy.allows(&Action::write_file("src/main.rs")).unwrap(),
		Verdict::Denied
	);
	assert_eq!(
		policy.allows(&Action::write_file("crates/permissions/src/lib.rs"))
			.unwrap(),
		Verdict::Denied
	);
	assert_eq!(
		policy.allows(&Action::run_command("cargo test")).unwrap(),
		Verdict::Denied
	);
	assert_eq!(
		policy.allows(&Action::network("https://example.com")).unwrap(),
		Verdict::Denied
	);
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
}

#[test]
fn rule_constructors_set_kind_and_allow() {
	assert!(matches!(Rule::allow_read("x").kind, ActionKind::ReadFile));
	assert!(Rule::allow_read("x").allow);
	assert!(!Rule::deny_read("x").allow);
	assert!(matches!(Rule::allow_write("x").kind, ActionKind::WriteFile));
	assert!(matches!(Rule::allow_command("x").kind, ActionKind::RunCommand));
	assert!(matches!(Rule::allow_network("x").kind, ActionKind::Network));
	assert!(!Rule::deny_network("x").allow);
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
