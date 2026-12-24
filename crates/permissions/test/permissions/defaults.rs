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
        policy
            .allows(&Action::network("https://example.com"))
            .unwrap(),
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
        policy
            .allows(&Action::network("https://example.com"))
            .unwrap(),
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
        policy
            .allows(&Action::network("https://example.com"))
            .unwrap(),
        Verdict::Allowed
    );
    assert_eq!(
        policy.allows_bash("uname -a").unwrap().verdict,
        Verdict::Allowed
    );
    assert_eq!(
        policy.allows_bash("df -h").unwrap().verdict,
        Verdict::Allowed
    );
    for command in ["cargo test", "npm install", "pip install requests"] {
        assert_eq!(
            policy.allows_bash(command).unwrap().verdict,
            Verdict::Allowed,
            "expected dependency manager {command} to be available unattended"
        );
    }
    for command in ["curl https://example.com", "wget https://example.com"] {
        assert_eq!(
            policy.allows_bash(command).unwrap().verdict,
            Verdict::Ask,
            "expected download client {command} to require approval"
        );
    }
    assert_eq!(
        policy.allows_bash("ip addr show").unwrap().verdict,
        Verdict::Ask
    );
    assert_eq!(
        policy
            .allows_bash("uname -a && cargo test")
            .unwrap()
            .verdict,
        Verdict::Allowed
    );
    assert_eq!(
        Policy::new()
            .with_rule(Rule::deny_command("uname"))
            .with_rules(default_session_rules("/repo"))
            .allows_bash("uname -a")
            .unwrap()
            .verdict,
        Verdict::Denied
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
        policy
            .allows(&Action::network("https://example.com"))
            .unwrap(),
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
