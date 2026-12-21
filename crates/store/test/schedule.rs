//! Tests for scheduled jobs.
//!
//! The important property here is not the plumbing but the refusal: an unattended
//! job that can change the working tree must be asked for explicitly.

use crate::{Kind, Mode, NewSchedule, Store, validate_rules};

fn store() -> Store {
    Store::open_in_memory().unwrap()
}

fn new_schedule<'a>(name: &'a str, mode: Mode, rules_json: &'a str) -> NewSchedule<'a> {
    NewSchedule {
        name,
        task: "review the open TODOs",
        kind: Kind::Task,
        mode,
        cwd: "/work/a",
        every_minutes: 60,
        rules_json,
        first_run_in_minutes: 0,
    }
}

// The real serialized form of `permissions::Rule`: `kind` is the `ActionKind`
// variant name, which is PascalCase. An earlier version of this test used
// lowercase names and passed anyway, because validation only checked "is a JSON
// array" — the set was never actually parseable into rules.
const ALLOW_RULES: &str = r#"[
	{"kind":"ReadFile","pattern":"**","allow":true},
	{"kind":"RunCommand","pattern":"cargo test","allow":true}
]"#;

#[test]
fn propose_mode_needs_no_rules_because_it_cannot_change_anything() {
    let store = store();
    let schedule = store
        .add_schedule(&new_schedule("nightly dream", Mode::Propose, "[]"))
        .expect("propose is safe unattended");
    assert_eq!(schedule.mode, Mode::Propose);
    assert!(schedule.is_safe_unattended());
}

#[test]
fn apply_mode_without_rules_is_refused() {
    // An empty rule set means "unrestricted" in `permissions::Policy`, so allowing
    // this would be an unattended job with full write access to the repository.
    let store = store();
    let error = store
        .add_schedule(&new_schedule("fix everything", Mode::Apply, "[]"))
        .unwrap_err()
        .to_string();
    // The message names the reason (an empty set means unrestricted) and the way out.
    assert!(error.contains("must not be empty"), "{error}");
    assert!(error.contains("unrestricted"), "{error}");
    assert!(error.contains("propose"), "{error}");
    assert!(
        store.list_schedules().unwrap().is_empty(),
        "nothing may be stored"
    );
}

#[test]
fn apply_mode_with_explicit_rules_is_allowed() {
    let store = store();
    let schedule = store
        .add_schedule(&new_schedule("tidy", Mode::Apply, ALLOW_RULES))
        .expect("explicit rules make apply safe");
    assert_eq!(schedule.mode, Mode::Apply);
    assert!(schedule.is_safe_unattended());
}

