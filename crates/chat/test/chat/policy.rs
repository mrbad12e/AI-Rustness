use super::*;

#[test]
fn tool_calls_map_to_permission_actions() {
    use crate::turn::{action_for_tool, command_for_tool};
    use permissions::Action;
    use serde_json::json;

    let action = |name: &str, args: &serde_json::Value| action_for_tool(name, args, false).unwrap();

    // Read-only tools resolve to the file/directory they touch.
    let path = json!({"path": "src/main.rs"});
    assert_eq!(action("read_file", &path), Action::read_file("src/main.rs"));
    assert_eq!(
        action("read_lines", &path),
        Action::read_file("src/main.rs")
    );
    // A picture is a read of that file; leaving the arm out would let the tool
    // axis's allow carry a path the read rules never saw.
    assert_eq!(
        action("read_image", &path),
        Action::read_file("src/main.rs")
    );
    // Generation is a write only when the call names a path; otherwise it writes
    // into the configured directory, which this layer cannot know.
    assert_eq!(
        action("generate_image", &json!({"prompt": "x", "path": "out.png"})),
        Action::write_file("out.png")
    );
    assert_eq!(
        action_for_tool("generate_image", &json!({"prompt": "x"}), false),
        None
    );
    assert_eq!(
        action("write_file", &path),
        Action::write_file("src/main.rs")
    );
    assert_eq!(
        action("str_replace", &path),
        Action::write_file("src/main.rs")
    );

    // Path-based search/list tools fall back to the working directory.
    assert_eq!(action("list_dir", &json!({})), Action::read_file("."));
    assert_eq!(
        action("grep", &json!({"pattern": "x"})),
        Action::read_file(".")
    );
    assert_eq!(
        action("grep", &json!({"pattern": "x", "path": "src"})),
        Action::read_file("src")
    );
    assert_eq!(
        action("find_files", &json!({"pattern": "**/*.rs", "base": "src"})),
        Action::read_file("src")
    );
    assert_eq!(
        action("find_files", &json!({"pattern": "**/*.rs"})),
        Action::read_file(".")
    );

    // Command and network tools carry their target.
    assert_eq!(
        action("bash", &json!({"command": "cargo test"})),
        Action::run_command("cargo test")
    );
    assert_eq!(
        action("web_fetch", &json!({"url": "https://example.com"})),
        Action::network("https://example.com")
    );
    assert_eq!(
        action("web_search", &json!({"query": "rust"})),
        Action::network("rust")
    );

    // TODO tools use a synthetic in-memory target under read/write.
    assert_eq!(
        action("todo_list", &json!({})),
        Action::read_file("todo:todos")
    );
    for (name, args) in [
        ("todo_add", json!({"title": "x"})),
        ("todo_toggle", json!({"id": "x", "completed": true})),
        ("todo_rename", json!({"id": "x", "title": "y"})),
        ("todo_remove", json!({"id": "x"})),
    ] {
        assert_eq!(action(name, &args), Action::write_file("todo:todos"));
    }

    // Tools with no target axis are governed by the tool axis alone.
    for name in [
        "recall",
        "note_add",
        "note_search",
        "memory_add",
        "memory_search",
    ] {
        assert_eq!(action_for_tool(name, &json!({}), false), None, "{name}");
    }
    assert_eq!(action_for_tool("future_tool", &json!({}), false), None);

    // The full command line is what the shell policy inspects.
    assert_eq!(
        command_for_tool("bash", &json!({"command": "cargo test"})).as_deref(),
        Some("cargo test")
    );
    assert_eq!(command_for_tool("read_file", &path), None);
}

/// A background job runs the same command line through the same sandbox, so the
/// shell policy must see it exactly as it sees `bash`. If `command_for_tool` or
/// `action_for_tool` omits the arm, `deny_command("sed")` applies to a foreground
/// call and silently does not apply to a job — a difference the model cannot see
/// and the user cannot notice.
#[test]
fn background_exec_is_checked_as_a_command_like_bash() {
    use crate::turn::{action_for_tool, command_for_tool};
    use permissions::{Action, Rule, Verdict};

    let command = "sed -i s/a/b/ src/main.rs";
    let args = serde_json::json!({ "command": command, "log": "/tmp/job.log" });
    for tool in ["bash", "background_exec"] {
        assert_eq!(
            command_for_tool(tool, &args).as_deref(),
            Some(command),
            "{tool} must be inspected as a command line"
        );
        assert_eq!(
            action_for_tool(tool, &args, true),
            Some(Action::run_command(command)),
            "{tool} must carry the command as its policy target"
        );
    }

    // And the policy really refuses it under a deny rule, for both tools.
    let session = store::Session {
        permissions: vec![
            Rule::allow_tool("bash"),
            Rule::allow_tool("background_exec"),
            Rule::deny_command("sed"),
        ],
        ..session_at("/tmp", "You are a test.")
    };
    let policy = crate::turn::policy_for_session(&session);
    for tool in ["bash", "background_exec"] {
        let line = command_for_tool(tool, &args).expect("a command");
        let result = policy.allows_bash(&line).expect("a parsable command");
        assert_eq!(
            result.verdict,
            Verdict::Denied,
            "{tool} slipped past deny_command"
        );
    }
}

