//! Tests for the `--schedule*` flag handling in the binary.
//!
//! The store's own guarantees are covered in `crates/store`; these pin the flag
//! layer, especially that the CLI cannot create an unattended job that writes.

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use store::Store;

use crate::Cli;

/// A scratch directory that deletes itself when the test ends, so a run does not
/// leave `harness-sched-*` / `harness-rules-*` folders in `/tmp` forever.
struct Scratch(PathBuf);

impl Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // Never panic while unwinding from a failing assertion.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A store whose database lives in a [`Scratch`] directory.
///
/// It owns both and drops the store first (fields drop in declaration order), so the
/// directory is never removed out from under an open SQLite handle.
struct ScratchStore {
    store: Store,
    #[allow(dead_code, reason = "held only to delete the directory on drop")]
    dir: Scratch,
}

impl Deref for ScratchStore {
    type Target = Store;

    fn deref(&self) -> &Store {
        &self.store
    }
}

fn temp_store() -> ScratchStore {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = Scratch(std::env::temp_dir().join(format!(
        "harness-sched-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )));
    std::fs::create_dir_all(&*dir).unwrap();
    let store = Store::open(dir.join("s.db")).unwrap();
    ScratchStore { store, dir }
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
    let error = crate::create_schedule(&store, &cli, "x")
        .unwrap_err()
        .to_string();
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
    // Both spellings, because `find` is shared by the flags and by `/schedule`.
    assert!(error.contains("/schedule list"), "{error}");
    assert!(error.contains("--schedules"), "{error}");
}

/// A rule file that owns its directory, so the file stays readable for as long as
/// the caller holds it and the directory disappears when the test ends.
struct RuleFile {
    path: PathBuf,
    #[allow(dead_code, reason = "held only to delete the directory on drop")]
    dir: Scratch,
}

impl Deref for RuleFile {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

impl RuleFile {
    /// The path as the `Option<PathBuf>` field the CLI expects.
    fn to_path_buf(&self) -> PathBuf {
        self.path.clone()
    }
}

/// Write a rule file and return it. The returned value owns the directory, so the
/// caller **must bind it to a local** that outlives the read: dropping the temporary
/// removes the file, and `create_schedule` would then fail with "No such file".
fn rule_file(name: &str, contents: &str) -> RuleFile {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = Scratch(std::env::temp_dir().join(format!(
        "harness-rules-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )));
    std::fs::create_dir_all(&*dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, contents).unwrap();
    RuleFile { path, dir }
}

const RULES: &str = r#"[
  {"kind":"ReadFile","pattern":"**","allow":true},
  {"kind":"WriteFile","pattern":"crates/**","allow":true},
  {"kind":"WriteFile","pattern":".github/**","allow":false},
  {"kind":"RunCommand","pattern":"cargo *","allow":true}
]"#;

#[test]
fn apply_mode_with_a_rule_file_is_allowed() {
    let store = temp_store();
    let mut cli = cli();
    cli.schedule_mode = Some("apply".to_string());
    let rules_file = rule_file("rules.json", RULES);
    cli.schedule_rules = Some(rules_file.to_path_buf());

    let schedule = crate::create_schedule(&store, &cli, "nightly-fix").unwrap();
    assert_eq!(schedule.mode, store::Mode::Apply);
    assert!(schedule.is_safe_unattended());
    // The stored set must still be a policy when reloaded, not just some JSON.
    let rules = store::validate_rules(&schedule.rules_json).unwrap();
    assert_eq!(rules.len(), 4);
    // Order is preserved, which is what makes the `.github` denial effective.
    assert_eq!(rules[2].pattern, ".github/**");
    assert!(!rules[2].is_allow());
}

#[test]
fn apply_mode_without_a_rule_file_is_refused() {
    let store = temp_store();
    let mut cli = cli();
    cli.schedule_mode = Some("apply".to_string());
    let error = crate::create_schedule(&store, &cli, "risky")
        .unwrap_err()
        .to_string();
    assert!(error.contains("explicit rule set"), "{error}");
    // Both front ends are named, because the same refusal serves `/schedule add`.
    assert!(error.contains("/schedule add"), "{error}");
    assert!(error.contains("--schedule-rules"), "{error}");
    assert!(store.list_schedules().unwrap().is_empty());
}

#[test]
fn a_missing_rule_file_is_reported_by_path() {
    let store = temp_store();
    let mut cli = cli();
    cli.schedule_mode = Some("apply".to_string());
    cli.schedule_rules = Some(PathBuf::from("/nonexistent/rules.json"));
    let error = crate::create_schedule(&store, &cli, "gone")
        .unwrap_err()
        .to_string();
    assert!(error.contains("/nonexistent/rules.json"), "{error}");
    assert!(store.list_schedules().unwrap().is_empty());
}

#[test]
fn an_invalid_rule_file_explains_the_expected_shape() {
    // The error has to name the accepted kinds: `"kind":"read"` looks right and is
    // the mistake a hand-written file is most likely to make.
    let store = temp_store();
    let mut cli = cli();
    cli.schedule_mode = Some("apply".to_string());
    let rules_file = rule_file(
        "bad.json",
        r#"[{"kind":"read","pattern":"**","allow":true}]"#,
    );
    cli.schedule_rules = Some(rules_file.to_path_buf());
    let error = crate::create_schedule(&store, &cli, "typo")
        .unwrap_err()
        .to_string();
    assert!(error.contains("invalid rule set"), "{error}");
    assert!(error.contains("ReadFile"), "{error}");
    assert!(error.contains("RunCommand"), "{error}");
    assert!(store.list_schedules().unwrap().is_empty());
}

#[test]
fn a_deny_only_file_is_refused() {
    let store = temp_store();
    let mut cli = cli();
    cli.schedule_mode = Some("apply".to_string());
    let rules_file = rule_file(
        "deny.json",
        r#"[{"kind":"WriteFile","pattern":"**","allow":false}]"#,
    );
    cli.schedule_rules = Some(rules_file.to_path_buf());
    let error = crate::create_schedule(&store, &cli, "nothing")
        .unwrap_err()
        .to_string();
    assert!(error.contains("no allow rule"), "{error}");
}

#[test]
fn propose_mode_ignores_a_supplied_rule_file_but_says_so() {
    // Rules are meaningless for a job that cannot act; refusing would be surprising,
    // and silently ignoring the flag would be worse. The "says so" part is a warning
    // returned by `app::schedule::create` and printed by `create_schedule`, covered
    // in `crates/app/test/schedule.rs`; here only the stored result matters.
    let store = temp_store();
    let mut cli = cli();
    let rules_file = rule_file("unused.json", RULES);
    cli.schedule_rules = Some(rules_file.to_path_buf());
    let schedule = crate::create_schedule(&store, &cli, "proposer").unwrap();
    assert_eq!(schedule.mode, store::Mode::Propose);
    assert_eq!(schedule.rules_json, "[]");
}

#[test]
fn the_cli_listing_is_the_one_the_slash_command_prints() {
    // One formatter, two callers. A job that reads as safe under `--schedules` and
    // unsafe under `/schedule list` would be worse than no listing at all, so the
    // flag layer must not grow a second shape.
    let store = temp_store();
    crate::create_schedule(&store, &cli(), "nightly").unwrap();
    let mut printed = Vec::new();
    // `print_schedules` writes to stdout; the shared formatter is what it iterates.
    for line in app::schedule::report_lines(&store).unwrap() {
        printed.push(line);
    }
    assert!(
        printed
            .iter()
            .any(|line| line.starts_with("nightly") && line.contains("every  1440m")),
        "{printed:?}"
    );
    // And an empty store explains both ways to add a job.
    let empty = temp_store();
    let lines = app::schedule::report_lines(&empty).unwrap();
    assert!(lines[0].contains("--schedule-add"), "{lines:?}");
    assert!(lines[0].contains("/schedule add"), "{lines:?}");
}
