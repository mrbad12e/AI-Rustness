//! Tests for `repl::schedule`, the one implementation of "run this job".
//!
//! The store's own guarantees are covered in `crates/store`; these pin the decision
//! that actually determines whether an unattended job is restricted. That decision
//! is `session_permissions`, and the regression it guards is a real one:
//! `ensure_session` used to pass `permissions: &[]`, and `chat::run_turn` treats an
//! empty rule list as `Policy::allow_all()`, so an `apply` job ran completely
//! unrestricted while its stored rule set was displayed as "safe". Validating and
//! storing rules is worthless if the run does not carry them.

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use store::Store;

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
        // Never panic while unwinding from a failing assertion.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A store whose database lives in a [`Scratch`]. The store drops first (fields
/// drop in declaration order), so the directory is never removed under an open
/// SQLite handle.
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
        "harness-schedrun-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )));
    std::fs::create_dir_all(&*dir).unwrap();
    let store = Store::open(dir.join("s.db")).unwrap();
    ScratchStore { store, dir }
}

const RULES: &str = r#"[
  {"kind":"ReadFile","pattern":"**","allow":true},
  {"kind":"WriteFile","pattern":"crates/**","allow":true},
  {"kind":"WriteFile","pattern":".github/**","allow":false},
  {"kind":"RunCommand","pattern":"cargo *","allow":true}
]"#;

/// Create a job exactly the way `/schedule add` and `--schedule-add` do, through
/// the shared `app::schedule::create`.
fn add_job(
    store: &Store,
    name: &str,
    mode: Option<&str>,
    rules_json: Option<&str>,
) -> store::Schedule {
    app::schedule::create(
        store,
        &app::schedule::NewJob {
            name,
            task: Some("do the thing"),
            mode,
            every_minutes: Some(60),
            rules_json,
            cwd: "/tmp/project",
        },
    )
    .unwrap()
    .schedule
}

#[test]
fn an_apply_job_carries_its_rules_into_the_session_that_runs_it() {
    let store = temp_store();
    let schedule = add_job(&store, "scoped", Some("apply"), Some(RULES));

    // This is the exact list the session is created with.
    let carried = super::session_permissions(&schedule).unwrap();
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
    let schedule = add_job(&store, "ordered", Some("apply"), Some(RULES));
    let policy =
        permissions::Policy::new().with_rules(super::session_permissions(&schedule).unwrap());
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
    let schedule = add_job(&store, "corrupt", Some("apply"), Some(RULES));
    let mut broken = schedule.clone();
    broken.rules_json = "[{\"kind\":\"Bogus\"}]".to_string();
    let error = super::session_permissions(&broken).unwrap_err().to_string();
    assert!(
        error.contains("rules must be") || error.contains("JSON array"),
        "{error}"
    );
}

#[test]
fn a_propose_job_asks_for_no_policy_because_it_has_no_tools() {
    // It never reaches a tool, so an empty list is harmless here — and keeping it
    // empty means the "no tools" guarantee does not depend on the policy.
    let store = temp_store();
    let schedule = add_job(&store, "proposer", None, None);
    assert_eq!(schedule.mode, store::Mode::Propose);
    assert!(super::session_permissions(&schedule).unwrap().is_empty());
}

#[test]
fn a_dream_job_is_the_safe_default() {
    // The job's kind decides the branch in `run_schedule`: a dream job never
    // reaches `propose`/`apply` at all, so it must not need rules to be safe.
    let store = temp_store();
    let schedule = app::schedule::create(
        &store,
        &app::schedule::NewJob {
            name: "nightly",
            task: None,
            mode: None,
            every_minutes: None,
            rules_json: None,
            cwd: "/tmp/project",
        },
    )
    .unwrap()
    .schedule;
    assert_eq!(schedule.kind, store::Kind::Dream);
    assert_eq!(schedule.mode, store::Mode::Propose);
    assert!(schedule.is_safe_unattended());
}

#[test]
fn a_manual_run_records_itself_without_moving_the_jobs_clock() {
    // `/schedule run` exists so a job can be tested without waiting a day for it.
    // The property that makes it safe to press is that it leaves `next_run_at`
    // alone: otherwise running a job by hand would silently skip the scheduled run.
    // The clock itself belongs to `advance_schedule`, which `run_schedule_with`
    // only calls for a non-manual run; this pins the store-side half.
    let store = temp_store();
    let schedule = add_job(&store, "manual", None, None);
    let before = schedule.next_run_at.clone();

    // The bookkeeping a manual run does, exactly as `run_schedule_with(manual:
    // true)` does it.
    let run_id = store.start_run(&schedule.id).unwrap();
    store
        .finish_run(&run_id, "ok", "ran by hand", "", "", None)
        .unwrap();

    let after = app::schedule::find(&store, "manual").unwrap();
    assert_eq!(
        after.next_run_at, before,
        "a manual run must not shift the clock"
    );
    assert!(after.last_run_at.is_none(), "a manual run is not a due run");
    // …but it is in the record, which is what `/schedule log` reads.
    let runs = store.list_runs(&schedule.id, 5).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].summary, "ran by hand");
}

#[test]
fn a_misspelled_job_name_fails_before_anything_is_recorded() {
    // `/schedule run typo` must not leave a `running` row behind: a phantom run is
    // worse than an error, because `stale_runs` would report it forever.
    let store = temp_store();
    let error = app::schedule::find(&store, "typo").unwrap_err().to_string();
    assert!(error.contains("no schedule named"), "{error}");
    assert!(store.list_schedules().unwrap().is_empty());
}

/// The two bugs `workdir/schedule-run.py` in the fake-model fixture caught, pinned
/// where a change to this file will break them immediately.
///
/// Both were invisible to `cargo test` and both are recorded here as assertions
/// about *text*, because the failure was textual: the apply run used to compose a
/// system prompt and then never send a user message, so the model was told to
/// "work only on the task given" and never given the task.
#[test]
fn an_apply_run_submits_the_jobs_task_and_the_run_records_its_session() {
    // The behaviour itself needs a client and an approver, so what is pinned here is
    // the half that can be read statically: the apply path goes through
    // `crate::submit_turn`, which appends and stores the user message.
    let source = include_str!("../src/schedule.rs");
    assert!(
        source.contains("crate::submit_turn("),
        "an apply run must submit the job's task as a turn, or the model never sees it"
    );
    assert!(
        source.contains("schedule.task.trim()"),
        "the task is what the turn is submitted with"
    );
    // `run_schedule_with` publishes the session id before the run finishes, so a
    // failed run still records which transcript to open with `--resume`.
    assert!(
        source.contains("let mut session_id: Option<String> = None;"),
        "the session id must be published before the job runs"
    );
    assert!(
        source.contains("session_id.as_deref()"),
        "both the failed and the ok path must record the session"
    );
    // The safety decision itself, unchanged and still returning an error rather than
    // an empty list: an empty list is `Policy::allow_all()` inside `chat::run_turn`.
    let store = temp_store();
    let schedule = add_job(&store, "scoped", Some("apply"), Some(RULES));
    assert_eq!(super::session_permissions(&schedule).unwrap().len(), 4);
}
