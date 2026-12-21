use super::*;

#[test]
fn a_promote_from_a_plan_lands_in_the_named_scope() {
    let dir = project();
    let memory = memory_for(&dir);
    let orientation = memorize::orient(&memory);
    let plan = memorize::parse_plan(
        "PROMOTE gotcha | global | crates/tools | the one-liner | the detailed body\n",
        &orientation,
    );
    let dir2 = project();
    let store = store::Store::open(dir2.join("p.db")).unwrap();
    let applied = memorize::apply(&store, &memory, &plan).unwrap();
    assert_eq!(applied.promoted, 1, "{applied:?}");
    let entries = memory.all();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].scope, "global");
    assert_eq!(entries[0].summary, "the one-liner");
    assert_eq!(entries[0].body, "the detailed body");
    assert_eq!(entries[0].subject, "crates/tools");
}

#[test]
fn a_plan_detects_a_noop_and_says_nothing_changed() {
    let dir = project();
    let memory = memory_for(&dir);
    memory.add("project", "fact", "a fact", "", None).unwrap();
    let orientation = memorize::orient(&memory);
    let plan = Plan::keep_all(&orientation);
    assert!(
        plan.verdicts
            .iter()
            .all(|verdict| matches!(verdict, Verdict::Keep { .. }))
    );
    let lines = memorize::plan_lines(&plan, &orientation);
    assert!(lines[0].contains("1 entry"), "{lines:?}");
    assert!(lines[1].contains("keep"), "{lines:?}");
}

#[test]
fn the_report_counts_every_outcome_and_names_failures() {
    let applied = memorize::Applied {
        kept: 3,
        rewritten: 1,
        merged: 2,
        promoted: 1,
        retired: 4,
        retagged: 1,
        failed: vec!["an-id: no such entry".to_string()],
    };
    let lines = memorize::report_lines(&applied);
    assert!(lines[0].contains("1 rewritten"), "{lines:?}");
    assert!(lines[0].contains("2 merged"), "{lines:?}");
    assert!(lines[0].contains("4 retired"), "{lines:?}");
    assert!(
        lines[1].contains("1 decision(s) could not be applied"),
        "{lines:?}"
    );
    assert!(lines[2].contains("an-id"), "{lines:?}");
    assert_eq!(applied.changed(), 9);
}
