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
fn an_explicit_grant_snapshot_is_authoritative_over_the_ambient_registry() {
    use permissions::{AccessGrant, Action, Verdict};

    let mut session = session_at("/var/tmp/project", "You are a test.");
    session.permissions = permissions::default_session_rules(&session.cwd);
    tools::sandbox::set_access_grants(vec![AccessGrant::write("/var/tmp/ambient-only")]);

    let scoped = [AccessGrant::write("/var/tmp/scoped-only")];
    let policy = crate::turn::policy_for_grants(&session, &scoped);
    assert_eq!(
        policy
            .allows(&Action::write_file("/var/tmp/scoped-only/x"))
            .unwrap(),
        Verdict::Allowed
    );
    assert_eq!(
        policy
            .allows(&Action::write_file("/var/tmp/ambient-only/x"))
            .unwrap(),
        Verdict::Denied,
        "an ambient grant must not leak into an explicit snapshot"
    );

    // An empty snapshot stays empty rather than falling back to the ambient grant.
    let empty = crate::turn::policy_for_grants(&session, &[]);
    assert_eq!(
        empty
            .allows(&Action::write_file("/var/tmp/scoped-only/x"))
            .unwrap(),
        Verdict::Denied
    );
    tools::sandbox::set_access_grants(Vec::new());
}

