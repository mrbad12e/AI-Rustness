use super::*;

#[test]
fn recall_tool_reports_when_nothing_is_indexed() {
    knowledge_db();
    let out = execute_tool("recall", &serde_json::json!({"query": "anything at all"}))
        .expect("recall should succeed");
    assert!(
        out.contains("No stored message matches") || out.contains("No messages are indexed"),
        "{}",
        out
    );
}

#[test]
fn note_tools_round_trip_through_the_database() {
    knowledge_db();
    let out = execute_tool(
        "note_add",
        &serde_json::json!({
            "body": "bwrap gives each bash call a private /tmp",
            "kind": "gotcha",
            "subject": "crates/tools/src/sandbox.rs"
        }),
    )
    .expect("note_add");
    assert!(out.contains("Recorded note"), "{}", out);
    assert!(out.contains("not injected"), "{}", out);

    let found = execute_tool(
        "note_search",
        &serde_json::json!({"query": "bwrap private"}),
    )
    .expect("note_search");
    assert!(found.contains("private /tmp"), "{}", found);
    assert!(found.contains("gotcha"), "{}", found);
}

#[test]
fn note_search_distinguishes_no_match_from_an_empty_store() {
    knowledge_db();
    let out = execute_tool(
        "note_search",
        &serde_json::json!({"query": "nonexistentterm"}),
    )
    .expect("note_search");
    assert!(out.contains("No note matches"), "{}", out);
    assert!(out.contains("notes stored"), "{}", out);
}

#[test]
fn memory_add_rejects_a_duplicate_and_names_the_scope() {
    knowledge_db();
    let body = "the workspace builds without warnings";
    execute_tool(
        "memory_add",
        &serde_json::json!({"body": body, "kind": "fact"}),
    )
    .expect("first memory_add");

    let error = execute_tool("memory_add", &serde_json::json!({"body": body}))
        .expect_err("a duplicate must be refused, not silently inserted");
    assert!(error.contains("identical"), "{}", error);
}

#[test]
fn memory_add_reports_the_shared_short_handle() {
    // `/memory` and the tool must print the same handle, or a user cannot act on
    // the id the tool just gave them.
    let project = memory_project_dir();
    let body = "memory_add prints the handle /memory lists";
    let out = execute_tool(
        "memory_add",
        &serde_json::json!({"body": body, "scope": "project"}),
    )
    .expect("memory_add");
    // Memory is a file now, so the result is checked against the file on disk
    // rather than against a database row.
    let memory = store::MemoryStore::new(project.to_string_lossy().to_string())
        .all()
        .into_iter()
        .find(|memory| memory.body == body)
        .expect("the memory_add body is written");
    let handle = store::short_id(&memory.id);
    assert!(out.contains(&handle), "{out} does not name {handle}");
    // The result names the file the user can open, which is the whole point of
    // moving memory out of the database.
    assert!(
        out.contains(&memory.path),
        "{out} does not name {}",
        memory.path
    );
}

#[test]
fn project_scoped_memory_records_the_launch_directory() {
    let project = memory_project_dir();
    let out = execute_tool(
        "memory_add",
        &serde_json::json!({"body": "this project uses tabs in store", "scope": "project"}),
    )
    .expect("memory_add project");
    assert!(out.contains("project memory"), "{}", out);
    // The directory is the one the tools were pointed at, so the path is under it.
    assert!(
        out.contains(&project.to_string_lossy().to_string()),
        "{} does not mention {}",
        out,
        project.display()
    );
}

#[test]
fn memory_search_finds_what_was_added() {
    knowledge_db();
    execute_tool(
        "memory_add",
        &serde_json::json!({"body": "str_replace needs an exact single match"}),
    )
    .expect("memory_add");
    let out = execute_tool(
        "memory_search",
        &serde_json::json!({"query": "str_replace exact"}),
    )
    .expect("memory_search");
    assert!(out.contains("str_replace needs an exact"), "{}", out);
}

#[test]
fn knowledge_tools_registered_with_descriptions_the_model_can_use() {
    for name in [
        "recall",
        "note_add",
        "note_search",
        "memory_add",
        "memory_search",
    ] {
        let spec = tools()
            .iter()
            .find(|spec| spec.name == name)
            .unwrap_or_else(|| panic!("{name} spec missing"));
        assert!(
            spec.description.len() > 60,
            "{name} needs a real description"
        );
    }
    // The cost distinction has to be in the text or the model will default to the
    // strongest option.
    let memory = tools().iter().find(|s| s.name == "memory_add").unwrap();
    assert!(
        memory.description.contains("costs context"),
        "{}",
        memory.description
    );
    let note = tools().iter().find(|s| s.name == "note_add").unwrap();
    assert!(
        note.description.contains("NOT shown"),
        "{}",
        note.description
    );
}

