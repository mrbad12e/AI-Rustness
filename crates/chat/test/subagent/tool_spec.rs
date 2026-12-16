use super::*;

#[test]
fn the_tool_spec_is_the_one_the_parser_reads() {
    let spec = tool_spec().expect("subagent is a registered tool");
    assert_eq!(spec.name, "subagent");
    assert_eq!(spec.parameters["required"], json!(["task", "agent"]));
    // The description has to say the two things that make the call work: a
    // self-contained task, and that the child cannot delegate.
    assert!(spec.description.contains("self-contained"));
    assert!(spec.description.contains("cannot delegate further"));
    // The lane is a closed set so a typo is a correctable error, not a silent
    // widening to `all`.
    let scope = spec.parameters["properties"]["scope"]["enum"]
        .as_array()
        .expect("scope must be an enum");
    for lane in ["all", "repo", "web"] {
        assert!(scope.iter().any(|value| value == lane), "missing {lane}");
    }
    assert!(spec.description.contains("scope"));
}

// ----------------------------------------------------------- the observer


