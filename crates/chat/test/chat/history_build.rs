use super::*;

fn asset(mime: &str, name: &str, data: Option<Vec<u8>>) -> store::StoredAsset {
    store::StoredAsset {
        asset: store::AssetRef {
            sha256: "0".repeat(64),
            mime: mime.to_string(),
            name: name.to_string(),
            bytes: data.as_ref().map(|bytes| bytes.len() as u64).unwrap_or(0),
        },
        data,
    }
}

#[test]
fn a_stored_image_replays_as_parts_not_as_text() {
    let mut user = stored(1, "user", Some("[image: shot.png]"));
    user.assets = vec![asset("image/png", "shot.png", Some(vec![1, 2, 3]))];

    let (history, _) = history_from_stored(&[stored(0, "system", Some("sys")), user]).unwrap();
    assert!(history[1].has_images());
    assert_eq!(history[1].content.as_deref(), Some("[image: shot.png]"));
}

#[test]
fn a_missing_asset_replays_as_a_placeholder_instead_of_failing() {
    let mut user = stored(1, "user", Some("look"));
    user.assets = vec![asset("image/png", "gone.png", None)];

    let (history, _) = history_from_stored(&[stored(0, "system", Some("sys")), user]).unwrap();
    assert!(!history[1].has_images());
    assert_eq!(history[1].parts.len(), 1);
    let json = serde_json::to_string(&history[1]).unwrap();
    assert!(json.contains("image unavailable: gone.png"), "{json}");
}

#[test]
fn stored_history_replays_tool_calls_and_drops_reasoning() {
    let calls = r#"[{"id":"c1","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"x\"}"}}]"#;

    let mut assistant = stored(2, "assistant", Some("checking"));
    assistant.tool_calls_json = Some(calls.to_string());
    assistant.reasoning_content = Some("hidden chain of thought".to_string());

    let messages = vec![
        stored(0, "system", Some("sys")),
        stored(1, "user", Some("hi")),
        assistant,
        StoredMessage {
            seq: 3,
            role: "tool".to_string(),
            content: Some("[tool result: read_file]\nok".to_string()),
            reasoning_content: None,
            tool_calls_json: None,
            tool_call_id: Some("c1".to_string()),
            tool_name: Some("read_file".to_string()),
            is_error: false,
            assets: Vec::new(),
        },
    ];

    let (history, next_seq) = history_from_stored(&messages).unwrap();
    assert_eq!(next_seq, 4);
    assert_eq!(history.len(), 4);
    assert_eq!(history[2].tool_calls.as_ref().unwrap()[0].id, "c1");
    assert_eq!(history[3].tool_call_id.as_deref(), Some("c1"));
    // ChatMessage has no reasoning field, so it cannot be replayed.
    assert_eq!(history[2].content.as_deref(), Some("checking"));
}

fn tool_result(seq: i64, id: &str, content: &str) -> StoredMessage {
    StoredMessage {
        seq,
        role: "tool".to_string(),
        content: Some(content.to_string()),
        reasoning_content: None,
        tool_calls_json: None,
        tool_call_id: Some(id.to_string()),
        tool_name: None,
        is_error: true,
        assets: Vec::new(),
    }
}

#[test]
fn a_nameless_tool_call_and_its_result_are_not_replayed() {
    // This is the shape a provider rejected with `400 ... tool_calls.0.function.name
    // expected a non-empty string`, which made the session impossible to resume.
    // The phantom was stored by an earlier build; replay must simply omit it.
    let calls = r#"[
        {"id":"call_0","type":"function","function":{"name":"","arguments":""}},
        {"id":"c2","type":"function","function":{"name":"todo_add","arguments":"{\"title\":\"x\"}"}}
    ]"#;
    let mut assistant = stored(2, "assistant", Some("working"));
    assistant.tool_calls_json = Some(calls.to_string());

    let messages = vec![
        stored(0, "system", Some("sys")),
        stored(1, "user", Some("go")),
        assistant,
        tool_result(3, "call_0", "[tool error: ]\nunknown tool: "),
        tool_result(4, "c2", "[tool result: todo_add]\nAdded"),
        stored(5, "user", Some("continue")),
    ];

    let (history, next_seq) = history_from_stored(&messages).unwrap();
    assert_eq!(next_seq, 6);
    // The phantom and its answer are gone; the real call, its result, and both
    // user turns survive in order.
    let calls = history[2].tool_calls.as_ref().expect("the real call");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id, "c2");
    assert_eq!(calls[0].function.name, "todo_add");
    assert_eq!(history.len(), 5);
    assert_eq!(history[3].tool_call_id.as_deref(), Some("c2"));
    assert_eq!(history[4].content.as_deref(), Some("continue"));
}

#[test]
fn a_turn_holding_only_a_nameless_call_keeps_its_text_and_no_call_list() {
    // An empty `tool_calls: []` array is invalid on the wire too, so the assistant
    // turn degrades to an ordinary message instead of an empty one.
    let mut assistant = stored(2, "assistant", Some("I will look into it."));
    assistant.tool_calls_json = Some(
        r#"[{"id":"call_0","type":"function","function":{"name":"  ","arguments":""}}]"#
            .to_string(),
    );

    let messages = vec![
        stored(0, "system", Some("sys")),
        stored(1, "user", Some("go")),
        assistant,
        tool_result(3, "call_0", "[tool error: ]\nunknown tool: "),
    ];

    let (history, _) = history_from_stored(&messages).unwrap();
    assert_eq!(history.len(), 3);
    assert!(history[2].tool_calls.is_none());
    assert_eq!(history[2].content.as_deref(), Some("I will look into it."));
}


