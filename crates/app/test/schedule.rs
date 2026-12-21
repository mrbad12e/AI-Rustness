//! Tests for the shared `/schedule` support in `crates/app`.
//!
//! The store's own guarantees (an `apply` job without rules is refused, advance
//! semantics, run bookkeeping) are covered in `crates/store` and the flag layer in
//! `test/schedule_cli.rs`. These pin the part that the CLI *and* both front ends
//! now share: one set of defaults, one refusal message, one formatter. The failure
//! they exist to prevent is a job that reads as "safe" in one listing and unsafe in
//! another.

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::schedule::{self, NewJob};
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
        "harness-appsched-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )));
    std::fs::create_dir_all(&*dir).unwrap();
    let store = Store::open(dir.join("s.db")).unwrap();
    ScratchStore { store, dir }
}

const RULES: &str = r#"[
  {"kind":"ReadFile","pattern":"**","allow":true},
  {"kind":"WriteFile","pattern":"crates/**","allow":true}
]"#;

fn job<'a>(name: &'a str) -> NewJob<'a> {
    NewJob {
        name,
        task: None,
        mode: None,
        every_minutes: None,
        rules_json: None,
        cwd: "/tmp/project",
    }
}

#[test]
fn the_defaults_are_the_ones_a_user_who_walks_away_gets() {
    let store = temp_store();
    let created = schedule::create(&store, &job("nightly")).unwrap();
    assert_eq!(created.schedule.mode, store::Mode::Propose);
    assert_eq!(created.schedule.kind, store::Kind::Dream);
    assert_eq!(created.schedule.every_minutes, 24 * 60);
    assert_eq!(created.schedule.cwd, "/tmp/project");
    assert!(created.warnings.is_empty());
    assert!(created.schedule.is_safe_unattended());
}

#[test]
fn an_apply_job_without_rules_is_refused_and_names_both_spellings() {
    // The same rule is enforced in the store, but this message is the one the user
    // reads, so it has to say how to fix it in both front ends.
    let store = temp_store();
    let mut job = job("risky");
    job.mode = Some("apply");
    let error = schedule::create(&store, &job).unwrap_err().to_string();
    assert!(error.contains("explicit rule set"), "{error}");
    assert!(error.contains("/schedule add"), "{error}");
    assert!(error.contains("--schedule-rules"), "{error}");
    assert!(store.list_schedules().unwrap().is_empty());
}

#[test]
fn an_apply_job_with_rules_keeps_them_in_order() {
    let store = temp_store();
    let mut job = job("scoped");
    job.mode = Some("apply");
    job.rules_json = Some(RULES);
    let created = schedule::create(&store, &job).unwrap();
    assert_eq!(created.schedule.mode, store::Mode::Apply);
    let rules = store::validate_rules(&created.schedule.rules_json).unwrap();
    assert_eq!(rules.len(), 2);
    assert_eq!(rules[1].pattern, "crates/**");
    assert!(created.warnings.is_empty());
}

#[test]
fn a_rule_set_given_to_a_propose_job_is_reported_not_silently_dropped() {
    let store = temp_store();
    let mut job = job("proposer");
    job.rules_json = Some(RULES);
    let created = schedule::create(&store, &job).unwrap();
    assert_eq!(created.schedule.rules_json, "[]");
    assert_eq!(created.warnings.len(), 1);
    assert!(
        created.warnings[0].contains("ignored"),
        "{:?}",
        created.warnings
    );
}

#[test]
fn a_task_turns_the_job_into_a_free_form_one() {
    let store = temp_store();
    let mut job = job("review");
    job.task = Some("review the open TODOs");
    job.every_minutes = Some(30);
    let created = schedule::create(&store, &job).unwrap();
    assert_eq!(created.schedule.kind, store::Kind::Task);
    assert_eq!(created.schedule.task, "review the open TODOs");
    assert_eq!(created.schedule.every_minutes, 30);
}

#[test]
fn an_unknown_mode_never_creates_a_job() {
    let store = temp_store();
    let mut job = job("yolo");
    job.mode = Some("yolo");
    let error = schedule::create(&store, &job).unwrap_err().to_string();
    assert!(error.contains("unknown mode"), "{error}");
    assert!(store.list_schedules().unwrap().is_empty());
}

#[test]
fn created_lines_names_the_job_and_says_when_it_is_unsafe() {
    let store = temp_store();
    let created = schedule::create(&store, &job("nightly")).unwrap();
    let lines = schedule::created_lines(&created);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("'nightly'"), "{lines:?}");
    assert!(lines[0].contains("propose"), "{lines:?}");
    assert!(lines[0].contains("1440"), "{lines:?}");

    // An unsafe job cannot be *created* (the store refuses it), but drift can make
    // one unsafe later: a stored rule set that no longer parses must be reported,
    // not silently treated as "no rules, so nothing to check". The report takes a
    // `Schedule` value, so the drifted state can be posed directly.
    let mut drifted = created.schedule.clone();
    drifted.mode = store::Mode::Apply;
    drifted.rules_json = "[]".to_string();
    assert!(!drifted.is_safe_unattended());
    let lines = schedule::created_lines(&schedule::Created {
        schedule: drifted,
        warnings: Vec::new(),
    });
    assert!(
        lines.iter().any(|line| line.contains("refused")),
        "the report must flag an unsafe job: {lines:?}"
    );
}