#[test]
fn malformed_rules_are_refused_and_treated_as_absent() {
    let store = store();
    // Not JSON at all: refused with the parse reason, not the generic "no rules"
    // message, because the user did supply rules and needs to know they were bad.
    let error = store
        .add_schedule(&new_schedule("broken", Mode::Apply, "not json"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("JSON array"), "{error}");
    assert!(error.contains("refusing"), "{error}");

    // JSON that is not an array of rules is also refused for apply.
    let error = store
        .add_schedule(&new_schedule("broken2", Mode::Apply, r#"{"allow":true}"#))
        .unwrap_err()
        .to_string();
    assert!(error.contains("refusing"), "{error}");
}

#[test]
fn a_schedule_needs_a_name_a_task_and_an_interval() {
    let store = store();
    let mut schedule = new_schedule("  ", Mode::Propose, "[]");
    let error = store.add_schedule(&schedule).unwrap_err().to_string();
    assert!(error.contains("needs a name"), "{error}");

    schedule = new_schedule("ok", Mode::Propose, "[]");
    schedule.task = "   ";
    let error = store.add_schedule(&schedule).unwrap_err().to_string();
    assert!(error.contains("needs a task"), "{error}");

    schedule = new_schedule("ok", Mode::Propose, "[]");
    schedule.every_minutes = 0;
    let error = store.add_schedule(&schedule).unwrap_err().to_string();
    assert!(error.contains("at least every minute"), "{error}");
}

#[test]
fn duplicate_names_are_refused() {
    let store = store();
    store
        .add_schedule(&new_schedule("nightly", Mode::Propose, "[]"))
        .unwrap();
    let error = store
        .add_schedule(&new_schedule("nightly", Mode::Propose, "[]"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("already exists"), "{error}");
}

#[test]
fn unknown_mode_is_rejected() {
    let error = Mode::parse("yolo").unwrap_err().to_string();
    assert!(error.contains("unknown mode"), "{error}");
    assert_eq!(Mode::parse("apply").unwrap(), Mode::Apply);
    assert_eq!(Mode::parse("propose").unwrap(), Mode::Propose);
}

#[test]
fn a_job_is_due_immediately_when_first_run_in_minutes_is_zero() {
    let store = store();
    let schedule = store
        .add_schedule(&new_schedule("now", Mode::Propose, "[]"))
        .unwrap();
    let now = store.now_iso().unwrap();
    let due = store.due_schedules(&now).unwrap();
    assert_eq!(due.len(), 1, "{due:?}");
    assert_eq!(due[0].id, schedule.id);
}

#[test]
fn a_future_job_is_not_due() {
    let store = store();
    let mut schedule = new_schedule("later", Mode::Propose, "[]");
    schedule.first_run_in_minutes = 120;
    store.add_schedule(&schedule).unwrap();
    let now = store.now_iso().unwrap();
    assert!(store.due_schedules(&now).unwrap().is_empty());
}

#[test]
fn disabling_a_job_stops_it_being_due() {
    let store = store();
    let schedule = store
        .add_schedule(&new_schedule("toggle", Mode::Propose, "[]"))
        .unwrap();
    store.set_schedule_enabled(&schedule.id, false).unwrap();
    let now = store.now_iso().unwrap();
    assert!(store.due_schedules(&now).unwrap().is_empty());
    store.set_schedule_enabled(&schedule.id, true).unwrap();
    assert_eq!(store.due_schedules(&now).unwrap().len(), 1);
}

#[test]
fn advancing_moves_to_the_next_interval() {
    let store = store();
    let schedule = store
        .add_schedule(&new_schedule("tick", Mode::Propose, "[]"))
        .unwrap();
    let before = schedule.next_run_at.clone();
    store.advance_schedule(&schedule.id).unwrap();
    let after = store.get_schedule(&schedule.id).unwrap().unwrap();
    assert!(
        after.next_run_at > before,
        "{} -> {}",
        before,
        after.next_run_at
    );
    assert!(after.last_run_at.is_some());
    // The interval is preserved, so a 60-minute job stays hourly.
    assert_eq!(after.every_minutes, 60);
    // Not due again straight away.
    let now = store.now_iso().unwrap();
    assert!(store.due_schedules(&now).unwrap().is_empty());
}

#[test]
fn runs_are_recorded_with_their_status_and_output() {
    let store = store();
    let schedule = store
        .add_schedule(&new_schedule("runs", Mode::Propose, "[]"))
        .unwrap();
    let run = store.start_run(&schedule.id).unwrap();
    let running = store.list_runs(&schedule.id, 10).unwrap();
    assert_eq!(running[0].status, "running");
    assert!(running[0].finished_at.is_none());

    store
        .finish_run(
            &run,
            "proposed",
            "three suggestions",
            "",
            "would edit src/main.rs",
            None,
        )
        .unwrap();
    let finished = store.list_runs(&schedule.id, 10).unwrap();
    assert_eq!(finished[0].status, "proposed");
    assert_eq!(finished[0].summary, "three suggestions");
    assert_eq!(finished[0].proposal, "would edit src/main.rs");
    assert!(finished[0].finished_at.is_some());
}

#[test]
fn an_unknown_run_status_is_refused() {
    let store = store();
    let schedule = store
        .add_schedule(&new_schedule("bad status", Mode::Propose, "[]"))
        .unwrap();
    let run = store.start_run(&schedule.id).unwrap();
    let error = store
        .finish_run(&run, "probably fine", "", "", "", None)
        .unwrap_err()
        .to_string();
    assert!(error.contains("unknown run status"), "{error}");
}

#[test]
fn a_crashed_run_stays_visible_instead_of_looking_successful() {
    let store = store();
    let schedule = store
        .add_schedule(&new_schedule("crash", Mode::Propose, "[]"))
        .unwrap();
    store.start_run(&schedule.id).unwrap();
    // Never finished: the process died mid-run.
    let future = store.now_iso().unwrap();
    let stale = store.stale_runs(&future).unwrap();
    assert_eq!(stale.len(), 1);
    assert_eq!(stale[0].status, "running");
}

#[test]
fn deleting_a_job_deletes_its_runs() {
    let store = store();
    let schedule = store
        .add_schedule(&new_schedule("gone", Mode::Propose, "[]"))
        .unwrap();
    let run = store.start_run(&schedule.id).unwrap();
    store.finish_run(&run, "ok", "done", "", "", None).unwrap();

    store.delete_schedule(&schedule.id).unwrap();
    assert!(store.list_runs(&schedule.id, 10).unwrap().is_empty());
    assert!(store.get_schedule(&schedule.id).unwrap().is_none());
}

#[test]
fn dream_is_a_recognized_kind() {
    let store = store();
    let mut schedule = new_schedule("dream nightly", Mode::Propose, "[]");
    schedule.kind = Kind::Dream;
    let stored = store.add_schedule(&schedule).unwrap();
    assert_eq!(stored.kind, Kind::Dream);
    assert_eq!(stored.kind.as_str(), "dream");
}
#[test]
fn validate_rules_accepts_a_real_rule_set() {
    let rules = validate_rules(ALLOW_RULES).expect("a valid set must parse");
    assert_eq!(rules.len(), 2);
    assert_eq!(rules[0].kind, permissions::ActionKind::ReadFile);
    assert_eq!(rules[0].pattern, "**");
    assert!(rules[0].is_allow());
}

#[test]
fn validate_rules_rejects_what_would_not_really_be_a_policy() {
    // Each of these used to be accepted, because validation only asked "is this a
    // JSON array?" rather than "does this deserialize into rules?".
    for (label, json) in [
        ("empty", "[]"),
        ("not json", "not json"),
        ("object not array", r#"{"allow":true}"#),
        (
            "unknown kind",
            r#"[{"kind":"bogus","pattern":"*","allow":true}]"#,
        ),
        (
            "deny only",
            r#"[{"kind":"WriteFile","pattern":"**","allow":false}]"#,
        ),
        (
            "blank pattern",
            r#"[{"kind":"ReadFile","pattern":"  ","allow":true}]"#,
        ),
    ] {
        assert!(
            validate_rules(json).is_err(),
            "{label} should have been rejected: {json}"
        );
    }
}

#[test]
fn stored_rules_deserialize_back_into_the_same_policy() {
    // The point of validating is that the scheduler can rebuild the policy later.
    // If the stored text did not round-trip, an apply job would silently run with
    // the policy default instead of its rules.
    let store = store();
    let schedule = store
        .add_schedule(&new_schedule("round trip", Mode::Apply, ALLOW_RULES))
        .unwrap();
    let rules = validate_rules(&schedule.rules_json).expect("stored rules must parse");
    let policy = permissions::Policy::new().with_rules(rules);
    assert_eq!(
        policy
            .allows(&permissions::Action::read_file("src/main.rs"))
            .unwrap(),
        permissions::Verdict::Allowed
    );
    assert_eq!(
        policy
            .allows(&permissions::Action::write_file("src/main.rs"))
            .unwrap(),
        permissions::Verdict::Denied,
        "a rule set that only allows ReadFile must not allow writes"
    );
}

#[test]
fn an_apply_job_reports_the_parse_error_rather_than_a_generic_one() {
    // Telling the user "no permission rules" when they did pass rules (but one was
    // invalid) sends them looking in the wrong place.
    let store = store();
    let error = store
        .add_schedule(&new_schedule(
            "typo",
            Mode::Apply,
            r#"[{"kind":"ReadFiel","pattern":"**","allow":true}]"#,
        ))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("invalid rule set") || error.contains("rules must be"),
        "{error}"
    );
    assert!(!error.contains("needs an explicit"), "{error}");
}
