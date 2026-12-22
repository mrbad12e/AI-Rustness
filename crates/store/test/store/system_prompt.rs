use super::*;

#[test]
fn update_system_prompt_updates_session_and_first_message() {
    let mut store = Store::open_in_memory().unwrap();
    let session = new_session(&mut store, "model-a");

    store
        .update_system_prompt(&session.id, "You are a reviewer.")
        .unwrap();

    let loaded = store.load_session(&session.id).unwrap();
    assert_eq!(loaded.session.system_prompt, "You are a reviewer.");
    assert_eq!(loaded.messages[0].role, "system");
    assert_eq!(
        loaded.messages[0].content.as_deref(),
        Some("You are a reviewer.")
    );
    assert!(store.update_system_prompt("missing", "Nope.").is_err());
}
