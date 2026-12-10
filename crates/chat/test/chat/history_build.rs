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


