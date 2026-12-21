//! Tests for the ACP domain types: ID newtypes, actor/recipient, message kinds,
//! and serde round-trips.

use super::*;

#[test]
fn id_newtypes_construct_and_round_trip_through_serde() {
    let run_id = RunId::new_v7().unwrap();
    let task_id = TaskId::new_v7().unwrap();
    let worker_id = WorkerId::new_v7().unwrap();
    let attempt_id = AttemptId::new_v7().unwrap();
    let message_id = MessageId::new_v7().unwrap();
    let correlation_id = CorrelationId::new_v7().unwrap();

    // IDs carry their text and serialize as a single string.
    let json = serde_json::to_string(&run_id).unwrap();
    assert_eq!(json, format!("\"{}\"", run_id.as_str()));
    let back: RunId = serde_json::from_str(&json).unwrap();
    assert_eq!(back, run_id);

    for id in [
        task_id.as_str(),
        worker_id.as_str(),
        attempt_id.as_str(),
        message_id.as_str(),
        correlation_id.as_str(),
    ] {
        assert!(!id.is_empty());
    }
}

#[test]
fn id_newtypes_reject_empty_strings() {
    assert!(RunId::new("").is_err());
    assert!(TaskId::new("").is_err());
    assert!(WorkerId::new("").is_err());
    assert!(AttemptId::new("").is_err());
    assert!(MessageId::new("").is_err());
    assert!(CorrelationId::new("").is_err());
}

#[test]
fn actor_and_recipient_round_trip() {
    let actor = Actor::new(ActorKind::Worker, "w-1").unwrap();
    let recipient = Recipient::new(RecipientKind::Orchestrator, "o-1").unwrap();

    let actor_json = serde_json::to_string(&actor).unwrap();
    let actor_back: Actor = serde_json::from_str(&actor_json).unwrap();
    assert_eq!(actor_back, actor);

    let recipient_json = serde_json::to_string(&recipient).unwrap();
    let recipient_back: Recipient = serde_json::from_str(&recipient_json).unwrap();
    assert_eq!(recipient_back, recipient);

    assert_eq!(format!("{}", actor.kind), "worker");
    assert_eq!(format!("{}", recipient.kind), "orchestrator");
}

#[test]
fn actor_and_recipient_reject_empty_ids() {
    assert!(Actor::new(ActorKind::System, "").is_err());
    assert!(Recipient::new(RecipientKind::User, "").is_err());
}

#[test]
fn all_message_kinds_serialize_and_parse() {
    let kinds = [
        MessageKind::TaskAssignment,
        MessageKind::Status,
        MessageKind::Message,
        MessageKind::Question,
        MessageKind::ArtifactProposal,
        MessageKind::Checkpoint,
        MessageKind::Result,
        MessageKind::CancelRequest,
        MessageKind::Receipt,
    ];
    for kind in kinds {
        let json = serde_json::to_string(&kind).unwrap();
        let back: MessageKind = serde_json::from_str(&json).unwrap();
        assert_eq!(back, kind);
        assert_eq!(json, format!("\"{kind}\""));
    }

    assert!("nonsense".parse::<MessageKind>().is_err());
}

#[test]
fn actor_kind_and_recipient_kind_parse() {
    assert_eq!("worker".parse::<ActorKind>().unwrap(), ActorKind::Worker);
    assert_eq!(
        "orchestrator".parse::<ActorKind>().unwrap(),
        ActorKind::Orchestrator
    );
    assert_eq!(
        "coordinator".parse::<ActorKind>().unwrap(),
        ActorKind::Coordinator
    );
    assert_eq!("system".parse::<ActorKind>().unwrap(), ActorKind::System);
    assert!("bogus".parse::<ActorKind>().is_err());

    assert_eq!(
        "worker".parse::<RecipientKind>().unwrap(),
        RecipientKind::Worker
    );
    assert_eq!(
        "orchestrator".parse::<RecipientKind>().unwrap(),
        RecipientKind::Orchestrator
    );
    assert_eq!(
        "user".parse::<RecipientKind>().unwrap(),
        RecipientKind::User
    );
    assert!("bogus".parse::<RecipientKind>().is_err());
}

#[test]
fn delivery_states_and_cursor() {
    assert_eq!(
        serde_json::to_string(&DeliveryState::Pending).unwrap(),
        "\"pending\""
    );
    assert_eq!(
        serde_json::to_string(&DeliveryState::Acknowledged).unwrap(),
        "\"acknowledged\""
    );

    let cursor = Cursor::before_first();
    assert_eq!(cursor.seq(), 0);
    let stepped = Cursor::new(42);
    assert_eq!(stepped.seq(), 42);

    let cursor_json = serde_json::to_string(&stepped).unwrap();
    let back: Cursor = serde_json::from_str(&cursor_json).unwrap();
    assert_eq!(back, stepped);

    assert!("not-a-number".parse::<Cursor>().is_err());
}

#[test]
fn envelope_and_receipt_round_trip() {
    let envelope = Envelope {
        message_id: MessageId::new_v7().unwrap(),
        run_id: RunId::new_v7().unwrap(),
        task_id: None,
        worker_id: None,
        attempt_id: None,
        sender_kind: ActorKind::Worker,
        sender_id: "w-1".to_string(),
        recipient_kind: RecipientKind::Orchestrator,
        recipient_id: "o-1".to_string(),
        correlation_id: None,
        kind: MessageKind::Question,
        payload: serde_json::json!({"text": "hello"}),
        recipient_seq: 1,
        delivery_state: DeliveryState::Pending,
        created_at: "2024-01-01T00:00:00Z".to_string(),
    };
    let json = serde_json::to_string(&envelope).unwrap();
    let back: Envelope = serde_json::from_str(&json).unwrap();
    assert_eq!(back, envelope);

    let receipt = MessageReceipt {
        status: ReceiptStatus::Accepted,
        message_id: envelope.message_id.clone(),
        recipient_seq: Some(1),
    };
    let receipt_json = serde_json::to_string(&receipt).unwrap();
    let back: MessageReceipt = serde_json::from_str(&receipt_json).unwrap();
    assert_eq!(back, receipt);
}

#[test]
fn receipt_status_serde() {
    assert_eq!(
        serde_json::to_string(&ReceiptStatus::Deduplicated).unwrap(),
        "\"Deduplicated\""
    );
    let back: ReceiptStatus = serde_json::from_str(r#"{"Accepted":null}"#).unwrap();
    assert_eq!(back, ReceiptStatus::Accepted);
}
