//! `[administration]` loading and the `/admin` report.
//!
//! Two behaviours matter here and neither needs a terminal: a project config must
//! not be able to enable administration, and a malformed section must leave it
//! disabled rather than half-applied.

use std::path::{Path, PathBuf};

/// A scratch home directory that deletes itself when the test ends.
struct Home(PathBuf);

impl std::ops::Deref for Home {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn home() -> Home {
    static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "harness-admin-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(dir.join(".agents")).unwrap();
    Home(dir)
}

fn write_config(home: &Home, text: &str) {
    std::fs::write(home.join(".agents").join("config.toml"), text).unwrap();
}

#[test]
fn no_file_means_disabled_and_no_warning() {
    let home = home();
    let loaded = crate::admin::load(Some(&home));
    assert!(!loaded.settings.is_enabled());
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
}

#[test]
fn a_user_file_can_enable_it() {
    let home = home();
    write_config(
        &home,
        "[administration]\nenabled = true\nrequest_timeout_secs = 600\n",
    );
    let loaded = crate::admin::load(Some(&home));
    assert!(loaded.settings.is_enabled());
    assert_eq!(loaded.settings.timeout_secs(), 600);
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
}

#[test]
fn a_project_file_is_never_consulted() {
    // The launch directory has a config that enables administration. Only the
    // user's file is read, so this must have no effect.
    let user_home = home();
    let project = home();
    std::fs::write(
        project.join(".agents").join("config.toml"),
        "[administration]\nenabled = true\n",
    )
    .unwrap();
    // The loader takes only a home directory; there is no parameter a launch
    // directory could arrive through.
    let loaded = crate::admin::load(Some(user_home.as_ref()));
    assert!(!loaded.settings.is_enabled());
}

#[test]
fn an_unknown_mode_and_unknown_operations_are_reported() {
    let home = home();
    write_config(
        &home,
        "[administration]\nenabled = true\nmode = \"os-managed\"\n\
         allowed_operations = [\"install_package\", \"format_disk\"]\n",
    );
    let loaded = crate::admin::load(Some(&home));
    assert!(loaded.settings.is_enabled());
    let warnings = loaded.warnings.join("\n");
    assert!(warnings.contains("os-managed"), "{warnings}");
    assert!(warnings.contains("format_disk"), "{warnings}");
    // Only the known operation survives, so a typo narrows rather than widens.
    assert_eq!(loaded.settings.operations(), vec![permissions::AdminOperation::InstallPackage]);
}

#[test]
fn a_malformed_section_leaves_administration_off() {
    let home = home();
    write_config(&home, "[administration]\nenabled = \"yes please\"\n");
    let loaded = crate::admin::load(Some(&home));
    assert!(!loaded.settings.is_enabled());
    assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
    assert!(loaded.warnings[0].contains("could not be parsed"));
}

#[test]
fn no_home_means_disabled_with_a_reason() {
    let loaded = crate::admin::load(None);
    assert!(!loaded.settings.is_enabled());
    assert!(loaded.warnings[0].contains("HOME"));
}

#[test]
fn the_report_says_what_is_enabled_and_shows_the_audit_trail() {
    let home = home();
    write_config(&home, "[administration]\nenabled = true\n");
    let loaded = crate::admin::load(Some(&home));
    let mut store = store::Store::open(std::path::Path::new(":memory:")).unwrap();
    let session = store
        .create_session(store::NewSession {
            provider: "test",
            base_url: "http://localhost/v1",
            model: "model-a",
            cwd: "/tmp",
            system_prompt: "sys",
            options_json: "{}",
            context_window: 0,
            permissions: &[],
            ..store::NewSession::default()
        })
        .unwrap();
    let empty = crate::admin::report(
        &store,
        &loaded.settings,
        &loaded.path,
        Some(&session.id),
        &crate::admin::Report::Status,
    )
    .unwrap()
    .join("\n");
    assert!(empty.contains("Enabled             yes"), "{empty}");
    assert!(empty.contains("Subagents           disabled"), "{empty}");
    assert!(empty.contains("No administrative request has been recorded."), "{empty}");
    assert!(empty.contains("never receives"), "{empty}");

    store
        .record_admin_request(
            &session.id,
            "call-1",
            "install_package",
            "libssl-dev",
            "build needs headers",
            "reviewed",
            "user_reported_completed",
        )
        .unwrap();
    let report = crate::admin::report(
        &store,
        &loaded.settings,
        &loaded.path,
        Some(&session.id),
        &crate::admin::Report::History,
    )
    .unwrap()
    .join("\n");
    assert!(
        report.contains("install_package  libssl-dev  user_reported_completed"),
        "{report}"
    );
    // The clock slice must not produce an ISO timestamp on screen.
    assert!(!report.contains("T00:00:00"), "{report}");
}
