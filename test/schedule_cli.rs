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
    let rules_file = rule_file("bad.json", r#"[{"kind":"read","pattern":"**","allow":true}]"#);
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
fn propose_mode_ignores_a_supplied_rule_file_without_failing() {
    // Rules are meaningless for a job that cannot act; refusing would be surprising,
    // and silently ignoring the flag would be worse.
    let store = temp_store();
    let mut cli = cli();
    let rules_file = rule_file("unused.json", RULES);
    cli.schedule_rules = Some(rules_file.to_path_buf());
    let schedule = crate::create_schedule(&store, &cli, "proposer").unwrap();
    assert_eq!(schedule.mode, store::Mode::Propose);
    assert_eq!(schedule.rules_json, "[]");
}

#[test]
fn an_apply_job_carries_its_rules_into_the_session_that_runs_it() {
    // The regression this pins: `ensure_session` used to pass `permissions: &[]`.
    // `chat::run_turn` treats an empty rule list as `Policy::allow_all()`, so an
    // `apply` job ran completely unrestricted — its rule set was stored, displayed
    // as "safe", and never consulted. Validating and storing rules is worthless if
    // the run does not carry them.
    let store = temp_store();
    let mut cli = cli();
    cli.schedule_mode = Some("apply".to_string());
    let rules_file = rule_file("rules.json", RULES);
    cli.schedule_rules = Some(rules_file.to_path_buf());
    let schedule = crate::create_schedule(&store, &cli, "scoped").unwrap();

    // This is the exact list the session is created with.
    let carried = crate::schedule::session_permissions(&schedule).unwrap();
    assert_eq!(carried.len(), 4, "the job's rules must reach the session");

    let policy = permissions::Policy::new().with_rules(carried);
    assert_eq!(
        policy
            .allows(&permissions::Action::write_file("crates/store/src/lib.rs"))
            .unwrap(),
        permissions::Verdict::Allowed
    );
    // Anything outside the granted patterns must be denied, which is only true
    // because the policy is deny-by-default rather than allow-all.
    assert_eq!(
        policy
            .allows(&permissions::Action::write_file("README.md"))
            .unwrap(),
        permissions::Verdict::Denied
    );
    assert_eq!(
        policy
            .allows(&permissions::Action::run_command("rm -rf /"))
            .unwrap(),
        permissions::Verdict::Denied
    );
}

#[test]
fn the_deny_rule_inside_an_apply_job_wins_by_order() {
    // First match wins, so `.github/**` being denied after `crates/**` is only
    // effective because the order is preserved end to end.
    let store = temp_store();
    let mut cli = cli();
    cli.schedule_mode = Some("apply".to_string());
    let rules_file = rule_file("rules.json", RULES);
    cli.schedule_rules = Some(rules_file.to_path_buf());
    let schedule = crate::create_schedule(&store, &cli, "ordered").unwrap();
    let policy = permissions::Policy::new()
        .with_rules(crate::schedule::session_permissions(&schedule).unwrap());
    assert_eq!(
        policy
            .allows(&permissions::Action::write_file(".github/workflows/ci.yml"))
            .unwrap(),
        permissions::Verdict::Denied
    );
}

#[test]
fn an_apply_job_with_unreadable_rules_refuses_to_run_rather_than_running_unrestricted() {
    // A stored rule set that no longer parses must not degrade into "no policy":
    // that is precisely the unrestricted case. The run has to fail instead.
    let store = temp_store();
    let schedule = store
        .add_schedule(&store::NewSchedule {
            name: "corrupt",
            task: "do things",
            kind: store::Kind::Task,
            mode: store::Mode::Apply,
            cwd: "",
            every_minutes: 60,
            rules_json: RULES,
            first_run_in_minutes: 0,
        })
        .unwrap();
    // Simulate the drift this guards against.
    let mut broken = schedule.clone();
    broken.rules_json = "[{\"kind\":\"Bogus\"}]".to_string();
    let error = crate::schedule::session_permissions(&broken)
        .unwrap_err()
        .to_string();
    assert!(error.contains("rules must be") || error.contains("JSON array"), "{error}");
}

#[test]
fn a_propose_job_asks_for_no_policy_because_it_has_no_tools() {
    let store = temp_store();
    let schedule = crate::create_schedule(&store, &cli(), "proposer").unwrap();
    assert!(crate::schedule::session_permissions(&schedule).unwrap().is_empty());
}
