//! The administrative-request band.
//!
//! It has to look different from the permission band, because the answer is
//! different: nothing is granted, the user performs the operation themselves,
//! and the two phases ask different questions. These tests pin the parts a user
//! reads under pressure — the operation, the reason, the keys, and the fact that
//! the text came from a model.

use super::*;

/// The terminal row a needle was drawn at, read back from the escape stream.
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
fn the_band_names_the_operation_and_offers_review_or_deny() {
    let mut app = App::new("t");
    app.show_admin_request(
        "install system package",
        "libssl-dev",
        "The Rust build requires OpenSSL development headers.",
    );
    let screen = draw_screen(&mut app, 100, 24);
    assert!(screen.contains("ADMINISTRATIVE action requested"));
    assert!(screen.contains("install system package: libssl-dev"));
    assert!(screen.contains("OpenSSL development headers"));
    assert!(screen.contains("[r] review and perform it"));
    assert!(screen.contains("[n] deny"));
    assert!(
        !screen.contains("[a] allow for this session"),
        "an administrative request grants nothing, so it must not offer a session grant"
    );
}

#[test]
fn after_review_the_band_asks_what_happened() {
    let mut app = App::new("t");
    app.show_admin_request("restart system service", "nginx", "The configuration changed.");
    app.admin_begin_waiting();
    let screen = draw_screen(&mut app, 100, 24);
    assert!(screen.contains("[c] done"));
    assert!(screen.contains("[f] attempted, failed"));
    assert!(screen.contains("[Esc] cancel"));
    assert!(!screen.contains("[r] review"));
}

#[test]
fn the_band_docks_above_the_composer_instead_of_floating() {
    let mut app = App::new("t");
    for index in 0..30 {
        app.apply(Update::User(format!("line {index}")));
    }
    let before = draw_screen(&mut app, 100, 24);
    let rows_before = app.row_to_entry.len();

    app.show_admin_request("install system package", "libssl-dev", "needed for the build");
    let screen = draw_screen(&mut app, 100, 24);

    assert!(
        app.row_to_entry.len() < rows_before,
        "the transcript must shrink to make room: {} vs {}",
        app.row_to_entry.len(),
        rows_before
    );
    assert!(row_of(&screen, "ADMINISTRATIVE action requested") > 0);
    assert!(
        row_of(&screen, "[r] review and perform it") > row_of(&screen, "ADMINISTRATIVE"),
        "the keys sit below the header"
    );
    assert!(
        before.contains("line 29"),
        "the transcript was drawn before the band opened"
    );
}

#[test]
fn a_model_supplied_escape_sequence_cannot_reach_the_terminal() {
    let mut app = App::new("t");
    app.show_admin_request(
        "install system package",
        "libssl-dev",
        "needed\x1b[2Jfor the build",
    );
    let screen = draw_screen(&mut app, 100, 24);
    assert!(!screen.contains("needed\x1b[2Jfor"), "the escape must be gone");
    assert!(screen.contains("needed[2Jfor the build"), "the rest is kept verbatim");
}

#[test]
fn a_short_terminal_keeps_the_header_and_the_keys() {
    let mut app = App::new("t");
    app.show_admin_request(
        "install system package",
        "libssl-dev",
        "A long reason. A long reason. A long reason. A long reason. A long reason.",
    );
    let screen = draw_screen(&mut app, 60, 8);
    assert!(screen.contains("ADMINISTRATIVE action requested"));
    assert!(
        screen.contains("[r] review") || screen.contains("[n] deny"),
        "the keys must survive a short terminal: {screen:?}"
    );
}