#[test]
fn concurrent_turn_policies_keep_disjoint_grants_and_owners() {
    use permissions::{AccessGrant, Action, Verdict};
    use std::sync::{Arc, Barrier};

    let base = std::path::Path::new("/var/tmp");
    if !base.is_dir() {
        return;
    }
    let tag = format!(
        "chat-scope-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let grant_a = base.join(format!("{tag}-a"));
    let grant_b = base.join(format!("{tag}-b"));
    let third = base.join(format!("{tag}-third"));
    for dir in [&grant_a, &grant_b, &third] {
        std::fs::create_dir_all(dir).expect("create grant test dir");
    }
    let _cleanup_a = TempDir(grant_a.clone());
    let _cleanup_b = TempDir(grant_b.clone());
    let _cleanup_third = TempDir(third.clone());
    let a = grant_a.to_string_lossy().to_string();
    let b = grant_b.to_string_lossy().to_string();
    let other = third.to_string_lossy().to_string();

    let barrier = Arc::new(Barrier::new(2));
    let check =
        |session_id: String, own: String, other: String, third: String, barrier: Arc<Barrier>| {
            let mut session = session_at("/var/tmp/project", "You are a test.");
            session.id = session_id.clone();
            session.permissions = permissions::default_session_rules(&session.cwd);
            std::thread::spawn(move || {
                let grants = [AccessGrant::write(&own)];
                let policy = crate::turn::policy_for_grants(&session, &grants);
                barrier.wait();
                assert_eq!(
                    policy
                        .allows(&Action::write_file(format!("{own}/x")))
                        .unwrap(),
                    Verdict::Allowed,
                    "own grant must stay usable in {session_id}"
                );
                assert_eq!(
                    policy
                        .allows(&Action::write_file(format!("{other}/x")))
                        .unwrap(),
                    Verdict::Denied,
                    "the sibling's grant leaked into {session_id}"
                );
                assert_eq!(
                    policy
                        .allows(&Action::write_file(format!("{third}/x")))
                        .unwrap(),
                    Verdict::Denied,
                    "an unrelated path leaked into {session_id}"
                );
                assert!(
                    !crate::turn::list_dir_needs_access_with_grants(
                        &session,
                        &serde_json::json!({"path": own}),
                        &grants
                    ),
                    "own grant should already cover list_dir"
                );
                assert!(
                    crate::turn::list_dir_needs_access_with_grants(
                        &session,
                        &serde_json::json!({"path": other}),
                        &grants
                    ),
                    "the sibling's directory must still need access"
                );
            })
        };
    let first = check(
        "session-a".to_string(),
        a.clone(),
        b.clone(),
        other.clone(),
        Arc::clone(&barrier),
    );
    let second = check("session-b".to_string(), b, a, other, Arc::clone(&barrier));
    first.join().expect("policy thread a");
    second.join().expect("policy thread b");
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
fn an_unrestricted_list_dir_can_request_read_access_inline() {
    use permissions::{Action, Verdict};

    let session = session_at("/var/tmp/project", "You are a test.");
    assert!(session.permissions.is_empty());
    let policy = crate::turn::policy_for_session(&session);
    assert_eq!(
        policy.allows(&Action::tool("list_dir")).unwrap(),
        Verdict::Allowed
    );
    assert_eq!(
        crate::turn::access_grant_for_list_dir(&serde_json::json!({"path": "/"})),
        None
    );
}

#[test]
fn list_dir_home_aliases_request_the_directory_that_will_be_listed() {
    let Ok(home) = std::fs::canonicalize(permissions::home_dir()) else {
        return;
    };
    if home.parent().is_none() {
        return;
    }
    for path in ["~/", "$HOME/", "${HOME}/"] {
        let args = serde_json::json!({ "path": path });
        let grant = crate::turn::access_grant_for_list_dir(&args).unwrap();
        assert_eq!(
            grant,
            permissions::AccessGrant::read(home.to_string_lossy().to_string())
        );
        let resolved = crate::turn::with_resolved_paths("list_dir", &args);
        assert_eq!(resolved["path"], grant.path);
    }
}

#[test]
fn listing_the_launch_directory_does_not_prompt() {
    use crate::turn::list_dir_needs_access;
    use permissions::AccessGrant;

    // Regression: every `list_dir` was treated as a directory request, so the first
    // call in a fresh session asked the user to approve reading the very project
    // they launched the harness in — a prompt nobody could answer usefully, since
    // that read is already part of the session's rules.
    let launch = std::env::current_dir().expect("a launch directory");
    let launch = launch.canonicalize().unwrap_or(launch);
    let launch = launch.to_string_lossy().to_string();
    let cwd = launch.clone();
    let mut session = session_at(&cwd, "You are a test.");
    session.permissions = permissions::default_session_rules(&cwd);
    tools::sandbox::set_access_grants(Vec::new());

    let args = serde_json::json!({ "path": launch });
    assert!(
        !list_dir_needs_access(&session, &args),
        "the launch directory is part of the session's own rules"
    );
    // The pathless and relative spellings name the same directory.
    assert!(!list_dir_needs_access(&session, &serde_json::json!({})));
    assert!(!list_dir_needs_access(
        &session,
        &serde_json::json!({ "path": "crates" })
    ));
    // `/tmp` is granted by the default profile.
    assert!(!list_dir_needs_access(
        &session,
        &serde_json::json!({ "path": "/tmp" })
    ));
    // A file, or `/`, is the tool's own error to report, not a permission question.
    assert!(!list_dir_needs_access(
        &session,
        &serde_json::json!({ "path": format!("{launch}/Cargo.toml") })
    ));
    assert!(!list_dir_needs_access(
        &session,
        &serde_json::json!({ "path": "/" })
    ));

    // A directory outside every root is a request.
    let outside =
        std::path::PathBuf::from("/var/tmp").join(format!("chat-outside-{}", std::process::id()));
    std::fs::create_dir_all(&outside).unwrap();
    let _cleanup = TempDir(outside.clone());
    let outside_args = serde_json::json!({ "path": outside.to_string_lossy() });
    assert!(
        list_dir_needs_access(&session, &outside_args),
        "a directory the session may not read is what the question is for"
    );
    // ... unless a grant already covers it.
    tools::sandbox::set_access_grants(vec![AccessGrant::read(
        outside.to_string_lossy().to_string(),
    )]);
    assert!(!list_dir_needs_access(&session, &outside_args));
    tools::sandbox::set_access_grants(Vec::new());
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
