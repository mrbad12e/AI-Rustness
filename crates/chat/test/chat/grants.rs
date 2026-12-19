use super::*;

#[test]
fn a_directory_grant_lets_the_builtin_tools_use_it() {
    use permissions::{AccessGrant, Action, Verdict};

    let mut session = session_at("/var/tmp/project", "You are a test.");
    session.permissions = permissions::default_session_rules(&session.cwd);
    tools::sandbox::set_access_grants(Vec::new());

    // The builder profile denies absolute paths outside the project and /tmp,
    // so this is the same wall the model hits before it asks for access.
    let denied = crate::turn::policy_for_session(&session);
    assert_eq!(
        denied
            .allows(&Action::write_file("/var/tmp/out/x"))
            .unwrap(),
        Verdict::Denied
    );

    tools::sandbox::set_access_grants(vec![AccessGrant::write("/var/tmp/out")]);
    let granted = crate::turn::policy_for_session(&session);
    assert_eq!(
        granted
            .allows(&Action::write_file("/var/tmp/out/x"))
            .unwrap(),
        Verdict::Allowed
    );
    assert_eq!(
        granted
            .allows(&Action::read_file("/var/tmp/out/x"))
            .unwrap(),
        Verdict::Allowed
    );
    assert_eq!(
        granted.allows(&Action::write_file("/etc/passwd")).unwrap(),
        Verdict::Denied
    );

    tools::sandbox::set_access_grants(Vec::new());
}

#[test]
fn turn_grants_merge_session_and_project_access_by_path() {
    use permissions::AccessGrant;

    let session = vec![
        AccessGrant::read("/var/tmp/shared"),
        AccessGrant::read("/var/tmp/session"),
    ];
    let project = vec![
        AccessGrant::write("/var/tmp/shared"),
        AccessGrant::read("/var/tmp/project"),
    ];

    let merged = crate::turn::merge_grants(&session, &project);
    assert_eq!(merged.len(), 3, "{merged:?}");
    // The project's write answer widens the session's read grant in place.
    assert_eq!(merged[0].path, "/var/tmp/shared");
    assert!(
        merged[0].write,
        "write must win over a read for the same path"
    );
    assert_eq!(merged[1].path, "/var/tmp/session");
    assert!(!merged[1].write);
    assert_eq!(merged[2].path, "/var/tmp/project");
}

#[test]
fn an_unrestricted_session_still_asks_for_directory_access() {
    // A session with no rules uses `Policy::allow_all`, which must not turn the
    // consent request into an automatic grant. The turn forces the ask; this
    // pins the policy half of that, and `request_access` is not in the path
    // map, so only the tool axis sees it.
    use permissions::{Action, Verdict};

    let session = session_at("/var/tmp/project", "You are a test.");
    assert!(session.permissions.is_empty());
    let policy = crate::turn::policy_for_session(&session);
    assert_eq!(
        policy.allows(&Action::tool("request_access")).unwrap(),
        Verdict::Allowed
    );
    assert!(
        crate::turn::action_for_tool("request_access", &serde_json::json!({}), false).is_none()
    );
    // Malformed and ungrantable requests must reach the tool (and its error)
    // without consuming a permission prompt first.
    assert!(
        crate::turn::access_grant_for_args(&serde_json::json!({"path": "/", "access": "write"}))
            .is_none()
    );
    assert!(
        crate::turn::access_grant_for_args(
            &serde_json::json!({"path": "/var/tmp", "access": "execute"})
        )
        .is_none()
    );
}

#[test]
fn a_tilde_path_is_judged_as_the_home_directory_it_names() {
    use crate::turn::{action_for_tool, with_resolved_paths};
    use permissions::{Policy, Rule, Verdict};
    use serde_json::json;

    let home = permissions::home_dir();
    if home.is_empty() {
        return;
    }

    // The policy is the vault deny plus everything on top of it.
    let policy = Policy::new()
        .with_rules(permissions::vault_rules().read)
        .with_rule(Rule::allow_read("**"));

    // Before: `~/.agents/credential/config.json` does not begin with `/`, so `deny_read("/**")`
    // never matched it and a permissive policy allowed the literal string.
    let raw = action_for_tool(
        "read_file",
        &json!({"path": "~/.agents/credential/config.json"}),
        false,
    );
    assert_eq!(raw.unwrap().target, "~/.agents/credential/config.json");

    // After: the checked target is the real path, so the vault deny applies.
    let resolved = action_for_tool(
        "read_file",
        &json!({"path": "~/.agents/credential/config.json"}),
        true,
    )
    .unwrap();
    assert_eq!(
        resolved.target,
        format!("{home}/.agents/credential/config.json")
    );
    assert_eq!(
        policy.allows(&resolved).unwrap(),
        Verdict::Denied,
        "the credential file must stay closed through a tilde path"
    );

    // And the tool is handed that same expanded path rather than the literal `~`.
    let args = with_resolved_paths(
        "read_file",
        &json!({"path": "~/.agents/credential/config.json"}),
    );
    assert_eq!(
        args["path"].as_str().unwrap(),
        format!("{home}/.agents/credential/config.json")
    );
}

