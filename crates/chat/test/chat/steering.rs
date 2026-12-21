use super::*;

#[test]
fn steering_queue_takes_messages_once_and_ignores_blanks() {
    let steering = Steering::default();
    assert!(steering.is_empty());

    // Blank input would make the model see an empty user turn, so it is dropped.
    assert!(!steering.push("   "));
    assert!(steering.is_empty());

    assert!(steering.push("  use tabs, not spaces  "));
    assert!(steering.push("and add a test"));
    assert!(!steering.is_empty());

    // Queue order is the order the user typed in; text is trimmed.
    assert_eq!(
        steering.drain(),
        vec![
            "use tabs, not spaces".to_string(),
            "and add a test".to_string()
        ]
    );
    // Draining is destructive: the turn must not see the same message twice.
    assert!(steering.is_empty());
    assert!(steering.drain().is_empty());
}

#[test]
fn steering_handle_is_shared_between_clones() {
    let turn_side = Steering::default();
    let ui_side = turn_side.clone();
    assert!(ui_side.push("focus on the parser"));
    // The turn holds a different handle but sees the same mailbox.
    assert_eq!(turn_side.drain(), vec!["focus on the parser".to_string()]);
}
