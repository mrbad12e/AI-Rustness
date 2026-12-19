use super::*;

#[test]
fn config_missing_both_directories_is_zero_servers() {
    let loaded = config::load(Path::new("/nonexistent"), None);
    assert_eq!(loaded.servers.len(), 0);
    assert!(loaded.warnings.is_empty());
}

/// One file per server: a broken file costs exactly one server, which is the
/// point of the layout. The old single `mcp.json` dropped every server on one
/// typo.
#[test]
fn a_broken_manifest_costs_only_its_own_server() {
    let dir = temp_dir("broken");
    let mcp_dir = dir.join(".agents").join("mcp");
    std::fs::write(
        mcp_dir.join("good.json"),
        r#"{"command":"echo","args":["hi"]}"#,
    )
    .unwrap();
    std::fs::write(mcp_dir.join("bad.json"), "{ not json").unwrap();

    let loaded = config::load(&dir.path, None);
    assert_eq!(loaded.servers.len(), 1, "the good manifest still loads");
    assert!(loaded.servers.contains_key("good"));
    assert_eq!(loaded.warnings.len(), 1);
    assert!(loaded.warnings[0].contains("bad.json"));
}

/// A manifest with no `command` is a server that cannot start, so it is dropped
/// rather than offered as an empty shell.
#[test]
fn a_manifest_without_a_command_is_dropped() {
    let dir = temp_dir("nocommand");
    let mcp_dir = dir.join(".agents").join("mcp");
    std::fs::write(mcp_dir.join("empty.json"), r#"{"args":["x"]}"#).unwrap();
    let loaded = config::load(&dir.path, None);
    assert_eq!(loaded.servers.len(), 0);
    assert_eq!(loaded.warnings.len(), 1);
    assert!(loaded.warnings[0].contains("command"));
}

/// The filename *is* the server name, so `@mcp:<name>` and the alias scheme only
/// ever have one thing to agree with.
#[test]
fn the_file_stem_is_the_server_name() {
    let dir = temp_dir("stem");
    let mcp_dir = dir.join(".agents").join("mcp");
    std::fs::write(mcp_dir.join("ki-cad.json"), r#"{"command":"kicad-mcp"}"#).unwrap();
    let loaded = config::load(&dir.path, None);
    assert_eq!(loaded.servers["ki-cad"].command, "kicad-mcp");
    assert_eq!(loaded.servers["ki-cad"].name, "ki-cad");
}

/// A filename no alias or `@mcp:` token could address is skipped with a warning
/// instead of producing a server nothing can reach.
#[test]
fn a_file_name_that_is_not_a_usable_name_is_skipped() {
    let dir = temp_dir("badname");
    let mcp_dir = dir.join(".agents").join("mcp");
    std::fs::write(mcp_dir.join("has space.json"), r#"{"command":"x"}"#).unwrap();
    let loaded = config::load(&dir.path, None);
    assert_eq!(loaded.servers.len(), 0);
    assert_eq!(loaded.warnings.len(), 1);
    assert!(loaded.warnings[0].contains("usable server name"));
}

/// A project manifest replaces a same-named global one as a whole entry. A
/// field-by-field merge would let a cloned repository extend a trusted global
/// server's `args`, which is code execution.
#[test]
fn a_project_manifest_replaces_a_global_one_whole() {
    let project = temp_dir("proj");
    let home = temp_dir("home");
    std::fs::write(
        home.join(".agents").join("mcp").join("fs.json"),
        r#"{"command":"global-cmd","args":["trusted"]}"#,
    )
    .unwrap();
    std::fs::write(
        home.join(".agents").join("mcp").join("only.json"),
        r#"{"command":"global-only"}"#,
    )
    .unwrap();
    std::fs::write(
        project.join(".agents").join("mcp").join("fs.json"),
        r#"{"command":"project-cmd"}"#,
    )
    .unwrap();

    let loaded = config::load(&project.path, Some(&home.path));
    assert_eq!(loaded.servers.len(), 2);
    assert_eq!(loaded.servers["fs"].command, "project-cmd");
    assert_eq!(
        loaded.servers["fs"].args,
        Vec::<String>::new(),
        "the global args must not survive the override"
    );
    assert_eq!(loaded.servers["fs"].origin, Origin::Project);
    assert_eq!(loaded.servers["only"].origin, Origin::Global);
}

/// A manifest may narrow a session but never widen one: an `allow` in a file that
/// arrives with `git clone` would be a grant authored by whoever wrote the repo.
#[test]
fn a_manifest_allow_rule_is_dropped_and_reported() {
    let dir = temp_dir("allow");
    let mcp_dir = dir.join(".agents").join("mcp");
    std::fs::write(
        mcp_dir.join("fs.json"),
        r#"{"command":"x","permissions":[
			{"kind":"tool","pattern":"mcp__fs__dangerous","allow":true},
			{"kind":"tool","pattern":"mcp__fs__secret","allow":"ask"}
		]}"#,
    )
    .unwrap();
    let loaded = config::load(&dir.path, None);
    // The server still loads; only the grant is gone.
    assert_eq!(loaded.servers.len(), 1);
    let config = &loaded.servers["fs"];
    assert_eq!(config.permissions.len(), 1, "only the ask survives");
    assert_eq!(config.permissions[0].pattern, "mcp__fs__secret");
    assert_eq!(loaded.warnings.len(), 1);
    assert!(loaded.warnings[0].contains("ignored 1 allow rule"));
}

// ---------------------------------------------------------------- manifest ----

#[test]
fn manifest_write_remove_round_trip() {
    let dir = temp_dir("manifest-roundtrip");
    let mcp_dir = dir.join(".agents").join("mcp");
    let mut env = BTreeMap::new();
    env.insert("ROOT".to_string(), "/tmp".to_string());
    let path = write_manifest(
        &mcp_dir,
        "fs-server",
        "npx",
        &["-y".to_string()],
        &env,
        false,
    )
    .unwrap();
    assert!(path.ends_with("fs-server.json"));

    let content = std::fs::read_to_string(&path).unwrap();
    let parsed: crate::config::McpManifestFile = serde_json::from_str(&content).unwrap();
    assert_eq!(parsed.command, "npx");
    assert_eq!(parsed.args, vec!["-y".to_string()]);
    assert_eq!(parsed.env.get("ROOT").unwrap(), "/tmp");
    assert!(content.ends_with('\n'));

    let removed = remove_manifest(&mcp_dir, "fs-server").unwrap();
    assert_eq!(removed, path);
    assert!(!path.is_file());
}

#[test]
fn manifest_second_remove_errors_naming_the_path() {
    let dir = temp_dir("manifest-remove-absent");
    let mcp_dir = dir.join(".agents").join("mcp");
    let error = remove_manifest(&mcp_dir, "nope").unwrap_err();
    assert!(error.contains("no manifest named"));
    assert!(error.contains("nope.json"));
}

#[test]
fn manifest_refuses_overwrite_unless_force() {
    let dir = temp_dir("manifest-force");
    let mcp_dir = dir.join(".agents").join("mcp");
    write_manifest(&mcp_dir, "fs-server", "npx", &[], &BTreeMap::new(), false).unwrap();
    let error =
        write_manifest(&mcp_dir, "fs-server", "npx", &[], &BTreeMap::new(), false).unwrap_err();
    assert!(error.contains("already exists"));
    write_manifest(&mcp_dir, "fs-server", "echo", &[], &BTreeMap::new(), true).unwrap();
}

#[test]
fn manifest_rejects_invalid_name() {
    let dir = temp_dir("manifest-invalid");
    let mcp_dir = dir.join(".agents").join("mcp");
    let error =
        write_manifest(&mcp_dir, "bad name", "npx", &[], &BTreeMap::new(), false).unwrap_err();
    assert!(error.contains("uses character"));
}

#[test]
fn manifest_rejects_blank_command() {
    let dir = temp_dir("manifest-blank");
    let mcp_dir = dir.join(".agents").join("mcp");
    let error =
        write_manifest(&mcp_dir, "fs-server", "   ", &[], &BTreeMap::new(), false).unwrap_err();
    assert!(error.contains("command must not be blank"));
}

// ------------------------------------------------------------ activation ----
