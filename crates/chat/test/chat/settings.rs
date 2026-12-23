use super::*;

#[test]
fn project_settings_deny_ask_and_allow_are_applied_in_order() {
    use crate::turn::policy_for_session;
    use permissions::{Action, Verdict};

    let dir = std::env::temp_dir().join(format!("harness-projsettings-{}", std::process::id()));
    let _cleanup = TempDir(dir.clone());
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".agents")).unwrap();
    std::fs::write(
        dir.join(".agents/settings.json"),
        r#"{"deny":[{"kind":"run_command","pattern":"gradle"}],
            "ask":[{"kind":"run_command","pattern":"bun"}]}"#,
    )
    .unwrap();

    let db = std::env::temp_dir().join(format!("harness-projdb-{}.db", std::process::id()));
    let _db_cleanup = TempDb(db.clone());
    let _ = std::fs::remove_file(&db);
    let mut store = store::Store::open(&db).unwrap();
    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let profile = permissions::default_session_rules(dir.to_str().unwrap());
    let session = store
        .create_session(store::NewSession {
            provider: "test",
            base_url: "http://localhost",
            model: "test-model",
            cwd: dir.to_str().unwrap(),
            system_prompt: "sys",
            options_json: &options.to_json(),
            context_window: 0,
            permissions: &profile,
            ..store::NewSession::default()
        })
        .unwrap();
    crate::turn::forget_project_settings(session.cwd.as_str());
    let policy = policy_for_session(&session);

    // The project denies `gradle`, which the default profile would only ask about.
    assert_eq!(
        policy.allows(&Action::run_command("gradle")).unwrap(),
        Verdict::Denied,
        "a project deny must beat the profile's catch-all ask"
    );
    // The project makes `bun` ask; the profile already asks, so this is the
    // documented use case rather than a new grant.
    assert_eq!(
        policy.allows(&Action::run_command("bun")).unwrap(),
        Verdict::Ask
    );
    // And the profile still works: `echo` stays allowed, while `cargo` and `git`
    // fall through to the profile's `ask_command("*")` catch-all.
    assert_eq!(
        policy.allows(&Action::run_command("echo")).unwrap(),
        Verdict::Allowed
    );
    assert_eq!(
        policy.allows(&Action::run_command("cargo")).unwrap(),
        Verdict::Ask
    );
    assert_eq!(
        policy.allows(&Action::run_command("git")).unwrap(),
        Verdict::Ask
    );
    // A project file cannot re-open the credentials.
    let vault = format!("{}/.agents/credential/config.json", permissions::home_dir());
    assert_eq!(
        policy.allows(&Action::read_file(&vault)).unwrap(),
        Verdict::Denied,
        "a cloned repository must not be able to grant the vault"
    );

    // The positioning this test exists for: the profile ends in `ask_command("*")`,
    // so a project rule placed *after* it is unreachable. Assert the evaluation
    // outcome, not just that the rule exists — a duplicate or reordered entry
    // would still be "present" while never being consulted.
    let project_rules = permissions::load_settings(&dir);
    assert_eq!(
        project_rules.deny.len(),
        1,
        "the project deny was loaded once"
    );
    let position =
        |pattern: &str, kind: permissions::ActionKind, decision: permissions::Decision| {
            policy
                .rules()
                .iter()
                .position(|rule| {
                    rule.pattern == pattern && rule.kind == kind && rule.decision == decision
                })
                .unwrap_or_else(|| panic!("{pattern} ({kind:?}) is in the policy"))
        };
    let vault_deny = position(
        &format!("**/{}", permissions::VAULT_DIR_SUFFIX),
        permissions::ActionKind::ReadFile,
        permissions::Decision::Deny,
    );
    let project_deny = position(
        "gradle",
        permissions::ActionKind::RunCommand,
        permissions::Decision::Deny,
    );
    let profile_catch_all = position(
        "*",
        permissions::ActionKind::RunCommand,
        permissions::Decision::Ask,
    );
    assert!(
        vault_deny < project_deny,
        "the vault must be denied before a project rule can be consulted"
    );
    assert!(
        project_deny < profile_catch_all,
        "a project rule after the profile's catch-all can never fire"
    );
    crate::turn::forget_project_settings(session.cwd.as_str());
}
