use super::*;

#[tokio::test]
async fn repeated_miss_hint_reaches_the_next_request_and_transcript_once() {
    use serde_json::json;
    let args = json!({"pattern":"absent_identifier_39802", "path":"Cargo.toml"});
    let calls: Vec<_> = (0..4)
        .map(|id| {
            json!({
                "id":format!("c{id}"), "type":"function",
                "function":{"name":"grep","arguments":args.to_string()}
            })
        })
        .collect();
    let reply = |message| json!({"choices":[{"message":message}]}).to_string();
    let (url, captured) = serve(
        vec![
            reply(json!({"role":"assistant","tool_calls":calls})),
            reply(json!({"role":"assistant","content":"done"})),
        ],
        "application/json",
    );
    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, mut session, _guard) =
        session_on(chat_protocol::Dialect::OpenAi, &url, &options);
    let (_, messages) = turn(&mut session, &options, &mut store, &url).await;
    let requests = captured.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let marker = "Three identical misses";
    assert_eq!(requests[1].body.to_string().matches(marker).count(), 1);
    let hinted: Vec<_> = messages
        .iter()
        .filter(|m| m.content.as_deref().is_some_and(|s| s.contains(marker)))
        .map(|m| m.tool_call_id.as_deref())
        .collect();
    assert_eq!(hinted, [Some("c2")]);
}

#[tokio::test]
async fn batched_reads_keep_order_and_check_each_target() {
    use serde_json::json;
    let allowed = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
    let denied = concat!(env!("CARGO_MANIFEST_DIR"), "/src/lib.rs");
    let calls = [("allow", allowed), ("deny", denied)].map(|(id, path)| {
        json!({
            "id":id, "type":"function",
            "function":{"name":"read_file","arguments":json!({"path":path}).to_string()}
        })
    });
    let reply = |message| json!({"choices":[{"message":message}]}).to_string();
    let (url, captured) = serve(
        vec![
            reply(json!({"role":"assistant","tool_calls":calls})),
            reply(json!({"role":"assistant","content":"done"})),
        ],
        "application/json",
    );
    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, mut session, _guard) =
        session_on(chat_protocol::Dialect::OpenAi, &url, &options);
    session.cwd = crate::launch_dir();
    session.permissions = vec![
        permissions::Rule::deny_read("**/src/lib.rs"),
        permissions::Rule::allow_read("**/Cargo.toml"),
        permissions::Rule::allow_tool("read_file"),
    ];
    let mut history = vec![ChatMessage::new(Role::SYSTEM, "test instructions")];
    let report = crate::turn::run_turn_with(
        &reqwest::Client::new(),
        &mut session,
        "",
        &options,
        &mut history,
        &mut 1,
        &mut store,
        &mut RecordingObserver::default(),
        &mut permissions::DenyApprover,
        &["read_file".into()],
        &CancelToken::default(),
        Some(crate::subagent::StepCounter::default()),
        None,
    )
    .await
    .unwrap();
    assert!(report.failure.is_none(), "{:?}", report.failure);
    assert_eq!(report.steps, 1, "only the allowed read is executed");
    let summary = report
        .metrics
        .unwrap()
        .summary(&options, std::time::Duration::ZERO);
    assert!(summary.contains("completed requests: 2"), "{summary}");
    assert!(
        summary.contains("tool calls per reply: [2, 0]"),
        "{summary}"
    );
    assert!(summary.contains("notes 0; tool schemas "), "{summary}");
    assert!(summary.contains("(first 0 → last "), "{summary}");
    assert!(!summary.contains("test instructions"));

    let requests = captured.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let follow_up = requests[1].body["messages"].as_array().unwrap();
    let results: Vec<_> = follow_up.iter().filter(|m| m["role"] == "tool").collect();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["tool_call_id"], "allow");
    assert!(
        results[0]["content"]
            .as_str()
            .unwrap()
            .starts_with("[tool result: read_file]"),
        "{results:?}"
    );
    assert_eq!(results[1]["tool_call_id"], "deny");
    assert!(
        results[1]["content"]
            .as_str()
            .unwrap()
            .contains("permission denied")
    );
    let loaded = store.load_session(&session.id).unwrap();
    assert_eq!(
        loaded.messages.iter().filter(|m| m.role == "tool").count(),
        2
    );
}

// ---------------------------------------------------------------- Anthropic
