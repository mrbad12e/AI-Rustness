use super::*;

#[test]
fn the_step_counter_counts_without_a_cap() {
    // Delegation is no longer capped: a long exploration must be able to run
    // past any fixed number of calls. The counter is report metadata only.
    let mut counter = StepCounter::default();
    for _ in 0..200 {
        counter.record();
    }
    assert_eq!(counter.steps(), 200);
}

// ---------------------------------------------------------------- the depth


#[test]
fn depth_counts_nesting_and_is_restored() {
    assert_eq!(current_depth(), 0);
    let inside = deeper(|depth| {
        assert_eq!(depth, 1);
        assert_eq!(current_depth(), 1);
        deeper(|inner| {
            assert_eq!(inner, 2);
            inner
        })
    });
    assert_eq!(inside, 2);
    // Back to zero for the next turn on this thread.
    assert_eq!(current_depth(), 0);
}


#[test]
fn a_panic_still_restores_the_depth() {
    // A panicking sub-agent must not leave the parent looking like a child, or
    // the parent's *next* delegation would be refused as too deep.
    let outcome = std::panic::catch_unwind(|| deeper(|_| panic!("boom")));
    assert!(outcome.is_err());
    assert_eq!(current_depth(), 0);
}


#[test]
fn a_child_may_not_delegate_again() {
    // The tool list a child is offered has no `subagent` in it, which is the real
    // guard; the depth constant is the backstop.
    let tools = tools::subagent_tools(&["subagent", "read_file", "bash"]);
    assert!(!tools.contains(&"subagent"));
    assert!(tools.contains(&"read_file"));
    assert!(tools.contains(&"bash"));
    assert_eq!(MAX_SUBAGENT_DEPTH, 1);
}


