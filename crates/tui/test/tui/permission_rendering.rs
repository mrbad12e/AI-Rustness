use super::*;

/// The terminal row a needle was drawn at, read back from the escape stream: the
/// row of the last `MoveTo` (`CSI row;col H`) before the text.
fn row_of(screen: &str, needle: &str) -> usize {
    let at = screen
        .find(needle)
        .unwrap_or_else(|| panic!("{needle} drawn"));
    let mut row = 0;
    let bytes = screen[..at].as_bytes();
    let mut index = 0;
    while index + 1 < bytes.len() {
        if bytes[index] == 0x1b && bytes[index + 1] == b'[' {
            let start = index + 2;
            let mut end = start;
            while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == b';') {
                end += 1;
            }
            if end < bytes.len() && bytes[end] == b'H' {
                let params = &screen[start..end];
                if let Some((r, _)) = params.split_once(';') {
                    row = r.parse().unwrap_or(row);
                }
            }
            index = end;
        }
        index += 1;
    }
    row
}

#[test]
fn cache_approval_requires_an_offer() {
    let mut app = App::new("t");
    app.show_permission("bash", "command cargo test");
    assert_eq!(app.handle_key(key(KeyCode::Char('c'))), None);
    app.apply(Update::Permission {
        tool: "bash".into(),
        summary: "command tectonic main.tex".into(),
        grant: String::new(),
        warning: String::new(),
        cache: Some("[c] remember cache across projects"),
    });
    assert_eq!(app.handle_key(key(KeyCode::Char('c'))), None);
    assert!(draw_screen(&mut app, 80, 24).contains("[c] remember cache"));
    assert_eq!(
        app.handle_key(key(KeyCode::Char('c'))),
        Some(Action::Permission(permissions::Approval::OnceWithCache))
    );
}

#[test]
fn cache_action_is_bold_and_separate_from_its_disclosure() {
    let mut app = App::new("t");
    app.apply(Update::Permission {
        tool: "bash".into(),
        summary: "command tectonic main.tex".into(),
        grant: String::new(),
        warning: String::new(),
        cache: Some("[c] allow once + reuse Tectonic cache\n    ALL projects: Bash calls naming tectonic share cache reads + overlay writes."),
    });
    for width in [60, 80, 100] {
        let screen = draw_screen(&mut app, width, 24);
        assert!(
            screen.contains("\x1b[1m[c] allow once + reuse Tectonic cache"),
            "{screen}"
        );
        assert!(row_of(&screen, "ALL projects:") > row_of(&screen, "[c] allow once"));
        assert!(row_of(&screen, "[n] deny") > row_of(&screen, "ALL projects:"));
    }
}

#[test]
fn cache_action_stays_disabled_when_disclosure_does_not_fit() {
    let mut app = App::new("t");
    app.apply(Update::Permission {
        tool: "bash".into(),
        summary: "command tectonic main.tex".into(),
        grant: String::new(),
        warning: String::new(),
        cache: Some("[c] allow once + reuse Tectonic cache\n    ALL projects: Bash calls naming tectonic share cache reads + overlay writes."),
    });
    draw_screen(&mut app, 80, 24);
    let screen = draw_screen(&mut app, 30, 6);
    assert!(!screen.contains("[c] allow once"), "{screen}");
    assert_eq!(app.handle_key(key(KeyCode::Char('c'))), None);
}

#[test]
fn edit_permission_has_a_highlighted_header_and_bold_actions() {
    let mut app = App::new("t");
    app.show_permission("str_replace", "src/main.rs");
    let screen = draw_screen(&mut app, 80, 24);
    let (header, actions) = screen.split_once("Permission required").unwrap();
    assert!(header.contains("\x1b[48;5;221m"));
    assert!(actions.contains("str_replace: src/main.rs     "));
    assert!(actions.contains("\x1b[48;5;235m"));
    assert!(actions.contains("\x1b[1m[y] once"));
    assert!(actions.contains("[n] deny"));
}

