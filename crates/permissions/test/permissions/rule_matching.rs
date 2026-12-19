use super::*;

#[test]
fn rule_serde_accepts_allow_and_ask() {
    let allow: Rule =
        serde_json::from_str(r#"{"kind":"ReadFile","pattern":"src/**","allow":true}"#).unwrap();
    assert_eq!(allow.decision, Decision::Allow);
    let deny: Rule =
        serde_json::from_str(r#"{"kind":"WriteFile","pattern":"src/**","allow":false}"#).unwrap();
    assert_eq!(deny.decision, Decision::Deny);
    let ask: Rule =
        serde_json::from_str(r#"{"kind":"Tool","pattern":"bash","allow":"ask"}"#).unwrap();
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
        policy
            .allows(&Action::write_file("secrets/key.txt"))
            .unwrap(),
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
        policy
            .allows(&Action::read_file("docs/sub/guide.md"))
            .unwrap(),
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
    assert_eq!(
        policy.allows(&Action::read_file("crates/lib.rs")).unwrap(),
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
    assert!(matches!(
        Rule::allow_command("x").kind,
        ActionKind::RunCommand
    ));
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
