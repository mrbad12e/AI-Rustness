use super::*;

#[test]
fn system_prompt_prioritizes_builtin_tools_and_agents_md() {
    let prompt = system_prompt();
    assert!(prompt.contains("AGENTS.md"), "{}", prompt);
    assert!(prompt.contains("built-in tools"), "{}", prompt);
    assert!(prompt.contains("read_file"), "{}", prompt);
    assert!(prompt.contains("bash"), "{}", prompt);
}


#[test]
fn system_prompt_discourages_over_thinking() {
    let prompt = system_prompt();
    assert!(prompt.contains("over-think"), "{}", prompt);
    assert!(prompt.contains("code first"), "{}", prompt);
}


#[test]
fn system_prompt_explains_that_bash_state_does_not_persist() {
    // Observed in ~/.agents/harness.db: bash calls overwhelmingly started with
    // `cd <dir> && ...`, because the model assumed the change carried over to the
    // file tools. The prompt has to state that each call is a fresh shell.
    let prompt = system_prompt();
    assert!(prompt.contains("do not share state"), "{}", prompt);
    assert!(prompt.contains("repo-root-relative"), "{}", prompt);
}


