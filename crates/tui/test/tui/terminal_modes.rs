use super::*;
use std::io::{self, Write};

#[derive(Default)]
struct FrameOutput {
    bytes: Vec<u8>,
    flushes: Vec<usize>,
    fail_on_clear: bool,
}

impl Write for FrameOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.fail_on_clear && bytes == b"\x1b[2J" {
            return Err(io::Error::other("clear failed"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flushes.push(self.bytes.len());
        Ok(())
    }
}

#[test]
fn repaint_synchronizes_the_clear_contents_and_visible_cursor() {
    use crate::terminal::draw_frame;

    let mut app = App::new("test title");
    let mut out = FrameOutput::default();
    draw_frame(&mut out, &mut app, 80, 24).unwrap();
    let screen = std::str::from_utf8(&out.bytes).unwrap();

    assert!(screen.starts_with("\x1b[?2026h\x1b[?25l"), "{screen:?}");
    assert!(screen.find("\x1b[2J").unwrap() < screen.find("test title").unwrap());
    assert!(
        screen.ends_with("\x1b[24;3H\x1b[?25h\x1b[?2026l"),
        "{screen:?}"
    );
    assert_eq!(out.flushes, [out.bytes.len()]);

    app.start_agent_form();
    let mut out = FrameOutput::default();
    draw_frame(&mut out, &mut app, 16, 4).unwrap();
    let screen = std::str::from_utf8(&out.bytes).unwrap();
    assert!(screen.starts_with("\x1b[?2026h\x1b[?25l"));
    assert!(screen.ends_with("\x1b[?2026l"));
    assert!(!screen.contains("\x1b[?25h"));
    assert_eq!(out.flushes, [out.bytes.len()]);
}

#[test]
fn render_error_still_ends_and_flushes_the_synchronized_update() {
    let mut app = App::new("test title");
    let mut out = FrameOutput {
        fail_on_clear: true,
        ..FrameOutput::default()
    };
    let error = crate::terminal::draw_frame(&mut out, &mut app, 80, 24).unwrap_err();
    assert_eq!(error.to_string(), "clear failed");
    assert!(out.bytes.ends_with(b"\x1b[?2026l"));
    assert_eq!(out.flushes, [out.bytes.len()]);
}

#[test]
fn terminal_setup_enables_mouse_reporting_for_clicks() {
    let mut buffer = Vec::new();
    crate::terminal::activate_sequence(&mut buffer).unwrap();
    let sequence = String::from_utf8_lossy(&buffer);
    for mode in ["1000", "1006"] {
        assert!(sequence.contains(&format!("\x1b[?{mode}h")), "{sequence:?}");
    }
    assert!(sequence.contains("\x1b[?1049h"));
}

#[test]
fn terminal_copy_uses_osc_52() {
    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::STANDARD.encode("hello");
    let mut buffer = Vec::new();
    crate::terminal::write_clipboard(&mut buffer, "hello").unwrap();
    let sequence = String::from_utf8_lossy(&buffer);
    assert_eq!(sequence, format!("\x1b]52;c;{encoded}\x07"));
}

#[test]
fn terminal_restore_disables_mouse_tracking() {
    let mut buffer = Vec::new();
    crate::terminal::restore_sequence(&mut buffer);
    let sequence = String::from_utf8_lossy(&buffer);
    for mode in ["1000", "1002", "1003", "1015", "1006"] {
        assert!(sequence.contains(&format!("\x1b[?{mode}l")), "{sequence:?}");
    }
    assert!(sequence.contains("\x1b[?1049l"));
    assert!(sequence.find("\x1b[?2026l").unwrap() < sequence.find("\x1b[?1049l").unwrap());
    #[cfg(not(windows))]
    assert!(sequence.contains("\x1b[<1u"));
}

#[test]
fn ctrl_shift_c_is_not_quit() {
    let mut app = App::new("test");
    assert_eq!(app.handle_key(key(KeyCode::Char('c'))), None);
    assert_eq!(
        app.handle_key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT
        )),
        None,
        "Ctrl+Shift+C must never be interpreted as Ctrl-C quit"
    );
    assert_eq!(app.handle_key(ctrl(KeyCode::Char('c'))), Some(Action::Quit));
}

#[test]
fn ctrl_g_is_not_a_mouse_toggle() {
    let mut app = App::new("t");
    assert!(app.mouse_capture());
    assert_eq!(app.handle_key(ctrl(KeyCode::Char('g'))), None);
    assert!(app.mouse_capture());
}
