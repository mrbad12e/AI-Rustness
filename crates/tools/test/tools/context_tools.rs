use super::*;

#[test]
fn an_empty_scoped_grant_snapshot_hides_ambient_grants() {
    let _guard = grant_guard();
    let ambient = permissions::AccessGrant::write("/var/tmp/ambient-scope-only");
    sandbox::set_access_grants(vec![ambient.clone()]);
    sandbox::set_persistent_grants(vec![ambient]);

    let snapshot = sandbox::GrantSnapshot::default();
    let (installed, (scoped_installed, scoped_persistent)) =
        sandbox::with_grant_scope(&snapshot, || {
            (
                sandbox::access_grants(),
                sandbox::access_grants_with_persistence(),
            )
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
fn concurrent_scopes_build_commands_with_disjoint_grants_and_keep_ambient_out() {
    use permissions::AccessGrant;
    use std::sync::{Arc, Barrier};

    let _guard = grant_guard();
    if !sandbox_available() {
        return;
    }
    let base = Path::new("/var/tmp");
    if !base.is_dir() {
        return;
    }
    let tag = format!(
        "my-rust-harness-scope-{}-{}",
        process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let own_a = base.join(format!("{tag}-a"));
    let own_b = base.join(format!("{tag}-b"));
    let ambient = base.join(format!("{tag}-ambient"));
    for dir in [&own_a, &own_b, &ambient] {
        fs::create_dir_all(dir).expect("create grant dir");
    }
    struct Cleanup(Vec<PathBuf>);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            for dir in &self.0 {
                let _ = fs::remove_dir_all(dir);
            }
        }
    }
    let _cleanup = Cleanup(vec![own_a.clone(), own_b.clone(), ambient.clone()]);

    // The ambient compatibility registry holds a third directory; neither scoped
    // command may use it, and neither may use the other thread's grant.
    let ambient_str = ambient.to_string_lossy().to_string();
    sandbox::set_access_grants(vec![AccessGrant::write(&ambient_str)]);
    sandbox::set_persistent_grants(vec![AccessGrant::write(&ambient_str)]);

    let barrier = Arc::new(Barrier::new(2));
    let run_thread = |own: PathBuf, other: PathBuf, ambient: PathBuf, barrier: Arc<Barrier>| {
        std::thread::spawn(move || {
            let own_str = own.to_string_lossy().to_string();
            let other_str = other.to_string_lossy().to_string();
            let ambient_str = ambient.to_string_lossy().to_string();
            let snapshot = sandbox::GrantSnapshot {
                installed: vec![AccessGrant::write(&own_str)],
                persistent: vec![AccessGrant::write(&own_str)],
            };
            sandbox::with_grant_scope(&snapshot, || {
                let current = sandbox::current_grants();
                assert_eq!(current.installed.len(), 1, "{current:?}");
                assert_eq!(current.installed[0].path, own_str, "{current:?}");
                assert_eq!(current.persistent.len(), 1, "{current:?}");
                assert_eq!(current.persistent[0].path, own_str, "{current:?}");
                barrier.wait();
                let script = format!(
                    "touch {own_str}/ok; touch {other_str}/cross; touch {ambient_str}/ambient"
                );
                let mut command = sandbox::SandboxedCommand::new_with_grants(
                    "bash",
                    &["-c", &script],
                    sandbox::ResourceLimits::from_env(),
                    current.installed,
                )
                .expect("build sandboxed command from scoped grants");
                // Both commands exist before either runs: their construction and
                // stored grant lists overlapped in time.
                barrier.wait();
                let output = command.run_output().expect("sandboxed command should run");
                output.status
            })
        })
    };
    let first = run_thread(
        own_a.clone(),
        own_b.clone(),
        ambient.clone(),
        Arc::clone(&barrier),
    );
    let second = run_thread(
        own_b.clone(),
        own_a.clone(),
        ambient.clone(),
        Arc::clone(&barrier),
    );
    let _ = first.join().expect("thread a");
    let _ = second.join().expect("thread b");

    assert!(
        own_a.join("ok").exists(),
        "thread a could not write its own grant"
    );
    assert!(
        own_b.join("ok").exists(),
        "thread b could not write its own grant"
    );
    assert!(
        !own_a.join("cross").exists(),
        "thread b wrote into thread a's grant"
    );
    assert!(
        !own_b.join("cross").exists(),
        "thread a wrote into thread b's grant"
    );
    assert!(
        !ambient.join("ambient").exists(),
        "a scoped command used ambient grants"
    );

    sandbox::set_access_grants(Vec::new());
    sandbox::set_persistent_grants(Vec::new());
}

#[test]
fn concurrent_scoped_identities_do_not_cross_todo_ownership() {
    use std::sync::{Arc, Barrier};

    let tag = format!(
        "owner-{}-{}",
        process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let owner_a = format!("{tag}-a");
    let owner_b = format!("{tag}-b");
    let title_a = format!("scoped todo {tag} a");
    let title_b = format!("scoped todo {tag} b");
    let barrier = Arc::new(Barrier::new(2));
    let add = |owner: String, label: &'static str, title: String, barrier: Arc<Barrier>| {
        std::thread::spawn(move || {
            let ctx = ToolContext {
                owner: Some(owner),
                label: Some(label.to_string()),
                ..ToolContext::default()
            };
            barrier.wait();
            execute_tool_in("todo_add", &serde_json::json!({"title": title}), &ctx)
                .expect("add scoped todo");
            let listed = execute_tool_in("todo_list", &serde_json::json!({}), &ctx)
                .expect("list scoped todo");
            (listed, ctx)
        })
    };
    let first = add(owner_a.clone(), "a", title_a.clone(), Arc::clone(&barrier));
    let second = add(owner_b.clone(), "b", title_b.clone(), Arc::clone(&barrier));
    let (listed_a, ctx_a) = first.join().expect("thread a");
    let (listed_b, ctx_b) = second.join().expect("thread b");
    assert!(listed_a.contains(&title_a), "{listed_a}");
    assert!(!listed_a.contains(&title_b), "{listed_a}");
    assert!(listed_b.contains(&title_b), "{listed_b}");
    assert!(!listed_b.contains(&title_a), "{listed_b}");
    let _ = execute_tool_in("todo_clear", &serde_json::json!({}), &ctx_a);
    let _ = execute_tool_in("todo_clear", &serde_json::json!({}), &ctx_b);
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
        "workdir": workdir,
    });
    sandbox::set_access_grants(Vec::new());
    sandbox::set_persistent_grants(Vec::new());

    // An empty scoped grant list refuses the workdir even when the ambient registry
    // holds a grant for it.
    let empty = ToolContext::default();
    let ambient = permissions::AccessGrant::write(&workdir);
    sandbox::set_access_grants(vec![ambient.clone()]);
    let refused = execute_tool_in("bash", &args, &empty).expect("foreground report");
    assert!(
        refused.contains("outside the launch directory and writable grants"),
        "{refused}"
    );

    // The scoped grant passes workdir validation.
    let scoped = ToolContext::new(sandbox::GrantSnapshot {
        installed: vec![ambient.clone()],
        persistent: vec![ambient],
    });
    sandbox::set_access_grants(Vec::new());
    let past_workdir = execute_tool_in("bash", &args, &scoped).expect("scoped workdir");
    assert!(
        !past_workdir.contains("outside the launch directory"),
        "{past_workdir}"
    );

    sandbox::set_access_grants(Vec::new());
    sandbox::set_persistent_grants(Vec::new());
}
