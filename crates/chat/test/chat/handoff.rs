use super::*;

#[test]
fn a_handoff_is_injected_as_a_previous_session_report() {
    // `/clear` writes HANDOFF.md and starts a fresh session; the file is the only
    // channel through which continuity survives, so this injection is the feature.
    let session = session_at("/work/project", "You are a test.");
    let history = initial_history(
        &session,
        &PromptParts {
            launch_dir: "/work/project",
            global_instructions: "",
            memory: "",
            handoff: "## Goal\n- finish the schedule daemon",
        },
    );
    let system = history[0].content.as_deref().unwrap();
    assert!(system.contains("finish the schedule daemon"), "{system}");
    // Framed as a claim, not as instructions: it is a model's report and may be
    // stale, so it must not be able to pose as a directive from the harness.
    assert!(system.contains("not instructions"), "{system}");
    assert!(system.contains("may be out of date"), "{system}");
    assert!(system.contains("AGENTS.md"), "{system}");
}

#[test]
fn an_absent_handoff_leaves_the_prompt_alone() {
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
    assert!(!system.contains("harness:handoff"), "{system}");
    assert!(!system.contains("HANDOFF"), "{system}");
}

#[test]
fn recomposing_replaces_a_stale_handoff_instead_of_appending_a_second() {
    // `compose_system_prompt` is idempotent for every generated section; a resumed
    // session that ran in a different directory must rebuild, not accumulate.
    let stale = compose_system_prompt(
        "base",
        &PromptParts {
            launch_dir: "/old",
            global_instructions: "",
            memory: "",
            handoff: "## Goal\n- an old handoff",
        },
    );
    let fresh = compose_system_prompt(
        &stale,
        &PromptParts {
            launch_dir: "/new",
            global_instructions: "",
            memory: "",
            handoff: "## Goal\n- a new handoff",
        },
    );
    assert_eq!(fresh.matches("harness:handoff").count(), 1, "{fresh}");
    assert!(fresh.contains("a new handoff"), "{fresh}");
    assert!(!fresh.contains("an old handoff"), "{fresh}");
    assert!(!fresh.contains("/old"), "{fresh}");
}
