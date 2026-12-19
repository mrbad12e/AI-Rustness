use super::*;

#[test]
fn context_window_round_trips() {
    let mut store = Store::open_in_memory().unwrap();
    let session = store
        .create_session(NewSession {
            provider: "test",
            base_url: "http://localhost/v1",
            model: "model-a",
            cwd: "/tmp",
            system_prompt: "sys",
            options_json: "{}",
            context_window: 200_000,
            permissions: &[],
            ..NewSession::default()
        })
        .unwrap();
    assert_eq!(session.context_window, 200_000);

    let loaded = store.load_session(&session.id).unwrap();
    assert_eq!(loaded.session.context_window, 200_000);
}
