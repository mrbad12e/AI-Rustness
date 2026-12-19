//! `request_admin`: the dispatcher must refuse it, and nothing else may run it.
//!
//! The turn loop intercepts the name before `execute_tool`, so a call that
//! reaches the dispatcher is either a stale transcript or a caller that skipped
//! the loop. Both must be refused: the tool's whole point is that it cannot run
//! anything, and a second implementation inside the dispatcher would be one.

use super::*;

#[test]
fn the_dispatcher_refuses_an_administrative_request() {
    let error = execute_tool(
        "request_admin",
        &serde_json::json!({
            "operation": "install_package",
            "target": "libssl-dev",
            "reason": "The build needs OpenSSL headers."
        }),
    )
    .expect_err("request_admin must not run through the dispatcher");
    assert!(
        error.contains("turn loop"),
        "the refusal must say who answers it: {error}"
    );
    assert!(
        error.contains("privileged shell"),
        "the refusal must say no shell is granted: {error}"
    );
}

#[test]
fn the_tool_is_offered_with_the_operations_it_accepts() {
    let spec = tools()
        .iter()
        .find(|spec| spec.name == "request_admin")
        .expect("spec");
    let operations = spec.parameters["properties"]["operation"]["enum"]
        .as_array()
        .expect("operation enum");
    assert_eq!(operations.len(), 2);
    // Even in `privileged` mode there is no field for a shell line, a script or a
    // password: `command` is one bare program and `args` is one entry per
    // argument, so nothing here can become a command string.
    for forbidden in [
        "script",
        "shell",
        "password",
        "run_as",
        "environment",
        "command_line",
    ] {
        assert!(
            spec.parameters["properties"].get(forbidden).is_none(),
            "the schema must not accept '{forbidden}'"
        );
    }
    assert_eq!(
        spec.parameters["properties"]["command"]["type"],
        serde_json::Value::String("string".to_string()),
        "a program is one name, never an array of command words"
    );
    assert_eq!(
        spec.parameters["properties"]["args"]["items"]["type"],
        serde_json::Value::String("string".to_string()),
        "argv entries are strings, one per argument"
    );
    assert_eq!(
        spec.parameters["additionalProperties"],
        serde_json::Value::Bool(false)
    );
    // `reason` is the only field every shape shares, so requiring the operation
    // fields would make a privileged call invalid to a strict provider.
    assert_eq!(spec.parameters["required"], serde_json::json!(["reason"]));
}

#[test]
fn the_description_says_the_privileged_mode_runs_only_what_a_person_approved() {
    let spec = tools()
        .iter()
        .find(|spec| spec.name == "request_admin")
        .expect("spec");
    let description = spec.description.as_ref();
    assert!(description.contains("privileged"), "{description}");
    assert!(
        description.contains("approve that one request"),
        "the model must not read the mode as a standing grant: {description}"
    );
}

#[test]
fn a_subagent_is_never_offered_the_tool() {
    assert!(SUBAGENT_EXCLUDED_TOOLS.contains(&"request_admin"));
    let offered = subagent_tools_with(&["request_admin", "request_access", "bash"], &[]);
    assert!(!offered.contains(&"request_admin"));
    assert!(!offered.contains(&"request_access"));
    assert!(offered.contains(&"bash"));
}
