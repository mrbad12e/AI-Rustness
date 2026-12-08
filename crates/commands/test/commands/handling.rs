use super::*;

#[test]
fn handle_returns_provider_and_models_for_the_binary() {
    // `Store::open_in_memory` is only compiled for the store crate's own tests,
    // so use a unique temp database instead.
    let path = std::env::temp_dir().join(format!(
        "my-rust-harness-commands-test-{}-{}.db",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut store = Store::open(&path).unwrap();
    let session = store
        .create_session(store::NewSession {
            provider: "test",
            base_url: "http://localhost/v1",
            model: "test-model",
            cwd: "/tmp",
            system_prompt: "You are a test.",
            options_json: "{}",
            context_window: 0,
            permissions: &[],
            ..store::NewSession::default()
        })
        .unwrap();
    let mut options = SessionOptions::default();
    let history = Vec::new();
    assert_eq!(
        handle("/provider", &mut options, &mut store, &session, &history).unwrap(),
        Handled::Provider
    );
    assert_eq!(
        handle("/models", &mut options, &mut store, &session, &history).unwrap(),
        Handled::Models
    );
    drop(store);
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
    }
}


#[test]
fn doctor_export_and_import_are_deferred_to_the_front_end() {
    // All three need something `commands` does not own: `/doctor` an HTTP client,
    // `/export` the live history, `/import` the store. The parser must hand them
    // back rather than pretend to run them.
    let (mut store, session, path) = temp_store_and_session();
    let mut options = SessionOptions::default();
    let history = Vec::new();

    assert_eq!(
        handle("/doctor", &mut options, &mut store, &session, &history).unwrap(),
        Handled::Doctor
    );
    assert_eq!(
        handle("/export json out.json", &mut options, &mut store, &session, &history)
            .unwrap(),
        Handled::Export(ExportRequest {
            format: ExportFormat::Json,
            path: Some(std::path::PathBuf::from("out.json")),
        })
    );
    assert_eq!(
        handle("/import out.json", &mut options, &mut store, &session, &history).unwrap(),
        Handled::Import(std::path::PathBuf::from("out.json"))
    );
    // A bare `/import` explains itself rather than sending a lone command to the
    // model or half-starting a session.
    assert_eq!(
        handle("/import", &mut options, &mut store, &session, &history).unwrap(),
        Handled::Done
    );

    drop(store);
    remove_db(&path);
}

#[test]
fn mouse_command_is_tui_only_in_the_repl() {
    let (mut store, session, path) = temp_store_and_session();
    let mut options = SessionOptions::default();
    let history = Vec::new();

    // The REPL hands the mouse to the terminal for its whole lifetime, so the
    // command must explain itself rather than pretend to toggle anything.
    for input in ["/mouse", "/mouse off", "/mouse on"] {
        assert_eq!(
            handle(input, &mut options, &mut store, &session, &history).unwrap(),
            Handled::Done,
            "{input} should be a no-op in the REPL"
        );
    }

    drop(store);
    remove_db(&path);
}


#[test]
fn identifies_commands_and_quit() {
    assert!(is_command("/history"));
    assert!(!is_command("history"));
    for input in ["/quit", "/QUIT", "/Quit"] {
        assert!(is_exit(input), "{input} should quit");
    }
    assert!(!is_exit("/quit now"));
    // Bare `exit` is a normal prompt now; only the slash command quits.
    assert!(!is_exit("exit"));
    assert!(!is_exit("/exit"));
}


