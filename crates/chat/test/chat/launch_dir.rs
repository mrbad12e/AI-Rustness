use super::*;

#[test]
fn launch_dir_note_is_appended_and_idempotent() {
    let once = with_launch_dir("You are a test.", "/work/project");
    assert!(once.starts_with("You are a test."), "{}", once);
    assert!(once.contains("/work/project"), "{}", once);
    // Re-applying must replace the note instead of stacking a second copy, so a
    // resumed session that rebuilds history does not grow the prompt each time.
    let twice = with_launch_dir(&once, "/work/project");
    assert_eq!(once, twice);
    assert_eq!(twice.matches("harness:launch-dir").count(), 1, "{}", twice);
}

#[test]
fn launch_dir_note_rewrites_a_stale_directory() {
    // `--resume` from another directory: the note must describe where the tools
    // actually resolve paths, never the directory the session was created in.
    let stale = with_launch_dir("You are a test.", "/old/place");
    let fresh = with_launch_dir(&stale, "/new/place");
    assert!(fresh.contains("/new/place"), "{}", fresh);
    assert!(!fresh.contains("/old/place"), "{}", fresh);
}

#[test]
fn launch_dir_note_is_omitted_without_a_directory() {
    assert_eq!(with_launch_dir("You are a test.", ""), "You are a test.");
}

#[test]
fn initial_history_carries_the_launch_dir_note() {
    let session = session_at("/work/project", "You are a test.");
    let history = initial_history(
        &session,
        &PromptParts {
            launch_dir: "/work/project",
            global_instructions: "",
            memory: "",
            handoff: "",
        },
    );
    let system = history[0].content.as_deref().unwrap();
    assert!(system.contains("/work/project"), "{}", system);
}

#[test]
fn resumed_history_replaces_a_disagreeing_stored_note() {
    // A stored system row can hold a note from another directory (an old prompt,
    // or a session resumed elsewhere). The rebuilt history must not trust it.
    let session = session_at("/new/place", "You are a test.");
    let stale = with_launch_dir("You are a test.", "/old/place");
    let messages = vec![stored(0, "system", Some(&stale))];
    let (history, _) = history_from_session(
        &session,
        &messages,
        &PromptParts {
            launch_dir: "/new/place",
            global_instructions: "",
            memory: "",
            handoff: "",
        },
    )
    .unwrap();
    let system = history[0].content.as_deref().unwrap();
    assert!(!system.contains("/old/place"), "{}", system);
    assert_eq!(
        system.matches("harness:launch-dir").count(),
        1,
        "{}",
        system
    );
}
