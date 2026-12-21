use super::*;

#[test]
fn class_b_refusal_errors_and_writes_nothing() {
    let dir = temp_dir("class-b");
    let mcp_dir = dir.path.join(".agents").join("mcp");
    std::fs::create_dir_all(&mcp_dir).unwrap();

    let server = server(
        vec![stdio_package(vec![env_var(
            "OAUTH_CLIENT_ID",
            true,
            true,
            "string",
        )])],
        vec![],
    );
    assert!(matches!(mcp::classify(&server), Class::RefusedOAuth { .. }));

    let error = run_add(&mcp_dir, &server).unwrap_err();
    assert!(error.contains("refused"), "{error}");
    assert!(error.contains("OAUTH_CLIENT_ID"), "{error}");
    assert!(
        std::fs::read_dir(&mcp_dir).unwrap().next().is_none(),
        "nothing written"
    );
}

#[test]
fn class_c_refusal_errors_and_writes_nothing() {
    let dir = temp_dir("class-c");
    let mcp_dir = dir.path.join(".agents").join("mcp");
    std::fs::create_dir_all(&mcp_dir).unwrap();

    let server = server(
        vec![],
        vec![Remote {
            r#type: "streamable-http".to_string(),
            url: "https://example.com/mcp".to_string(),
            headers: vec![],
        }],
    );
    assert_eq!(mcp::classify(&server), Class::RefusedRemoteOnly);

    let error = run_add(&mcp_dir, &server).unwrap_err();
    assert!(error.contains("refused"), "{error}");
    assert!(error.contains("streamable-http"), "{error}");
    assert!(
        std::fs::read_dir(&mcp_dir).unwrap().next().is_none(),
        "nothing written"
    );
}

// ---------------------------------------------------------- add flow ----

/// The TUI drives `/mcp add` through these steps instead of stdin: only a
/// required variable with no declared default is asked for, and a default is
/// filled in silently (the REPL does the same in its prompt loop).
#[test]
fn add_flow_asks_only_for_required_vars_without_defaults() {
    let dir = temp_dir("flow-env");
    let mut defaulted = env_var("WITH_DEFAULT", true, false, "string");
    defaulted.default = Some("preset".to_string());
    let mut pkg = stdio_package(vec![env_var("NEEDED", true, true, "string")]);
    pkg.runtime_hint = Some("npx".to_string());
    pkg.environment_variables.push(defaulted);
    pkg.environment_variables
        .push(env_var("OPTIONAL", false, false, "string"));
    let server = server(vec![pkg], vec![]);

    let mut flow =
        AddFlow::with_server(dir.path.join(".agents/mcp"), InstallScope::Project, server).unwrap();
    match flow.step() {
        AddStep::Env { name, secret, .. } => {
            assert_eq!(name, "NEEDED");
            assert!(secret);
        }
        AddStep::Confirm { .. } => panic!("the required variable must be asked for first"),
    }

    flow.answer("hello").unwrap();
    let screen = match flow.step() {
        AddStep::Confirm { screen } => screen,
        AddStep::Env { name, .. } => panic!("unexpected extra question: {name}"),
    };
    assert!(
        screen.contains("NEEDED = ••••"),
        "secret must be masked: {screen}"
    );
    assert!(screen.contains("WITH_DEFAULT = preset"), "{screen}");
    assert!(!screen.contains("OPTIONAL"), "{screen}");
    assert!(screen.contains("Proceed? (y/N)"), "{screen}");
    assert_eq!(
        flow.answer("again").unwrap_err(),
        "mcp add: no environment variable is being asked for"
    );
}

#[test]
fn add_flow_keeps_the_question_on_an_invalid_value() {
    let dir = temp_dir("flow-invalid");
    let mut pkg = stdio_package(vec![env_var("NEEDED", true, false, "string")]);
    pkg.runtime_hint = Some("npx".to_string());
    let server = server(vec![pkg], vec![]);
    let mut flow =
        AddFlow::with_server(dir.path.join(".agents/mcp"), InstallScope::Project, server).unwrap();

    let error = flow.answer("   ").unwrap_err();
    assert!(error.contains("NEEDED"), "{error}");
    assert!(
        matches!(flow.step(), AddStep::Env { .. }),
        "a blank answer must not advance the flow"
    );
}

/// The refusal is the whole point of sharing this code with the REPL: an OAuth
/// server must be rejected before any question is asked.
#[test]
fn add_flow_refuses_an_oauth_server_before_asking_anything() {
    let dir = temp_dir("flow-refuse");
    let server = server(
        vec![stdio_package(vec![env_var(
            "OAUTH_CLIENT_ID",
            true,
            true,
            "string",
        )])],
        vec![],
    );
    let error = AddFlow::with_server(dir.path.join(".agents/mcp"), InstallScope::Project, server)
        .err()
        .expect("an OAuth server must be refused");
    assert!(error.contains("refused"), "{error}");
}

/// The flow's last step is the REPL's install path, so a yes writes and
/// health-checks the manifest, and a failed check still rolls it back.
#[test]
fn add_flow_installs_after_confirmation() {
    let dir = temp_dir("flow-install");
    let mcp_dir = dir.path.join(".agents").join("mcp");
    let script = write_script(&dir, FAKE_SERVER);

    let mut pkg = stdio_package(vec![]);
    pkg.registry_type = "pypi".to_string();
    pkg.runtime_hint = Some("python3".to_string());
    pkg.identifier = script.display().to_string();
    pkg.version = None;
    let server = server(vec![pkg], vec![]);

    let flow = AddFlow::with_server(mcp_dir.clone(), InstallScope::Project, server).unwrap();
    assert!(matches!(flow.step(), AddStep::Confirm { .. }));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let report = runtime.block_on(flow.install()).expect("install");
    assert!(report.contains("2 tool(s)"), "{report}");
    assert!(mcp_dir.join("mcp-filesystem.json").is_file());
}

// ------------------------------------------------------- install / list ----
