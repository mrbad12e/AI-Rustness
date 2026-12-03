//! Tests for the `--schedule*` flag handling in the binary.
//!
//! The store's own guarantees are covered in `crates/store`; these pin the flag
//! layer, especially that the CLI cannot create an unattended job that writes.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use store::Store;

use crate::Cli;

fn temp_store() -> Store {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "harness-sched-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    Store::open(PathBuf::from(dir).join("s.db")).unwrap()
}

fn cli() -> Cli {
    Cli::default()
}

#[test]
fn the_default_job_is_the_safe_one() {
    // Defaults matter more than any other line here: a user who types
    // `--schedule-add x` and walks away must get something that cannot edit files.
    let store = temp_store();
    let schedule = crate::create_schedule(&store, &cli(), "nightly").unwrap();
    assert_eq!(schedule.mode, store::Mode::Propose);
    assert_eq!(schedule.kind, store::Kind::Dream);
    assert_eq!(schedule.every_minutes, 24 * 60);
    assert!(schedule.is_safe_unattended());
    assert_eq!(schedule.next_run_at.len() >= 20, true);
}

#[test]
fn apply_mode_cannot_be_created_from_the_cli() {
    let store = temp_store();
    let mut cli = cli();
    cli.schedule_mode = Some("apply".to_string());
    let error = crate::create_schedule(&store, &cli, "risky")
        .unwrap_err()
        .to_string();
    assert!(error.contains("needs an explicit permission rule set"), "{error}");
    assert!(store.list_schedules().unwrap().is_empty());
}

#[test]
fn a_free_form_task_is_a_task_kind() {
    let store = temp_store();
    let mut cli = cli();
    cli.schedule_task = Some("review the open TODOs".to_string());
    cli.schedule_every = Some(30);
    let schedule = crate::create_schedule(&store, &cli, "review").unwrap();
    assert_eq!(schedule.kind, store::Kind::Task);
    assert_eq!(schedule.task, "review the open TODOs");
    assert_eq!(schedule.every_minutes, 30);
    // Still propose-only.
    assert_eq!(schedule.mode, store::Mode::Propose);
}

#[test]
fn an_unknown_mode_is_rejected_before_anything_is_stored() {
    let store = temp_store();
    let mut cli = cli();
    cli.schedule_mode = Some("yolo".to_string());
    let error = crate::create_schedule(&store, &cli, "x").unwrap_err().to_string();
    assert!(error.contains("unknown mode"), "{error}");
    assert!(store.list_schedules().unwrap().is_empty());
}

#[test]
fn a_schedule_is_findable_by_exact_name() {
    let store = temp_store();
    crate::create_schedule(&store, &cli(), "nightly").unwrap();
    let found = crate::find_schedule(&store, "nightly").unwrap();
    assert_eq!(found.name, "nightly");

    let error = crate::find_schedule(&store, "night")
        .unwrap_err()
        .to_string();
    assert!(error.contains("no schedule named"), "{error}");
    assert!(error.contains("--schedules"), "{error}");
}
