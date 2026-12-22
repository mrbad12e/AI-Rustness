//! The serialized shape of a message, which is the contract every provider and
//! the request cache read.

use crate::{ChatMessage, ContentPart, Role, ToolCall};

#[test]
fn a_text_message_keeps_the_original_wire_shape() {
    let message = ChatMessage::new(Role::USER, "hello");
    let json = serde_json::to_value(&message).unwrap();
    assert_eq!(
        json,
        serde_json::json!({"role": "user", "content": "hello"})
    );
}

#[test]
fn an_empty_content_is_still_omitted() {
    let message = ChatMessage::from_response(Role::ASSISTANT, None, Vec::new());
    let json = serde_json::to_value(&message).unwrap();
    assert_eq!(json, serde_json::json!({"role": "assistant"}));
}

#[test]
fn a_tool_result_carries_its_call_id_and_no_parts() {
    let message = ChatMessage::tool_result("call_1", "[tool result: read_file]\nok");
    let json = serde_json::to_value(&message).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            "role": "tool",
            "content": "[tool result: read_file]\nok",
            "tool_call_id": "call_1"
        })
    );
}

#[test]
fn an_image_message_serializes_content_as_parts() {
    let message = ChatMessage::with_image(Role::USER, "look at this", "image/png", &[1, 2, 3]);
    let json = serde_json::to_value(&message).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            "role": "user",
            "content": [
                {"type": "text", "text": "look at this"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,AQID"}}
            ]
        })
    );
}

#[test]
fn an_image_message_without_a_caption_is_parts_only() {
    let mut message = ChatMessage::new(Role::USER, "");
    message.parts = vec![ContentPart::image("image/png", &[0])];
    let json = serde_json::to_value(&message).unwrap();
    let parts = json["content"]
        .as_array()
        .expect("content is a parts array");
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0]["type"], "image_url");
    // The empty caption must not become a stray text part.
    assert!(parts.iter().all(|part| part["type"] != "text"));
}

#[test]
fn a_tool_call_message_still_serializes_its_calls() {
    let message = ChatMessage::from_response(
        Role::ASSISTANT,
        Some("checking".into()),
        vec![ToolCall::function("call_1", "read_file", "{}")],
    );
    let json = serde_json::to_value(&message).unwrap();
    assert_eq!(json["content"], "checking");
    assert_eq!(json["tool_calls"][0]["function"]["name"], "read_file");
    assert!(json.get("tool_call_id").is_none());
}
