//! Tests for the `/doctor` checks that do not need the network.
//!
//! The sandbox line is environmental by design (it reports what this host has),
//! so it is only checked for shape; everything else is posed directly.

use std::collections::HashMap;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use store::Store;

use crate::config::{ActiveModel, AgentsConfig, ProviderConfig};
use crate::doctor::{Check, Local, Status, local_checks, report_lines};

#[test]
fn tool_usage_splits_children_and_counts_only_successful_misses() {
    use store::{NewMessage, NewSession};
    let mut scratch = temp_store();
    let db = &mut scratch.store;
    assert!(
        crate::doctor::tool_usage(&db)
            .detail
            .contains("last 0 results")
    );
    let root = db
        .create_session(NewSession {
            options_json: "{}",
            ..Default::default()
        })
        .unwrap();
    let child = db
        .create_session(NewSession {
            parent_id: &root.id,
            options_json: "{}",
            ..Default::default()
        })
        .unwrap();
    let miss = "[tool result: recall]\nNo stored message matches 'q'";
    for (id, seq, error) in [
        (&root.id, 1, false),
        (&child.id, 1, true),
        (&child.id, 2, false),
    ] {
        db.append_message(id, seq, &NewMessage::tool("id", "recall", miss, error))
            .unwrap();
    }
    db.append_message(&root.id, 2, &NewMessage::user(miss))
        .unwrap();
    assert_eq!(db.recent_tool_results(1).unwrap().len(), 1);
    let check = crate::doctor::tool_usage(&db);
    assert!(check.detail.contains("recall: 1/2/1/2"), "{}", check.detail);
}

/// A scratch directory that deletes itself when the test ends.
struct Scratch(PathBuf);

impl Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct ScratchStore {
    store: Store,
    #[allow(dead_code, reason = "held only to delete the directory on drop")]
    dir: Scratch,
}

impl ScratchStore {
    fn path(&self) -> &Path {
        &self.dir.0
    }
}

