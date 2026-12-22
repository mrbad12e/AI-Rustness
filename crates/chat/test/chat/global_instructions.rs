use super::*;

#[test]
fn global_instructions_are_injected_as_administrator_instructions() {
    let session = session_at("/work/project", "You are a test.");
    let history = initial_history(
        &session,
        &PromptParts {
            launch_dir: "/work/project",
            global_instructions: "Use the memory tools before searching files.",
            memory: "",
            handoff: "",
        },
    );
    let system = history[0].content.as_deref().unwrap();
    assert!(
        system.contains("Use the memory tools before searching files."),
        "{system}"
    );
    assert!(system.contains("harness:global-instructions"), "{system}");
    assert!(system.contains("machine-wide instructions"), "{system}");
}

#[test]
fn absent_global_instructions_leave_the_prompt_alone() {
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
    assert!(!system.contains("harness:global-instructions"), "{system}");
}

#[test]
fn recomposing_replaces_stale_global_instructions() {
    let stale = compose_system_prompt(
        "base",
        &PromptParts {
            launch_dir: "/old",
            global_instructions: "old machine rule",
            memory: "",
            handoff: "",
        },
    );
    let fresh = compose_system_prompt(
        &stale,
        &PromptParts {
            launch_dir: "/new",
            global_instructions: "new machine rule",
            memory: "",
            handoff: "",
        },
    );
    assert_eq!(
        fresh.matches("harness:global-instructions").count(),
        1,
        "{fresh}"
    );
    assert!(fresh.contains("new machine rule"), "{fresh}");
    assert!(!fresh.contains("old machine rule"), "{fresh}");
}