#[test]
fn notes_are_scoped_to_a_delegation_run() {
    knowledge_db();
    let query = "runbusuniquequeryterm";

    // A note written inside a run is tagged with that run.
    let added = with_note_scope(Some("run-alpha"), || {
        execute_tool(
            "note_add",
            &serde_json::json!({
                "body": "runbusuniquequeryterm recorded by the explorer",
                "kind": "fact"
            }),
        )
    })
    .expect("note_add in scope");
    assert!(added.contains("delegation run"), "{added}");

    // The same run can find it.
    let same = with_note_scope(Some("run-alpha"), || {
        execute_tool(
            "note_search",
            &serde_json::json!({"query": query, "scope": "run"}),
        )
    })
    .expect("scoped search");
    assert!(same.contains("recorded by the explorer"), "{same}");

    // A different run cannot: it is another delegation's scratch.
    let other = with_note_scope(Some("run-beta"), || {
        execute_tool(
            "note_search",
            &serde_json::json!({"query": query, "scope": "run"}),
        )
    })
    .expect("other run search");
    assert!(!other.contains("recorded by the explorer"), "{other}");

    // An untagged note is shared, so a run search still finds it.
    execute_tool(
        "note_add",
        &serde_json::json!({"body": "runbusuniquequeryterm recorded untagged"}),
    )
    .expect("untagged note_add");
    let untagged = with_note_scope(Some("run-beta"), || {
        execute_tool(
            "note_search",
            &serde_json::json!({"query": query, "scope": "run"}),
        )
    })
    .expect("untagged search");
    assert!(untagged.contains("recorded untagged"), "{untagged}");

    // The default scope is still global.
    let all =
        execute_tool("note_search", &serde_json::json!({"query": query})).expect("global search");
    assert!(all.contains("recorded by the explorer"), "{all}");
}

#[test]
fn note_search_scope_rejects_an_unknown_value() {
    knowledge_db();
    let error = execute_tool(
        "note_search",
        &serde_json::json!({"query": "x", "scope": "workspace"}),
    )
    .expect_err("unknown scope");
    assert!(error.contains("must be 'all' or 'run'"), "{error}");
}

#[test]
fn a_scope_narrows_a_subagents_tools_and_keeps_the_shared_ones() {
    let available: Vec<&str> = tools().iter().map(|spec| spec.name.as_ref()).collect();

    // A repo child gets the local tools and no network.
    let repo = subagent_tools_scoped(&available, SubagentScope::Repo);
    assert!(repo.contains(&"read_file"));
    assert!(repo.contains(&"bash"));
    assert!(!repo.contains(&"web_fetch"));
    assert!(!repo.contains(&"web_search"));
    // Knowledge and TODO tools survive every lane: they are the shared bus.
    assert!(repo.contains(&"note_add"));
    assert!(repo.contains(&"note_search"));
    assert!(repo.contains(&"todo_add"));
    // Recursion is still removed.
    assert!(!repo.contains(&"subagent"));
    assert!(!repo.contains(&"request_access"));
    assert!(!repo.contains(&"decision_ask"));
    // Both ask tools are for a human; decision_list stays available.
    assert!(!repo.contains(&"multiple_ask"));
    assert!(repo.contains(&"decision_list"));

    // A web child gets the network and no local file/shell tools.
    let web = subagent_tools_scoped(&available, SubagentScope::Web);
    assert!(web.contains(&"web_fetch"));
    assert!(web.contains(&"web_search"));
    assert!(!web.contains(&"read_file"));
    assert!(!web.contains(&"list_dir"));
    assert!(!web.contains(&"bash"));
    assert!(web.contains(&"note_add"));
    assert!(web.contains(&"memory_search"));
    assert!(web.contains(&"todo_list"));

    // `all` keeps both lanes.
    let all = subagent_tools_scoped(&available, SubagentScope::All);
    assert!(all.contains(&"read_file"));
    assert!(all.contains(&"web_fetch"));
}

#[test]
fn subagent_scope_parses_labels_and_rejects_typos() {
    assert_eq!(SubagentScope::parse("repo"), Some(SubagentScope::Repo));
    assert_eq!(SubagentScope::parse(" web "), Some(SubagentScope::Web));
    assert_eq!(SubagentScope::parse(""), Some(SubagentScope::All));
    assert_eq!(SubagentScope::parse("workspace"), None);
    assert_eq!(SubagentScope::Repo.label(), "repo");
}
