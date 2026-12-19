//! Unit tests for the credential-directory move.
//!
//! The migration runs at startup and is the one thing standing between an
//! upgrading user and a silently empty provider table, so it is tested directly
//! rather than only through the binary.

use std::fs;
use std::path::{Path, PathBuf};

/// A scratch `$HOME`, removed on drop.
///
/// `migrate_legacy_credentials` reads `$HOME` itself, so the test has to point
/// the process environment at a temporary directory. That makes these cases
/// mutually exclusive, hence the lock.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
        unsafe { std::env::remove_var("HOME") };
    }
}

static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn scratch(name: &str) -> (std::sync::MutexGuard<'static, ()>, Scratch) {
    let guard = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = std::env::temp_dir().join(format!(
        "my-rust-harness-migrate-{}-{name}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join(".agents")).unwrap();
    // SAFETY: only this test reads `$HOME`, and the lock makes the writers
    // exclusive; the previous value is restored on drop.
    unsafe { std::env::set_var("HOME", &dir) };
    (guard, Scratch(dir))
}

#[test]
fn an_old_style_config_moves_into_the_credential_directory() {
    let (_guard, home) = scratch("move");
    let agents = home.0.join(".agents");
    fs::write(agents.join("config.json"), r#"{"openai":{"key":"sk-x"}}"#).unwrap();
    fs::write(agents.join("active.json"), r#"{"provider":"openai"}"#).unwrap();

    let moved = crate::config::migrate_legacy_credentials().unwrap();
    assert_eq!(moved.len(), 2, "{moved:?}");

    let credential = agents.join("credential");
    assert!(credential.join("config.json").is_file());
    assert!(credential.join("active.json").is_file());
    // The old location must be empty: leaving a copy behind would keep the API
    // key somewhere the sandbox mask does not hide.
    assert!(!agents.join("config.json").exists());
    assert!(!agents.join("active.json").exists());

    // And the loader now reads the new path.
    assert_eq!(
        crate::config::config_path().unwrap(),
        credential.join("config.json")
    );
}

#[test]
fn the_move_is_idempotent() {
    let (_guard, home) = scratch("twice");
    let agents = home.0.join(".agents");
    fs::write(agents.join("config.json"), "{}").unwrap();

    assert_eq!(
        crate::config::migrate_legacy_credentials().unwrap().len(),
        1
    );
    // Nothing left to move, and no error.
    assert!(
        crate::config::migrate_legacy_credentials()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn an_existing_credential_file_is_not_overwritten() {
    let (_guard, home) = scratch("no-clobber");
    let agents = home.0.join(".agents");
    let credential = agents.join("credential");
    fs::create_dir_all(&credential).unwrap();
    fs::write(credential.join("config.json"), "new").unwrap();
    // A stale copy at the old path must not win over the current file.
    fs::write(agents.join("config.json"), "old").unwrap();

    let moved = crate::config::migrate_legacy_credentials().unwrap();
    assert!(moved.is_empty(), "{moved:?}");
    assert_eq!(
        fs::read_to_string(credential.join("config.json")).unwrap(),
        "new"
    );
    assert_eq!(
        fs::read_to_string(agents.join("config.json")).unwrap(),
        "old"
    );
}

#[test]
fn a_home_with_no_agents_directory_is_not_an_error() {
    let (_guard, home) = scratch("empty");
    let _ = fs::remove_dir_all(home.0.join(".agents"));

    let moved = crate::config::migrate_legacy_credentials().unwrap();
    assert!(moved.is_empty());
    // Nothing is created just because the migration ran.
    assert!(!home.0.join(".agents").exists());
}

#[allow(dead_code)]
fn unused(_: &Path) {}