#[test]
fn a_symlink_cannot_carry_a_read_past_the_rules() {
    use crate::turn::action_for_tool;
    use permissions::{Policy, Verdict};
    use serde_json::json;

    let dir = std::env::temp_dir().join(format!("harness-symlink-{}", std::process::id()));
    let _cleanup = TempDir(dir.clone());
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let outside = dir.join("outside.txt");
    std::fs::write(&outside, "secret").unwrap();
    let allowed_dir = dir.join("allowed");
    std::fs::create_dir_all(&allowed_dir).unwrap();
    let link = allowed_dir.join("link.txt");
    std::os::unix::fs::symlink(&outside, &link).unwrap();

    // Only the `allowed` directory is granted.
    let allowed = allowed_dir
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let granted = Policy::new()
        .with_rule(permissions::Rule::allow_read(allowed.clone()))
        .with_rule(permissions::Rule::allow_read(format!("{allowed}/**")));

    // Spelled out, the link looks like a file inside the grant.
    let raw =
        action_for_tool("read_file", &json!({"path": link.to_str().unwrap()}), false).unwrap();
    assert_eq!(granted.allows(&raw).unwrap(), Verdict::Allowed);

    // Resolved, it is the file it points at, which is outside the grant.
    let resolved =
        action_for_tool("read_file", &json!({"path": link.to_str().unwrap()}), true).unwrap();
    assert_eq!(
        granted.allows(&resolved).unwrap(),
        Verdict::Denied,
        "a symlink must be judged by where it leads"
    );
    assert_ne!(raw.target, resolved.target);
}

#[test]
fn the_credential_file_is_denied_even_when_its_directory_is_granted() {
    use crate::turn::policy_for_session;
    use permissions::{Action, Rule, Verdict};

    let home = permissions::home_dir();
    if home.is_empty() {
        return;
    }

    let db = std::env::temp_dir().join(format!("harness-vault-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&db);
    let mut store = store::Store::open(&db).unwrap();
    // AGENTS.md: a test that makes a temp path deletes it, and SQLite leaves
    // sidecar files beside the database.
    let _cleanup = TempDb(db.clone());

    // A session that approved the whole home directory through `request_access`.
    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let rules = vec![
        Rule::allow_read(&home),
        Rule::allow_read(format!("{home}/**")),
        Rule::allow_write(&home),
        Rule::allow_write(format!("{home}/**")),
    ];
    let session = store
        .create_session(store::NewSession {
            provider: "test",
            base_url: "http://localhost",
            model: "test-model",
            cwd: "/tmp",
            system_prompt: "sys",
            options_json: &options.to_json(),
            context_window: 0,
            permissions: &rules,
            ..store::NewSession::default()
        })
        .unwrap();
    // A grant for the home directory is the widest an approval can get, so the
    // vault deny has to survive it.
    tools::sandbox::set_access_grants(vec![permissions::AccessGrant::write(&home)]);
    let policy = policy_for_session(&session);
    tools::sandbox::set_access_grants(Vec::new());
    let vault = format!("{home}/.agents/credential/config.json");

    assert_eq!(
        policy.allows(&Action::read_file(&vault)).unwrap(),
        Verdict::Denied,
        "granting the home directory must not expose the provider credentials"
    );
    assert_eq!(
        policy.allows(&Action::write_file(&vault)).unwrap(),
        Verdict::Denied,
        "the credentials must not be overwritable either"
    );
    // The rest of the granted directory still works.
    assert_eq!(
        policy
            .allows(&Action::read_file(format!("{home}/notes.txt")))
            .unwrap(),
        Verdict::Allowed
    );
    // A skill stays readable: the deny is the one file, not the directory.
    assert_eq!(
        policy
            .allows(&Action::read_file(format!(
                "{home}/.agents/skills/x/SKILL.md"
            )))
            .unwrap(),
        Verdict::Allowed
    );
}