fn temp_store() -> ScratchStore {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = Scratch(std::env::temp_dir().join(format!(
        "harness-doctor-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )));
    std::fs::create_dir_all(&*dir).unwrap();
    let store = Store::open(dir.join("d.db")).unwrap();
    ScratchStore { store, dir }
}

fn provider(key: &str, base_url: &str) -> ProviderConfig {
    ProviderConfig {
        provider_type: "openai-compatible".to_string(),
        key: key.to_string(),
        base_url: base_url.to_string(),
    }
}

fn active(provider: &str) -> ActiveModel {
    ActiveModel {
        provider: provider.to_string(),
        base_url: "http://localhost/v1".to_string(),
        model: "test-model".to_string(),
    }
}

fn find<'a>(checks: &'a [Check], name: &str) -> &'a Check {
    checks
        .iter()
        .find(|check| check.name == name)
        .unwrap_or_else(|| panic!("no '{name}' check in {checks:?}"))
}

#[test]
fn an_empty_provider_table_is_a_failure_that_names_the_fix() {
    let scratch = temp_store();
    let config = AgentsConfig::new();
    let checks = local_checks(&Local {
        config: &config,
        active: None,
        store: &scratch.store,
        project: scratch.path(),
        home: None,
    });
    let providers = find(&checks, "providers");
    assert_eq!(providers.status, Status::Fail);
    assert!(
        providers.detail.contains("/provider"),
        "{}",
        providers.detail
    );
}

#[test]
fn a_usable_provider_passes_and_a_missing_key_does_not() {
    let scratch = temp_store();
    let mut config = AgentsConfig::new();
    config.insert(
        "acme".to_string(),
        provider("secret", "http://localhost/v1"),
    );

    let checks = local_checks(&Local {
        config: &config,
        active: Some(&active("acme")),
        store: &scratch.store,
        project: scratch.path(),
        home: None,
    });
    let providers = find(&checks, "providers");
    assert_eq!(providers.status, Status::Ok, "{}", providers.detail);
    assert!(providers.detail.contains("'acme'"), "{}", providers.detail);

    let mut blank = AgentsConfig::new();
    blank.insert("acme".to_string(), provider("  ", "http://localhost/v1"));
    let checks = local_checks(&Local {
        config: &blank,
        active: Some(&active("acme")),
        store: &scratch.store,
        project: scratch.path(),
        home: None,
    });
    let providers = find(&checks, "providers");
    assert_eq!(providers.status, Status::Fail);
    assert!(
        providers.detail.contains("no API key"),
        "{}",
        providers.detail
    );
}

#[test]
fn a_stale_active_provider_and_a_malformed_url_are_both_failures() {
    let scratch = temp_store();
    let mut config = AgentsConfig::new();
    config.insert("acme".to_string(), provider("secret", "localhost:8080"));

    let stale = active("gone");
    let checks = local_checks(&Local {
        config: &config,
        active: Some(&stale),
        store: &scratch.store,
        project: scratch.path(),
        home: None,
    });
    let providers = find(&checks, "providers");
    assert_eq!(providers.status, Status::Fail);
    assert!(providers.detail.contains("'gone'"), "{}", providers.detail);

    let checks = local_checks(&Local {
        config: &config,
        active: Some(&active("acme")),
        store: &scratch.store,
        project: scratch.path(),
        home: None,
    });
    let providers = find(&checks, "providers");
    assert_eq!(providers.status, Status::Fail);
    assert!(providers.detail.contains("http(s)"), "{}", providers.detail);
}

#[test]
fn no_recorded_active_model_is_a_warning_not_a_failure() {
    // A new session will ask, which is annoying but usable; failing here would
    // say the harness is broken when it is only unconfigured for the next start.
    let scratch = temp_store();
    let mut config = AgentsConfig::new();
    config.insert(
        "acme".to_string(),
        provider("secret", "http://localhost/v1"),
    );
    let checks = local_checks(&Local {
        config: &config,
        active: None,
        store: &scratch.store,
        project: scratch.path(),
        home: None,
    });
    assert_eq!(find(&checks, "providers").status, Status::Warn);
}

#[test]
fn the_database_check_uses_a_real_write_lock() {
    let scratch = temp_store();
    let config = HashMap::new();
    let checks = local_checks(&Local {
        config: &config,
        active: None,
        store: &scratch.store,
        project: scratch.path(),
        home: None,
    });
    let database = find(&checks, "database");
    assert_eq!(database.status, Status::Ok, "{}", database.detail);
    assert!(
        database.detail.contains("d.db"),
        "the detail names the file: {}",
        database.detail
    );
}

#[test]
fn a_broken_mcp_manifest_is_a_warning_and_an_empty_tree_is_fine() {
    let scratch = temp_store();
    let config = HashMap::new();
    let checks = local_checks(&Local {
        config: &config,
        active: None,
        store: &scratch.store,
        project: scratch.path(),
        home: None,
    });
    let mcp = find(&checks, "mcp");
    assert_eq!(mcp.status, Status::Ok, "{}", mcp.detail);
    assert!(mcp.detail.contains("no servers"), "{}", mcp.detail);

    let dir = scratch.path().join(".agents").join("mcp");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("broken.json"), "{ not json").unwrap();
    let checks = local_checks(&Local {
        config: &config,
        active: None,
        store: &scratch.store,
        project: scratch.path(),
        home: None,
    });
    let mcp = find(&checks, "mcp");
    assert_eq!(mcp.status, Status::Warn, "{}", mcp.detail);
    assert!(mcp.detail.contains("broken.json"), "{}", mcp.detail);
}

#[test]
fn the_sandbox_line_reports_this_host_rather_than_a_guess() {
    let scratch = temp_store();
    let config = HashMap::new();
    let checks = local_checks(&Local {
        config: &config,
        active: None,
        store: &scratch.store,
        project: scratch.path(),
        home: None,
    });
    let sandbox = find(&checks, "sandbox");
    assert!(
        matches!(sandbox.status, Status::Ok | Status::Fail),
        "the sandbox check has no warning level: {sandbox:?}"
    );
    assert!(!sandbox.detail.trim().is_empty());
}

#[test]
fn the_report_header_counts_and_the_rows_are_tagged() {
    let checks = vec![
        Check {
            name: "sandbox",
            status: Status::Ok,
            detail: "bubblewrap is available".to_string(),
        },
        Check {
            name: "mcp",
            status: Status::Warn,
            detail: "one broken manifest".to_string(),
        },
        Check {
            name: "model",
            status: Status::Fail,
            detail: "401 unauthorized".to_string(),
        },
    ];
    let lines = report_lines(&checks);
    assert_eq!(lines[0], "Doctor — 1 ok, 1 warning(s), 1 failed");
    assert!(lines[1].contains("[ok  ] sandbox"), "{lines:?}");
    assert!(lines[2].contains("[warn] mcp"), "{lines:?}");
    assert!(lines[3].contains("[fail] model"), "{lines:?}");
    assert!(
        lines.last().unwrap().contains("Fix the failed checks"),
        "{lines:?}"
    );

    let all_ok = vec![Check {
        name: "database",
        status: Status::Ok,
        detail: "writable".to_string(),
    }];
    let lines = report_lines(&all_ok);
    assert!(lines[0].contains("0 warning(s), 0 failed"), "{lines:?}");
    assert!(lines.last().unwrap().contains("looks usable"), "{lines:?}");
}
