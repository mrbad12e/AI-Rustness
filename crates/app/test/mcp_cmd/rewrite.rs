use super::*;

/// Re-installing a server must not erase the deny rules its manifest declared.
/// `write_manifest` used to put a hardcoded empty list here, so every `/mcp add`
/// silently widened a narrowed server.
#[test]
fn rewriting_a_manifest_keeps_the_narrowings_already_on_disk() {
    let dir = temp_dir("narrowings");
    let mcp_dir = dir.path.join(".agents").join("mcp");
    std::fs::create_dir_all(&mcp_dir).unwrap();
    let path = mcp_dir.join("fs.json");
    std::fs::write(
        &path,
        r#"{"command":"npx","args":[],"env":{},"permissions":[
			{"kind":"Tool","pattern":"mcp__fs__rm","allow":false}
		]}"#,
    )
    .unwrap();

    // `force = true` is what the install path always passes.
    mcp::write_manifest(
        &mcp_dir,
        "fs",
        "python3",
        &[],
        &std::collections::BTreeMap::new(),
        true,
    )
    .expect("force rewrite");

    let loaded = mcp::load(&dir.path, None);
    let config = &loaded.servers["fs"];
    assert_eq!(config.command, "python3", "the new command must be written");
    assert_eq!(
        config.permissions.len(),
        1,
        "the deny rule must survive a re-install: {:?}",
        config.permissions
    );
    assert_eq!(config.permissions[0].pattern, "mcp__fs__rm");
    assert!(!config.permissions[0].is_allow());
}

#[test]
fn remove_reports_which_tree_it_deleted_from() {
    let dir = temp_dir("remove");
    let mcp_dir = dir.path.join(".agents").join("mcp");
    std::fs::create_dir_all(&mcp_dir).unwrap();
    std::fs::write(
        mcp_dir.join("fm.json"),
        r#"{"command":"python3","args":[]}"#,
    )
    .unwrap();

    let out = mcp_remove_in(&dir.path, None, "fm").unwrap();
    assert!(out.contains("project"), "{out}");
    assert!(!mcp_dir.join("fm.json").is_file());

    let error = mcp_remove_in(&dir.path, None, "fm").unwrap_err();
    assert!(error.contains("no manifest named 'fm'"), "{error}");
}

// -------------------------------------------------------------- helpers ----
