use super::*;

/// The `list_subagents` result wording, including the empty install and the
/// placeholders for an agent with no preferred model or provider.
///
/// `render_subagent_list` is exercised directly: `AgentStore::open()` reads
/// `$HOME`, and there is no injectable home for it (`std::env::set_var` is
/// unsafe under edition 2024 and would race other tests). `agents::Agent::new`
/// builds a definition in memory, so the formatting is testable anyway.
#[test]
fn render_subagent_list_names_each_agent_and_its_preferences() {
    assert_eq!(
        render_subagent_list(&[]),
        "No sub-agents installed.",
        "an empty install has to say so, not return a blank line"
    );

    let mut explorer =
        agents::Agent::new("explorer", "You explore.", "Reads code read-only").unwrap();
    explorer.model = Some("small-1".to_string());
    explorer.provider = Some("cheap".to_string());
    let builder = agents::Agent::new("builder", "You build.", "Implements features").unwrap();

    let rendered = render_subagent_list(&[explorer, builder]);
    assert!(
        rendered.contains("- explorer — Reads code read-only"),
        "{rendered}"
    );
    assert!(rendered.contains("model: small-1"), "{rendered}");
    assert!(rendered.contains("provider: cheap"), "{rendered}");
    // No preference means a placeholder, not the word "None" or a missing field.
    assert!(
        rendered.contains("- builder — Implements features"),
        "{rendered}"
    );
    assert!(rendered.contains("(model: -, provider: -)"), "{rendered}");
    // The result has to tell the model how to act on it.
    assert!(rendered.contains("subagent"), "{rendered}");
}

/// `list_subagents` accepts an empty argument object and never panics, whatever
/// the ambient `$HOME` holds.
#[test]
fn list_subagents_accepts_no_arguments() {
    let result = execute_tool("list_subagents", &serde_json::json!({}));
    match result {
        Ok(text) => assert!(!text.trim().is_empty(), "list_subagents returned nothing"),
        // An unreadable agent directory is reported, not swallowed.
        Err(error) => assert!(
            error.starts_with("list_subagents:"),
            "the error must name the tool: {error}"
        ),
    }
}

/// `list_subagents` is in the spec list with empty parameters, and it is kept
/// away from sub-agents (a child runs a fixed persona and cannot delegate
/// further, so discovery belongs to the leader).
#[test]
fn list_subagents_is_in_the_spec_list_and_excluded_from_subagents() {
    let spec = tools()
        .iter()
        .find(|spec| spec.name == "list_subagents")
        .expect("list_subagents must be registered");
    let parameters = serde_json::json!({
        "type": "object",
        "properties": {},
        "additionalProperties": false
    });
    assert_eq!(spec.parameters, parameters);

    assert!(SUBAGENT_EXCLUDED_TOOLS.contains(&"list_subagents"));
    assert!(!subagent_tools(&["list_subagents"]).contains(&"list_subagents"));
}

/// A project's `disabled_tools` bounds a child as well as the leader.
///
/// A child's list is derived from the static spec list rather than from the
/// parent's turn, so `run_turn`'s filter does not reach it — filtering only there
/// would hand a delegated run the very tool the project switched off, which is the
/// difference between "this project has no shell" and "the leader has no shell".
///
/// The disable list is passed explicitly rather than installed process-wide: a test
/// that marked `bash` disabled would break every unrelated test calling
/// `execute_tool("bash", …)`, depending on thread order. `subagent_tools` reads the
/// installed set at run time, and the filter is the same code.
#[test]
fn a_project_can_disable_a_tool_for_subagents_too() {
    let available = ["read_file", "bash", "grep"];
    assert_eq!(
        subagent_tools_with(&available, &[]),
        vec!["read_file", "grep", "bash"],
        "the spec order is kept, and all three are offered"
    );
    assert_eq!(
        subagent_tools_with(&available, &["bash".to_string()]),
        vec!["read_file", "grep"],
        "a disabled tool is not offered to a child"
    );
    // An MCP alias is a name like any other, so a project can switch a server's
    // tool off without a wildcard.
    assert_eq!(
        subagent_tools_with(
            &["mcp__fm__echo_upper"],
            &["mcp__fm__echo_upper".to_string()]
        ),
        Vec::<&str>::new()
    );
}