#[test]
fn default_session_policy_permits_builtins_and_gates_shell() {
    use crate::turn::{action_for_tool, command_for_tool};
    use permissions::{Action, Policy, Verdict};
    use serde_json::json;

    let policy = Policy::new().with_rules(permissions::default_session_rules("/repo"));

    // Regression: the previous default allowed only `src/**`, so the model could
    // not even list the repository it was asked about (denied `read .`).
    for (name, args) in [
        ("list_dir", json!({})),
        ("grep", json!({"pattern": "permission"})),
        ("find_files", json!({"pattern": "**/*.rs"})),
        (
            "read_file",
            json!({"path": "crates/permissions/src/lib.rs"}),
        ),
        ("read_file", json!({"path": "src/main.rs"})),
    ] {
        assert_eq!(
            policy.allows(&Action::tool(name)).unwrap(),
            Verdict::Allowed,
            "{name} should be allowed on a fresh session"
        );
        let action = action_for_tool(name, &args, false).unwrap();
        assert_eq!(
            policy.allows(&action).unwrap(),
            Verdict::Allowed,
            "{name} target should be allowed on a fresh session"
        );
    }

    // Writes ask at the tool axis but the target axis allows them in-repo.
    let write = action_for_tool("write_file", &json!({"path": "src/main.rs"}), false).unwrap();
    assert_eq!(
        policy.allows(&Action::tool("write_file")).unwrap(),
        Verdict::Ask
    );
    assert_eq!(policy.allows(&write).unwrap(), Verdict::Allowed);
    assert_eq!(
        policy
            .allows(&action_for_tool("str_replace", &json!({"path": "src/x.rs"}), false).unwrap())
            .unwrap(),
        Verdict::Allowed
    );

    // The shell replacements for the built-ins are denied, including through
    // a pipeline, a wrapper, or `sh -c`.
    for command in [
        "ls",
        "cat Cargo.toml",
        "sed -i s/a/b/ x",
        "find . -name '*.rs'",
        "sh -c 'grep x y'",
        "xargs sed -i",
    ] {
        let command = command_for_tool("bash", &json!({"command": command})).unwrap();
        assert_eq!(
            policy.allows_bash(&command).unwrap().verdict,
            Verdict::Denied,
            "{command} should be denied"
        );
    }

    // Basic shell tooling still runs; builds, language runtimes and version
    // control ask first.
    for command in ["echo hi", "uname -a"] {
        let command = command_for_tool("bash", &json!({"command": command})).unwrap();
        assert_eq!(
            policy.allows_bash(&command).unwrap().verdict,
            Verdict::Allowed,
            "{command} should be allowed"
        );
    }
    for command in [
        "cargo test",
        "cargo build",
        "rustc --version",
        "python3 script.py",
        "git status",
    ] {
        let command = command_for_tool("bash", &json!({"command": command})).unwrap();
        assert_eq!(
            policy.allows_bash(&command).unwrap().verdict,
            Verdict::Ask,
            "{command} should ask"
        );
    }

    // An unrecognised program asks, with the program named for the grant.
    let unknown = command_for_tool("bash", &json!({"command": "rm -rf target"})).unwrap();
    let evaluation = policy.allows_bash(&unknown).unwrap();
    assert_eq!(evaluation.verdict, Verdict::Ask);
    assert_eq!(evaluation.asks, vec![Action::run_command("rm")]);

    // TODO mutations are allowed; their target is not a real file.
    assert_eq!(
        policy.allows(&Action::tool("todo_add")).unwrap(),
        Verdict::Allowed
    );
    assert_eq!(
        policy
            .allows(&action_for_tool("todo_add", &json!({"title": "x"}), false).unwrap())
            .unwrap(),
        Verdict::Allowed
    );

    // Web research is allowed for the leader; the shell is still isolated.
    assert_eq!(
        policy.allows(&Action::tool("web_fetch")).unwrap(),
        Verdict::Allowed
    );
    assert_eq!(
        policy
            .allows(&Action::network("https://example.com"))
            .unwrap(),
        Verdict::Allowed
    );
}
