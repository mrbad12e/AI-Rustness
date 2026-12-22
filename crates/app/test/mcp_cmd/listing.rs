use super::*;

/// A global install writes into `$HOME/.agents/mcp`, not the project tree, and
/// the manifest is stamped `global` so `mcp list` and the `@mcp:` palette label
/// it honestly.
#[test]
fn global_install_writes_the_home_tree_and_is_labelled_global() {
    let dir = temp_dir("global-install");
    let home = temp_dir("global-home");
    let project = dir.path.join("project");
    std::fs::create_dir_all(&project).unwrap();

    let script = write_script(&dir, FAKE_SERVER);
    let mut pkg = stdio_package(vec![]);
    pkg.registry_type = "pypi".to_string();
    pkg.runtime_hint = Some("python3".to_string());
    pkg.identifier = script.display().to_string();
    pkg.version = None;
    let server = server(vec![pkg], vec![]);

    let global_dir = InstallScope::Global
        .dir(&project, Some(&home.path))
        .expect("global dir");
    assert_eq!(global_dir, home.path.join(".agents").join("mcp"));

    let report = install_scoped(&global_dir, InstallScope::Global, &server, "mcp-filesystem")
        .expect("global install should succeed");
    assert!(report.contains("global"), "must name the tree: {report}");
    assert!(
        global_dir.join("mcp-filesystem.json").is_file(),
        "the manifest belongs in $HOME, not the project"
    );
    assert!(
        !project.join(".agents").join("mcp").exists(),
        "a global install must not touch the project tree"
    );

    // The loader sees it from a *different* project directory, as `global`.
    let loaded = mcp::load(&project, Some(&home.path));
    assert_eq!(loaded.servers.len(), 1, "warnings: {:?}", loaded.warnings);
    assert_eq!(loaded.servers["mcp-filesystem"].origin, mcp::Origin::Global);

    let listing = mcp_list_in(&project, Some(&home.path)).unwrap();
    assert!(listing.contains("global"), "{listing}");
}

/// The tree line on the confirmation screen is derived from the scope. It used
/// to be a hardcoded "project", which would have kept saying "project" for an
/// install into `$HOME` — the one line whose job is to say where code execution
/// is about to be planted.
#[test]
fn confirmation_screen_names_the_tree_it_will_write_into() {
    let dir = temp_dir("confirm-scope");
    let mcp_dir = dir.path.join(".agents").join("mcp");
    let server = server(vec![stdio_package(vec![])], vec![]);
    let env = std::collections::BTreeMap::new();

    let project_text = crate::mcp_cmd::confirmation_screen(
        &mcp_dir,
        InstallScope::Project,
        &server,
        "fs",
        "npx",
        &[],
        &env,
    );
    assert!(
        project_text.contains("Target tree: project"),
        "{project_text}"
    );

    let global_text = crate::mcp_cmd::confirmation_screen(
        &mcp_dir,
        InstallScope::Global,
        &server,
        "fs",
        "npx",
        &[],
        &env,
    );
    assert!(
        global_text.contains("Target tree: global") && global_text.contains("~/.agents/mcp"),
        "{global_text}"
    );
    assert!(
        !global_text.contains("Target tree: project"),
        "the label must not contradict the scope: {global_text}"
    );
}

/// A global install cannot be planned without `$HOME`. Guessing would write a
/// project manifest while the caller believes it asked for a global one.
#[test]
fn global_install_without_home_is_an_error_not_a_silent_project_write() {
    let dir = temp_dir("global-nohome");
    let error = InstallScope::Global
        .dir(&dir.path, None)
        .expect_err("no HOME must not resolve a directory");
    assert!(error.contains("$HOME"), "{error}");
}