#[test]
fn find_is_exact_and_a_miss_names_the_listing() {
    let store = temp_store();
    schedule::create(&store, &job("nightly")).unwrap();
    assert_eq!(schedule::find(&store, "nightly").unwrap().name, "nightly");
    let error = schedule::find(&store, "night").unwrap_err().to_string();
    assert!(error.contains("no schedule named"), "{error}");
    assert!(error.contains("/schedule list"), "{error}");
    assert!(error.contains("--schedules"), "{error}");
}

#[test]
fn an_empty_listing_explains_both_ways_to_add_one() {
    let store = temp_store();
    let lines = schedule::report_lines(&store).unwrap();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains("/schedule add"), "{lines:?}");
    assert!(lines[0].contains("--schedule-add"), "{lines:?}");
}

#[test]
fn the_listing_shows_the_last_three_runs_and_no_more() {
    let store = temp_store();
    let created = schedule::create(&store, &job("nightly")).unwrap();
    for index in 0..5 {
        let run_id = store.start_run(&created.schedule.id).unwrap();
        store
            .finish_run(&run_id, "ok", &format!("run {index}"), "", "", None)
            .unwrap();
    }
    let lines = schedule::report_lines(&store).unwrap();
    let run_lines: Vec<_> = lines
        .iter()
        .filter(|line| line.starts_with("    "))
        .collect();
    assert_eq!(run_lines.len(), 3, "{lines:?}");
}

#[test]
fn a_proposal_is_visible_in_the_listing_rather_than_looking_like_nothing_happened() {
    // A propose job's whole product is the proposal. If the listing showed only the
    // summary, every unattended run would read as "it did nothing".
    let store = temp_store();
    let created = schedule::create(&store, &job("proposer")).unwrap();
    let run_id = store.start_run(&created.schedule.id).unwrap();
    store
        .finish_run(
            &run_id,
            "proposed",
            "proposed changes",
            "",
            "rename foo to bar in two places",
            None,
        )
        .unwrap();
    let lines = schedule::report_lines(&store).unwrap();
    assert!(
        lines.iter().any(|line| line.contains("rename foo to bar")),
        "{lines:?}"
    );
}

#[test]
fn the_log_prints_the_whole_record_not_one_clipped_line() {
    let store = temp_store();
    let mut job = job("scoped");
    job.mode = Some("apply");
    job.rules_json = Some(RULES);
    let created = schedule::create(&store, &job).unwrap();
    let run_id = store.start_run(&created.schedule.id).unwrap();
    store
        .finish_run(
            &run_id,
            "failed",
            "",
            "first line of the failure\nsecond line of the failure",
            "",
            Some("0123456789abcdef"),
        )
        .unwrap();

    let lines = schedule::log_lines(&store, &created.schedule, 5).unwrap();
    let text = lines.join("\n");
    assert!(text.contains("second line of the failure"), "{text}");
    assert!(
        text.contains("crates/**"),
        "the rules are part of the record: {text}"
    );
    assert!(text.contains("01234567"), "{text}");
    // The run id is shortened but the summary is not clipped to one line.
    assert_eq!(
        lines.iter().filter(|line| line.contains("error:")).count(),
        2,
        "{text}"
    );
}

#[test]
fn the_log_says_so_when_a_job_has_never_run() {
    let store = temp_store();
    let created = schedule::create(&store, &job("new")).unwrap();
    let lines = schedule::log_lines(&store, &created.schedule, 5).unwrap();
    assert!(
        lines.iter().any(|line| line.contains("no runs recorded")),
        "{lines:?}"
    );
}

#[test]
fn a_rule_file_is_re_serialized_so_a_typo_cannot_create_an_inert_policy() {
    let scratch =
        Scratch(std::env::temp_dir().join(format!("harness-apprules-{}", std::process::id())));
    std::fs::create_dir_all(&*scratch).unwrap();
    let good = scratch.join("good.json");
    std::fs::write(&good, RULES).unwrap();
    let stored = schedule::load_rule_file(&good).unwrap();
    // Re-serialized, and still a policy when it comes back.
    assert_eq!(store::validate_rules(&stored).unwrap().len(), 2);
    // Comments or trailing commas may not survive, but the values must.
    assert!(!stored.contains('\n'));

    let bad = scratch.join("bad.json");
    std::fs::write(&bad, r#"[{"kind":"read","pattern":"**","allow":true}]"#).unwrap();
    let error = schedule::load_rule_file(&bad).unwrap_err().to_string();
    assert!(error.contains("invalid rule set in"), "{error}");
    assert!(error.contains("ReadFile"), "{error}");
    // The store's own reason has to survive: "no allow rule" is actionable in a way
    // that a restatement of the format is not.
    assert!(error.contains("RunCommand"), "{error}");

    let missing = scratch.join("nope.json");
    let error = schedule::load_rule_file(&missing).unwrap_err().to_string();
    assert!(error.contains("reading rules from"), "{error}");

    // A deny-only set is *valid JSON with valid kinds* and still refused, and the
    // reason a user needs is the store's, not a restatement of the format. This is
    // the case a bare "invalid rule set" used to hide.
    let deny_only = scratch.join("deny.json");
    std::fs::write(
        &deny_only,
        r#"[{"kind":"WriteFile","pattern":"**","allow":false}]"#,
    )
    .unwrap();
    let error = schedule::load_rule_file(&deny_only)
        .unwrap_err()
        .to_string();
    assert!(error.contains("no allow rule"), "{error}");

    // An empty set is refused for the same reason: it means unrestricted.
    let empty = scratch.join("empty.json");
    std::fs::write(&empty, "[]").unwrap();
    let error = schedule::load_rule_file(&empty).unwrap_err().to_string();
    assert!(error.contains("must not be empty"), "{error}");
}
