//! Validation tests: malformed IDs and oversized payloads are rejected.

use super::*;

fn base_message() -> NewMessage {
    NewMessage {
        message_id: MessageId::new_v7().unwrap(),
        run_id: RunId::new_v7().unwrap(),
        task_id: None,
        worker_id: None,
        attempt_id: None,
        kind: MessageKind::Message,
        recipient: Recipient::new(RecipientKind::Orchestrator, "o-1").unwrap(),
        correlation_id: None,
        payload: serde_json::json!({"text": "hello"}),
    }
}

#[test]
fn valid_message_passes_validation() {
    let message = base_message();
    assert!(validate_message(&message).is_ok());
}

#[test]
fn non_object_payload_is_rejected() {
    let mut message = base_message();
    message.payload = serde_json::json!("just a string");
    assert!(validate_message(&message).is_err());

    let mut message = base_message();
    message.payload = serde_json::json!([1, 2, 3]);
    assert!(validate_message(&message).is_err());
}

#[test]
fn oversized_payload_is_rejected() {
    let mut message = base_message();
    let mut giant = String::new();
    giant.push_str(&"x".repeat(MAX_PAYLOAD_BYTES + 1));
    message.payload = serde_json::json!({"text": giant});
    assert!(validate_message(&message).is_err());

    // Well under the cap is allowed.
    let mut message = base_message();
    let mut moderate = String::new();
    moderate.push_str(&"x".repeat(100));
    message.payload = serde_json::json!({"text": moderate});
    assert!(validate_message(&message).is_ok());
}
