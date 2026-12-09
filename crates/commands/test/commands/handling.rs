use super::*;

#[test]
fn handle_returns_provider_and_models_for_the_binary() {
    // `Store::open_in_memory` is only compiled for the store crate's own tests,
    // so use a unique temp database instead.
    let mut cx = HandleCtx::new();
    assert_eq!(cx.handle("/provider"), Handled::Provider);
    assert_eq!(cx.handle("/models"), Handled::Models);
}


#[test]
fn doctor_export_and_import_are_deferred_to_the_front_end() {
    // All three need something `commands` does not own: `/doctor` an HTTP client,
    // `/export` the live history, `/import` the store. The parser must hand them
    // back rather than pretend to run them.
    let mut cx = HandleCtx::new();

    assert_eq!(cx.handle("/doctor"), Handled::Doctor);
    assert_eq!(
        cx.handle("/export json out.json"),
        Handled::Export(ExportRequest {
            format: ExportFormat::Json,
            path: Some(std::path::PathBuf::from("out.json")),
        })
    );
    assert_eq!(
        cx.handle("/import out.json"),
        Handled::Import(std::path::PathBuf::from("out.json"))
    );
    // A bare `/import` explains itself rather than sending a lone command to the
    // model or half-starting a session.
    assert_eq!(cx.handle("/import"), Handled::Done);
}

#[test]
fn mouse_command_is_tui_only_in_the_repl() {
    let mut cx = HandleCtx::new();

    // The REPL hands the mouse to the terminal for its whole lifetime, so the
    // command must explain itself rather than pretend to toggle anything.
    for input in ["/mouse", "/mouse off", "/mouse on"] {
        assert_eq!(
            cx.handle(input),
            Handled::Done,
            "{input} should be a no-op in the REPL"
        );
    }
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


