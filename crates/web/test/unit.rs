use super::bind_addr;

#[test]
fn bind_addr_defaults_to_loopback() {
    let addr = bind_addr(8787, false);
    assert!(addr.ip().is_loopback());
    assert_eq!(addr.port(), 8787);
}

#[test]
fn bind_addr_remote_is_unspecified() {
    let addr = bind_addr(9000, true);
    assert!(!addr.ip().is_loopback());
    assert!(addr.ip().is_unspecified());
    assert_eq!(addr.port(), 9000);
}

#[test]
fn agent_name_validation_rejects_traversal_and_empty() {
    for bad in ["", ".", "..", "../x", "a/b", "a\\b", "name with space"] {
        assert!(
            agents::validate_name(bad).is_err(),
            "'{bad}' should be rejected"
        );
    }
    assert!(agents::validate_name("code-reviewer").is_ok());
}

#[test]
fn mcp_name_validation_rejects_traversal() {
    for bad in ["", "../x", "a/b", "a b"] {
        assert!(
            mcp::validate_server_name(bad).is_err(),
            "'{bad}' should be rejected"
        );
    }
    assert!(mcp::validate_server_name("server-1").is_ok());
}

#[test]
fn workflow_name_check_rejects_traversal() {
    let root = std::env::temp_dir().join("web-unit-workflows");
    let store = commands::WorkflowStore::at(root);
    for bad in ["", "..", "../x", "a/b"] {
        assert!(
            store.workflow_path(bad).is_err(),
            "'{bad}' should be rejected"
        );
    }
}
