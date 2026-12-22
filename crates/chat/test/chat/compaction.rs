use super::*;

#[test]
fn resumed_history_replays_the_compaction_summary() {
    let session = store::Session {
        id: "s".to_string(),
        title: String::new(),
        provider: "test".to_string(),
        base_url: "http://localhost/v1".to_string(),
        dialect: "openai".to_string(),
        model: "model-a".to_string(),
        cwd: "/tmp".to_string(),
        system_prompt: "You are a test.".to_string(),
        options_json: "{}".to_string(),
        context_summary: "the user asked an old question".to_string(),
        compacted_until: 2,
        context_window: 0,
        permissions: vec![],
        sandbox_grants: vec![],
        parent_id: String::new(),
        agent: String::new(),
        created_at: String::new(),
        updated_at: String::new(),
    };
    let messages = vec![
        stored(0, "system", Some("You are a test.")),
        stored(3, "user", Some("new question")),
    ];

    let (history, next_seq) = history_from_session(
        &session,
        &messages,
        &PromptParts {
            launch_dir: "/tmp",
            global_instructions: "",
            memory: "",
            handoff: "",
        },
    )
    .unwrap();

    assert_eq!(next_seq, 4);
    assert_eq!(history.len(), 3);
    // The stored prompt is kept; the generated note is appended after it.
    assert!(
        history[0]
            .content
            .as_deref()
            .unwrap()
            .starts_with("You are a test."),
        "{:?}",
        history[0].content
    );
    assert!(
        history[1]
            .content
            .as_deref()
            .unwrap()
            .contains("the user asked an old question")
    );
    assert_eq!(history[2].content.as_deref(), Some("new question"));
}
