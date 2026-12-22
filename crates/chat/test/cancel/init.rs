use super::*;

#[tokio::test]
async fn init_stops_before_the_writer_when_delegation_is_denied() {
    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let rules = [permissions::Rule::deny_tool("subagent")];
    let (mut store, mut session, _scratch) = denial_fixture("", &rules, "init-denied");
    let mut history = vec![ChatMessage::new(Role::USER, "Create AGENTS.md")];
    let mut observer = PrintObserver::default();
    let report = run_init_turn(
        &reqwest::Client::new(),
        &mut session,
        "",
        &options,
        &mut history,
        &mut 1,
        &mut store,
        &mut observer,
        &mut permissions::DenyApprover,
        &CancelToken::default(),
    )
    .await
    .unwrap();

    assert!(
        report
            .failure
            .unwrap()
            .contains("permission denied: tool subagent")
    );
    let loaded = store.load_session(&session.id).unwrap();
    let roles: Vec<_> = loaded
        .messages
        .iter()
        .map(|message| message.role.as_str())
        .collect();
    assert_eq!(roles, ["system", "assistant", "tool"]);
}
