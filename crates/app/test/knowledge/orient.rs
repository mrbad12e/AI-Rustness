use super::*;

#[test]
fn orient_reports_the_budget_it_is_measuring_against() {
    let dir = project();
    let memory = memory_for(&dir);
    memory
        .add("project", "fact", "a fact", "", None)
        .unwrap();
    let orientation = memorize::orient(&memory);
    assert_eq!(orientation.entries.len(), 1);
    assert_eq!(orientation.budget, store::MEMORY_INJECT_MAX_CHARS);
    assert!(orientation.within_budget());
    assert!(orientation.block_chars > 0);
}


#[test]
fn orient_over_budget_says_so() {
    // Entries that do not fit are silently dropped by the renderer, so the plan
    // prompt has to say the set is already over: that is the condition the pass
    // exists to fix.
    let dir = project();
    let memory = memory_for(&dir);
    for index in 0..40 {
        memory
            .add_full(
                "project",
                "fact",
                &format!("body {index}"),
                "",
                None,
                &format!("a deliberately long summary {index} {}", "y".repeat(100)),
            )
            .unwrap();
    }
    let orientation = memorize::orient(&memory);
    assert!(!orientation.within_budget(), "{orientation:?}");
    let prompt = memorize::build_prompt(
        "tidy up",
        &orientation,
        &memorize::Signal::default(),
    );
    assert!(prompt.contains("OVER BUDGET"), "{prompt}");
}


