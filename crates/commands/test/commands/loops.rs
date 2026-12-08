use super::*;

#[test]
fn loop_command_parses_an_optional_iteration_cap() {
    assert_eq!(
        Command::parse("/loop fix the failing tests"),
        Some(Command::Loop(LoopRequest {
            task: "fix the failing tests".to_string(),
            max_iterations: DEFAULT_LOOP_ITERATIONS,
        }))
    );
    assert_eq!(
        Command::parse("/loop 3 fix the failing tests"),
        Some(Command::Loop(LoopRequest {
            task: "fix the failing tests".to_string(),
            max_iterations: 3,
        }))
    );
    // A number with no task is still parsed, so `handle` can print the usage
    // instead of treating "3" as a task nobody wants looped.
    assert_eq!(
        Command::parse("/loop 3"),
        Some(Command::Loop(LoopRequest {
            task: String::new(),
            max_iterations: 3,
        }))
    );
    // A task that starts with a number-and-letters token is not a cap.
    assert_eq!(
        Command::parse("/loop 3x flaky tests"),
        Some(Command::Loop(LoopRequest {
            task: "3x flaky tests".to_string(),
            max_iterations: DEFAULT_LOOP_ITERATIONS,
        }))
    );
    // The cap is clamped on both ends: zero would run no turn at all, and an
    // unbounded number could issue model requests unattended for hours.
    assert_eq!(
        Command::parse("/loop 0 do it").map(|command| match command {
            Command::Loop(request) => request.max_iterations,
            _ => panic!("expected /loop"),
        }),
        Some(1)
    );
    assert_eq!(
        Command::parse(&format!("/loop {} do it", MAX_LOOP_ITERATIONS + 99)).map(|command| {
            match command {
                Command::Loop(request) => request.max_iterations,
                _ => panic!("expected /loop"),
            }
        }),
        Some(MAX_LOOP_ITERATIONS)
    );
}


#[test]
fn loop_done_only_counts_on_the_last_line() {
    assert!(loop_is_done("All tests pass.\nLOOP_DONE"));
    // Models decorate markers with Markdown even when asked not to.
    assert!(loop_is_done("finished\n  **LOOP_DONE**  "));
    assert!(loop_is_done("`LOOP_DONE`"));
    // A plan that quotes the instruction must not end the run immediately.
    assert!(!loop_is_done(
        "I will finish with LOOP_DONE.\nThen I will run the tests."
    ));
    assert!(!loop_is_done("LOOP_DONE means finished"));
    assert!(!loop_is_done(""));
}


#[test]
fn loop_stuck_ignores_whitespace_and_case() {
    assert!(loop_is_stuck(Some("Still working."), "  still   WORKING. "));
    assert!(!loop_is_stuck(Some("Still working."), "Now the tests pass."));
    // The first answer has nothing to compare against.
    assert!(!loop_is_stuck(None, "Still working."));
}


#[test]
fn loop_continuation_names_the_iteration_and_the_marker() {
    let text = loop_continuation(2, 5);
    assert!(text.contains("[loop 2/5]"), "{text}");
    assert!(text.contains(LOOP_DONE), "{text}");
}


#[test]
fn loop_requires_a_task_and_reaches_the_binary() {
    let (mut store, session, path) = temp_store_and_session();
    let mut options = SessionOptions::default();
    let history = Vec::new();

    // A bare `/loop` or a cap with no task is a usage error, not an empty turn.
    assert_eq!(
        handle("/loop", &mut options, &mut store, &session, &history).unwrap(),
        Handled::Done
    );
    assert_eq!(
        handle("/loop 3", &mut options, &mut store, &session, &history).unwrap(),
        Handled::Done
    );

    let request = LoopRequest {
        task: "make the build pass".to_string(),
        max_iterations: 4,
    };
    assert_eq!(
        handle("/loop 4 make the build pass", &mut options, &mut store, &session, &history)
            .unwrap(),
        Handled::Loop(request)
    );

    drop(store);
    remove_db(&path);
}


