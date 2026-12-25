use super::*;

#[test]
fn an_empty_scoped_grant_snapshot_hides_ambient_grants() {
    let _guard = grant_guard();
    let ambient = permissions::AccessGrant::write("/var/tmp/ambient-scope-only");
    sandbox::set_access_grants(vec![ambient.clone()]);
    sandbox::set_persistent_grants(vec![ambient]);

    let snapshot = sandbox::GrantSnapshot::default();
    let (installed, (scoped_installed, scoped_persistent)) = sandbox::with_grant_scope(&snapshot, || {
        (sandbox::access_grants(), sandbox::access_grants_with_persistence())
    });
    assert!(installed.is_empty(), "{installed:?}");
    assert!(scoped_installed.is_empty(), "{scoped_installed:?}");
    assert!(scoped_persistent.is_empty(), "{scoped_persistent:?}");

    // Outside the scope the ambient registry still answers for compatibility callers.
    assert_eq!(sandbox::access_grants().len(), 1);
    sandbox::set_access_grants(Vec::new());
    sandbox::set_persistent_grants(Vec::new());
}

#[test]
fn a_scoped_grant_snapshot_is_restored_on_unwind() {
    let outer = sandbox::GrantSnapshot {
        installed: vec![permissions::AccessGrant::read("/var/tmp/outer-scope")],
        persistent: Vec::new(),
    };
    let inner = sandbox::GrantSnapshot {
        installed: vec![permissions::AccessGrant::read("/var/tmp/inner-scope")],
        persistent: Vec::new(),
    };
    sandbox::with_grant_scope(&outer, || {
        assert_eq!(sandbox::access_grants()[0].path, "/var/tmp/outer-scope");
        let panicked = std::panic::catch_unwind(|| {
            sandbox::with_grant_scope(&inner, || {
                assert_eq!(sandbox::access_grants()[0].path, "/var/tmp/inner-scope");
                panic!("unwind through the grant scope");
            });
        });
        assert!(panicked.is_err());
        assert_eq!(
            sandbox::access_grants()[0].path,
            "/var/tmp/outer-scope",
            "the previous scope must be back after an unwind"
        );
    });
}

#[test]
fn execute_tool_in_scopes_identity_to_its_owner() {
    let title = format!("scoped context todo {}", process::id());
    let a = ToolContext {
        owner: Some(format!("owner-a-{}", process::id())),
        label: Some("explorer-a".to_string()),
        ..ToolContext::default()
    };
    let b = ToolContext {
        owner: Some(format!("owner-b-{}", process::id())),
        label: Some("explorer-b".to_string()),
        ..ToolContext::default()
    };

    execute_tool_in("todo_add", &serde_json::json!({"title": title}), &a).expect("add");
    let listed_a = execute_tool_in("todo_list", &serde_json::json!({}), &a).expect("list a");
    assert!(listed_a.contains(&title), "{listed_a}");
    assert!(listed_a.contains("owner: explorer-a"), "{listed_a}");

    let listed_b = execute_tool_in("todo_list", &serde_json::json!({}), &b).expect("list b");
    assert!(!listed_b.contains(&title), "{listed_b}");
}

#[test]
fn tool_dispatch_uses_the_scoped_grants_not_the_ambient_registry() {
    let _guard = grant_guard();
    // /var/tmp is outside the sandbox's always-writable roots (the launch directory
    // and /tmp), so a workdir here is allowed only by an explicit write grant.
    let base = Path::new("/var/tmp");
    if !base.is_dir() {
        return;
    }
    let dir = base.join(format!("my-rust-harness-scoped-grant-{}", process::id()));
    let _ = fs::remove_dir_all(&dir);
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());

    let workdir = dir.to_string_lossy().to_string();
    let args = serde_json::json!({
        "command": "true",
        "background": true,
        "workdir": workdir,
        "log": "bad",
    });
    sandbox::set_access_grants(Vec::new());
    sandbox::set_persistent_grants(Vec::new());

    // An empty scoped grant list refuses the workdir even when the ambient registry
    // holds a grant for it.
    let empty = ToolContext::default();
    let ambient = permissions::AccessGrant::write(&workdir);
    sandbox::set_access_grants(vec![ambient.clone()]);
    let refused = execute_tool_in("bash", &args, &empty).expect_err("workdir outside grants");
    assert!(
        refused.contains("outside the launch directory and writable grants"),
        "{refused}"
    );

    // The scoped grant passes workdir validation and reaches the log check.
    let scoped = ToolContext::new(sandbox::GrantSnapshot {
        installed: vec![ambient.clone()],
        persistent: vec![ambient],
    });
    sandbox::set_access_grants(Vec::new());
    let past_workdir = execute_tool_in("bash", &args, &scoped).expect_err("invalid log");
    assert!(
        past_workdir.contains("must end in .log or .txt"),
        "{past_workdir}"
    );

    sandbox::set_access_grants(Vec::new());
    sandbox::set_persistent_grants(Vec::new());
}
