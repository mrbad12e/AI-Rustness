use super::*;

#[test]
fn create_session_stores_the_prompt_verbatim_without_the_launch_dir_note() {
    // The launch-directory note is generated per process, never persisted: a
    // stored note would freeze the creation directory into a resumed session that
    // may run somewhere else. `chat::initial_history`/`history_from_session` add it
    // at history-build time.
    let mut store = Store::open_in_memory().unwrap();
    let session = new_session(&mut store, "model-a");
    let loaded = store.load_session(&session.id).unwrap();
    let system = loaded
        .messages
        .iter()
        .find(|message| message.seq == 0)
        .expect("system row at seq 0");
    assert_eq!(system.content.as_deref(), Some("You are a test."));
    assert_eq!(session.cwd, "/tmp");
}
