use super::*;

/// The grant is **per tool alias**, never a `mcp__server__*` wildcard: a wildcard
/// would let a server run a tool whose description the user never saw.
#[test]
fn activation_allows_one_alias_per_listed_tool() {
    let tools = vec![tool("read_file"), tool("conf.settings.read")];
    let activation = super::activate::session_rules("fs", &tools, &[]);

    assert_eq!(
        activation.aliases,
        vec!["mcp__fs__read_file", "mcp__fs__conf_settings_read"]
    );
    assert_eq!(activation.rules.len(), 2);
    for rule in &activation.rules {
        assert!(rule.is_allow());
        assert_eq!(rule.kind, permissions::ActionKind::Tool);
        assert_ne!(rule.pattern, "mcp__fs__*", "no wildcard may be granted");
        assert_ne!(rule.pattern, "*");
    }
}

/// A manifest's narrowing comes first, because the policy is first-match-wins and
/// an `ask` placed after the per-tool `allow` could never fire.
#[test]
fn a_manifest_narrowing_precedes_the_grants() {
    let tools = vec![tool("read_file")];
    let narrowings = vec![permissions::Rule::deny_tool("mcp__fs__read_file")];
    let activation = super::activate::session_rules("fs", &tools, &narrowings);

    assert_eq!(activation.rules.len(), 2);
    assert_eq!(activation.rules[0].decision, permissions::Decision::Deny);
    assert_eq!(activation.rules[1].decision, permissions::Decision::Allow);

    // And the deny actually decides the call.
    let policy = permissions::Policy::new().with_rules(activation.rules.clone());
    let verdict = policy
        .allows(&permissions::Action::tool("mcp__fs__read_file"))
        .unwrap();
    assert_eq!(verdict, permissions::Verdict::Denied);
}

/// A server whose own manifest denies everything grants nothing, so the caller can
/// say so instead of claiming an activation that cannot work.
#[test]
fn a_fully_denied_server_is_not_useful() {
    let tools = vec![tool("read_file")];
    let narrowings = vec![permissions::Rule::deny_tool("mcp__fs__read_file")];
    let activation = super::activate::session_rules("fs", &tools, &narrowings);
    assert!(!is_useful(&activation));

    let open = super::activate::session_rules("fs", &tools, &[]);
    assert!(is_useful(&open));
}

#[test]
fn a_server_with_no_tools_grants_nothing() {
    let activation = super::activate::session_rules("empty", &[], &[]);
    assert!(activation.aliases.is_empty());
    assert!(activation.rules.is_empty());
    assert!(!is_useful(&activation));
}

/// Mentioning a server twice in one session must not rewrite the session row the
/// second time.
#[test]
fn a_second_mention_of_the_same_server_adds_nothing() {
    let tools = vec![tool("read_file")];
    let activation = super::activate::session_rules("fs", &tools, &[]);
    assert!(!already_active(&[], &activation));
    // A session that already carries the grant.
    let stored: Vec<permissions::Rule> = activation.rules.clone();
    assert!(already_active(&stored, &activation));

    // An allow for a *different* server does not count.
    let other = super::activate::session_rules("other", &tools, &[]);
    assert!(!already_active(&other.rules, &activation));
}

/// Only the tool axis can narrow an MCP call: a stdio server has no path, command,
/// or URL the harness can attribute.
#[test]
fn non_tool_narrowings_are_dropped() {
    let narrowings = vec![
        permissions::Rule::deny_command("rm"),
        permissions::Rule::deny_tool("mcp__fs__read_file"),
    ];
    let kept = tool_narrowings(&narrowings);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].pattern, "mcp__fs__read_file");
}

// ----------------------------------------------------------------- alias ----

/// OpenAI-compatible endpoints require `^[A-Za-z0-9_-]{1,64}$`, while MCP allows
/// `.` and 128 characters, so the alias is derived rather than passed through.
#[test]
fn alias_is_sanitized_and_capped_at_64() {
    assert_eq!(
        alias("filesystem", "read_file"),
        "mcp__filesystem__read_file"
    );
    assert_eq!(alias("my.server", "read.file"), "mcp__my_server__read_file");
    let long = alias(&"a".repeat(60), &"b".repeat(60));
    assert_eq!(long.len(), 64);
    assert!(long.starts_with("mcp__"));
}

/// The hash suffix must be deterministic: a transcript has to replay to the same
/// call, and a stable string keeps the provider's prompt cache valid.
#[test]
fn a_truncated_alias_is_stable_across_calls() {
    let server = "s".repeat(50);
    let tool = "t".repeat(50);
    assert_eq!(alias(&server, &tool), alias(&server, &tool));
}

/// Two different long names may truncate to the same 57-char prefix; the FNV
/// suffix is what keeps them distinct.
#[test]
fn truncated_aliases_with_the_same_prefix_stay_distinct() {
    let server = "x".repeat(50);
    let a = alias(&server, &format!("{}a", "y".repeat(40)));
    let b = alias(&server, &format!("{}b", "y".repeat(40)));
    assert_eq!(a.len(), 64);
    assert_eq!(b.len(), 64);
    assert_ne!(a, b);
}

#[test]
fn is_mcp_tool_is_the_prefix_test_the_turn_loop_uses() {
    assert!(is_mcp_tool("mcp__filesystem__read_file"));
    // Built-ins are all bare snake_case, so the prefix collides with nothing.
    for spec in tools::tools() {
        assert!(
            !is_mcp_tool(spec.name.as_ref()),
            "{} must not look like MCP",
            spec.name
        );
    }
}

// -------------------------------------------------------------- results ----
