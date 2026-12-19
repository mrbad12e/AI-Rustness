use super::*;

/// The whole `/mcp add` path, minus the network: an installable server whose
/// manifest is written, health-checked against a real child process, and then
/// visible to `mcp_list_in` with the command line the registry implied.
#[test]
fn install_writes_a_manifest_the_loader_can_read() {
    let dir = temp_dir("install");
    let mcp_dir = dir.path.join(".agents").join("mcp");
    let script = write_script(&dir, FAKE_SERVER);

    // A python3 package with no required env vars, so no prompt is needed.
    let mut pkg = stdio_package(vec![]);
    pkg.registry_type = "pypi".to_string();
    pkg.runtime_hint = Some("python3".to_string());
    pkg.identifier = script.display().to_string();
    pkg.version = None;
    let server = server(vec![pkg], vec![]);

    let report = install(&mcp_dir, &server, "mcp-filesystem").expect("install should succeed");
    assert!(report.contains("2 tool(s)"), "{report}");
    assert!(
        report.contains("restart"),
        "must say a restart is needed: {report}"
    );

    // The name came from the registry name, and the loader reads it back.
    let loaded = mcp::load(&dir.path, None);
    assert_eq!(loaded.servers.len(), 1, "warnings: {:?}", loaded.warnings);
    let config = &loaded.servers["mcp-filesystem"];
    assert_eq!(config.command, "python3");
    assert_eq!(config.args[0], script.display().to_string());

    // And `/mcp list` sees it in the project tree.
    let listing = mcp_list_in(&dir.path, None).unwrap();
    assert!(listing.contains("mcp-filesystem"), "{listing}");
    assert!(listing.contains("project"), "{listing}");
}

/// A server that cannot start must leave NO manifest behind: the rollback is
/// the whole reason the health check is not merely advisory.
#[test]
fn failed_health_check_deletes_the_manifest() {
    let dir = temp_dir("rollback");
    let mcp_dir = dir.path.join(".agents").join("mcp");

    let mut pkg = stdio_package(vec![]);
    pkg.registry_type = "pypi".to_string();
    pkg.runtime_hint = Some("true".to_string()); // exits immediately
    pkg.identifier = "does-not-matter".to_string();
    pkg.version = None;
    let server = server(vec![pkg], vec![]);

    let error = install(&mcp_dir, &server, "mcp-filesystem").unwrap_err();
    assert!(error.contains("health check failed"), "{error}");
    assert!(error.contains("deleted"), "{error}");
    assert!(
        !mcp_dir.join("mcp-filesystem.json").is_file(),
        "the manifest must be rolled back"
    );
    assert_eq!(mcp::load(&dir.path, None).servers.len(), 0);
}
