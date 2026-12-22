use super::*;

/// The confirmation must disclose the three things a user needs to consent to
/// arbitrary code execution: the exact spawn line, the target path, and the
/// plaintext-secret warning — with secret values masked.
#[test]
fn confirmation_screen_discloses_command_path_and_warns_about_secrets() {
    let dir = temp_dir("confirm");
    let mcp_dir = dir.path.join(".agents").join("mcp");

    let mut pkg = stdio_package(vec![env_var("API_KEY", true, true, "string")]);
    pkg.runtime_hint = Some("npx".to_string());
    let server = server(vec![pkg], vec![]);

    let mut env = std::collections::BTreeMap::new();
    env.insert("API_KEY".to_string(), "super-secret-value".to_string());

    let text = crate::mcp_cmd::confirmation_screen(
        &mcp_dir,
        InstallScope::Project,
        &server,
        "my-server",
        "npx",
        &["@scope/server@1.2.3".to_string()],
        &env,
    );
    assert!(
        text.contains("npx @scope/server@1.2.3"),
        "spawn line: {text}"
    );
    assert!(text.contains("my-server.json"), "target path: {text}");
    assert!(text.contains("plaintext"), "the secret warning: {text}");
    assert!(
        !text.contains("super-secret-value"),
        "the secret value must be masked: {text}"
    );
    assert!(text.contains("••••"), "masked placeholder: {text}");
}

#[test]
fn list_reports_the_directories_it_looked_in_when_empty() {
    let dir = temp_dir("empty-list");
    let out = mcp_list_in(&dir.path, None).unwrap();
    assert!(out.contains("No MCP servers configured"), "{out}");
    assert!(out.contains(".agents"), "should name the paths: {out}");
    assert!(out.contains("/mcp add"), "should say how to add one: {out}");
}

// ------------------------------------------------------------- scoping ----
