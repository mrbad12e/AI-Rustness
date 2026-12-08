use super::*;

/// A denied tool that the model asks for twice costs one refusal, not two.
#[tokio::test]
async fn a_denied_call_that_repeats_still_leaves_the_transcript_valid() {
    // The bug this pins: a refusal used to be worded like a transient error, so
    // the model re-asked. Each re-ask is a full request, and a real delegation
    // burned four in three seconds before the burst tripped the provider's rate
    // limit. The turn must still finish, and — the part that is easy to get
    // wrong — the second refusal must still be pushed to history, because the
    // assistant message carrying `b2` is already there and a provider rejects a
    // tool call with no matching result.
    let (base_url, hits) = serve_denied_then_denied_again();

    // A rule list that denies `bash` outright. Not an empty list: empty means
    // unrestricted, which is the opposite of what this test needs.
    let rules = permissions::Rule::deny_tool("bash");
    let (mut store, mut session, _cleanup) =
        denial_fixture(&base_url, std::slice::from_ref(&rules), "denied");

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let mut history = vec![ChatMessage {
        role: "user".to_string(),
        content: Some("go".to_string()),
        tool_call_id: None,
        tool_calls: None,
    }];
    let mut next_seq = 1;
    let cancel = CancelToken::default();
    let mut observer = RecordingObserver::default();
    let mut approver = permissions::DenyApprover;
    let report = run_turn(
        &reqwest::Client::new(),
        &mut session,
        "",
        &options,
        &mut history,
        &mut next_seq,
        &mut store,
        &mut observer,
        &mut approver,
        &Steering::default(),
        &cancel,
    )
    .await
    .expect("a denied tool is not a turn-level error");

    assert!(report.failure.is_none(), "{:?}", report.failure);
    assert_eq!(
        hits.load(std::sync::atomic::Ordering::SeqCst),
        3,
        "three rounds: two tool rounds and the answer"
    );

    // Both calls are answered in the store, and both refusals say the decision
    // is final. The second is worded as a repeat.
    let loaded = store.load_session(&session.id).unwrap();
    let tool_rows: Vec<_> = loaded
        .messages
        .iter()
        .filter(|message| message.role == "tool")
        .collect();
    let answered: Vec<&str> = tool_rows
        .iter()
        .filter_map(|message| message.tool_call_id.as_deref())
        .collect();
    assert_eq!(answered, vec!["b1", "b2"], "both calls need a result row");
    let first = tool_rows[0].content.as_deref().unwrap();
    let second = tool_rows[1].content.as_deref().unwrap();
    assert!(first.contains("not a transient failure"), "{first}");
    assert!(second.contains("already refused this turn"), "{second}");

    // History must be balanced: every assistant tool call has a tool reply.
    for (index, message) in history.iter().enumerate() {
        if let Some(calls) = &message.tool_calls {
            for call in calls {
                let answered = history
                    .iter()
                    .any(|reply| reply.tool_call_id.as_deref() == Some(call.id.as_str()));
                assert!(
                    answered,
                    "tool call {} at history[{index}] has no reply",
                    call.id
                );
            }
        }
    }
}


/// A denial the *user* made is not the same as one the policy made.
///
/// `Approval::Deny` answers this one prompt, and an approval timeout may just be
/// a UI that is slow or absent — neither proves that asking again would fail. So
/// they are deliberately not remembered: a repeat is explained again in full,
/// which is what keeps a timeout recoverable at all.
#[tokio::test]
async fn a_user_denial_is_not_remembered_as_a_policy_refusal() {
    let (base_url, hits) = serve_denied_twice_then_ok("bash", r#"{"command":"ls"}"#);
    // An `ask` rule pair: the policy refuses neither axis, so the approver is
    // asked. Both are needed — `bash` is gated by the tool axis *and* by
    // `allows_bash`, and a rule for only one leaves the other to the default
    // (which is to deny without ever prompting). The command string is matched
    // exactly, which is why `bash` is used here rather than a path tool whose
    // target defaults to the cwd.
    let rules = [
        permissions::Rule::ask_tool("bash"),
        permissions::Rule::ask_command("ls"),
    ];
    let (mut store, mut session, _cleanup) =
        denial_fixture(&base_url, &rules, "userdeny");

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let mut history = vec![ChatMessage {
        role: "user".to_string(),
        content: Some("go".to_string()),
        tool_call_id: None,
        tool_calls: None,
    }];
    let mut next_seq = 1;
    let cancel = CancelToken::default();
    let mut observer = RecordingObserver::default();
    let mut approver = permissions::DenyApprover;
    run_turn(
        &reqwest::Client::new(),
        &mut session,
        "",
        &options,
        &mut history,
        &mut next_seq,
        &mut store,
        &mut observer,
        &mut approver,
        &Steering::default(),
        &cancel,
    )
    .await
    .expect("a user denial is not a turn-level error");

    assert_eq!(
        hits.load(std::sync::atomic::Ordering::SeqCst),
        3,
        "the repeated call must still reach the approver"
    );
    let loaded = store.load_session(&session.id).unwrap();
    let tool_rows: Vec<_> = loaded
        .messages
        .iter()
        .filter(|message| message.role == "tool")
        .collect();
    // Both refusals are the *user* denial wording, not the "already refused"
    // shortcut, because remembered refusals belong to the policy alone.
    for row in &tool_rows {
        let text = row.content.as_deref().unwrap_or_default();
        assert!(
            text.contains("denied by the user"),
            "expected a user denial, got: {text}"
        );
        assert!(
            !text.contains("already refused this turn"),
            "a user denial must not be remembered: {text}"
        );
    }
}