#[test]
fn permission_band_docks_above_the_composer_instead_of_floating() {
    let mut app = App::new("t");
    for index in 0..30 {
        app.apply(Update::User(format!("line {index}")));
    }
    let before = draw_screen(&mut app, 100, 24);
    let rows_before = app.row_to_entry.len();

    app.show_permission_wide(
        "bash",
        "command cargo test --workspace",
        "command cargo",
        "the command invokes an interpreter",
    );
    let screen = draw_screen(&mut app, 100, 24);
    let rows_after = app.row_to_entry.len();

    // Docked, not floating: the band draws no box.
    assert!(!before.contains('┌'), "no box before: {before}");
    assert!(!screen.contains('┌'), "the band draws no border: {screen}");
    assert!(!screen.contains('└'), "the band draws no border: {screen}");
    assert!(!screen.contains('┐'), "the band draws no border: {screen}");

    // Every part of the prompt is on screen, wrapped over its own rows.
    assert!(screen.contains("Permission required"), "{screen}");
    assert!(
        screen.contains("bash: command cargo test --workspace"),
        "{screen}"
    );
    assert!(
        screen.contains("allow for this session: command cargo"),
        "{screen}"
    );
    assert!(
        screen.contains("warning: the command invokes an interpreter"),
        "{screen}"
    );

    // It reads as one unit with the composer: keys on the row above the input,
    // everything else above the keys.
    let keys = row_of(&screen, "[y] allow once");
    let input = row_of(&screen, "❯");
    assert_eq!(keys + 1, input, "the keys row sits right above the input");
    assert_eq!(
        row_of(&screen, "Permission required"),
        keys - 3,
        "call, grant and warning precede the keys"
    );

    // Reserved, not painted over: the transcript gave up exactly the rows the
    // band took, and no conversation row is left under it.
    assert_eq!(
        rows_before - rows_after,
        4,
        "the band reserves its four rows instead of covering the transcript"
    );
    assert!(
        row_of(&screen, "line 29") < row_of(&screen, "Permission required"),
        "the transcript ends above the band: {screen}"
    );
}

#[test]
fn permission_band_keeps_the_call_and_the_keys_when_the_band_is_clipped() {
    // A long command wraps past what a short terminal can give the band. The
    // rows it loses are wrapped tails, grant detail and the warning — never the
    // first line or `[n] deny`.
    let mut app = App::new("t");
    app.show_permission_wide(
        "bash",
        &format!("command {}", "very-long-argument ".repeat(20)),
        "command very-long-argument",
        "the command invokes an interpreter",
    );
    let screen = draw_screen(&mut app, 60, 10);

    assert!(screen.contains("Permission required"), "{screen}");
    assert!(
        screen.contains("bash: command very-long-argument"),
        "{screen}"
    );
    assert!(screen.contains("deny"), "the deny key survives: {screen}");
}

#[test]
fn the_interpreter_warning_outranks_the_rest_of_a_long_command() {
    // The warning says allowing this call reaches further than the command
    // being read. Covering it to make room for more of the command would invert
    // the point of asking, so it is the command tail that gives way.
    let mut app = App::new("t");
    let command = format!("command python3 -c {}", "x".repeat(400));
    app.show_permission_wide(
        "bash",
        &command,
        "command python3",
        "the command invokes an interpreter (python3)",
    );
    // 11 rows leaves the band 8, fewer than its natural 10, so rows are lost.
    let screen = draw_screen(&mut app, 60, 11);

    assert!(screen.contains("Permission required"), "{screen}");
    assert!(
        screen.contains("warning: the command invokes an interpreter"),
        "the warning must survive a long command: {screen}"
    );
    assert!(screen.contains("[n] deny"), "{screen}");
    assert!(
        screen.matches('x').count() < 400,
        "the command tail is what got clipped: {screen}"
    );
}

#[test]
fn a_long_command_wraps_instead_of_being_clipped() {
    // Asking about a long command is the normal case, and the tail of the
    // command is the part being approved, so the band wraps rather than clips.
    let mut app = App::new("t");
    let command = format!("command {}", "segment ".repeat(15));
    app.show_permission("bash", command.trim());
    let screen = draw_screen(&mut app, 60, 24);

    assert!(screen.contains("Permission required"), "{screen}");
    // The wrapped continuation lines carry the tail of the command.
    assert!(
        screen.matches("segment").count() >= 14,
        "every segment of the command is drawn: {screen}"
    );
}

#[test]
fn the_permission_band_leaves_pickers_floating() {
    // The session picker is still a centered box; only the permission prompt
    // became a band, so its shared `Panel` must survive this change.
    let mut app = App::new("t");
    app.open_sessions(vec![SessionChoice {
        id: "aaaa".to_string(),
        title: "first".to_string(),
        detail: String::new(),
    }]);
    let screen = draw_screen(&mut app, 80, 24);
    assert!(screen.contains('┌'), "the picker is still boxed: {screen}");
    assert!(screen.contains('└'), "the picker is still boxed: {screen}");
}
