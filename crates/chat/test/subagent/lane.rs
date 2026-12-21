use super::*;

#[test]
fn a_lane_narrows_a_child_without_losing_the_notes_bus() {
    // A web researcher should not be handed the repository, but it must still be
    // able to read and write the notes that make a delegation a shared effort.
    let available: Vec<String> = tools::tools()
        .iter()
        .map(|spec| spec.name.to_string())
        .collect();
    let refs: Vec<&str> = available.iter().map(String::as_str).collect();
    let web = tools::subagent_tools_scoped(&refs, SubagentScope::Web);
    assert!(web.contains(&"web_fetch"));
    assert!(!web.contains(&"read_file"));
    assert!(!web.contains(&"bash"));
    assert!(web.contains(&"note_search"));
    assert!(web.contains(&"note_add"));
    assert!(web.contains(&"todo_add"));

    let repo = tools::subagent_tools_scoped(&refs, SubagentScope::Repo);
    assert!(repo.contains(&"read_file"));
    assert!(!repo.contains(&"web_fetch"));
}

// --------------------------------------------------------------- the reports
