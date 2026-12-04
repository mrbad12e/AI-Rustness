//! Terminal lifecycle: raw mode, alternate screen, and drawing.

use std::io::{self, Stdout};

use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste,
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode, size,
};
use crossterm::style::Print;
use crossterm::{execute, queue};

use crate::app::App;
use crate::render;

/// Owns the terminal for the lifetime of the TUI. Dropping it restores the
/// previous screen and cooked input mode, including on `?`/panic unwinds.
pub struct Terminal {
    out: Stdout,
}

impl Terminal {
    pub fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        let mut out = io::stdout();
        if let Err(error) = execute!(
            out,
            EnterAlternateScreen,
            EnableBracketedPaste
        ) {
            restore_sequence(&mut out);
            let _ = disable_raw_mode();
            return Err(error);
        }
        // Mouse reporting is enabled by the project's own sequence rather than
        // crossterm's, which additionally requests any-motion tracking.
        mouse_capture_sequence(&mut out, true)?;
        // Make modified keys (notably Shift+Enter) distinguishable from their
        // unmodified counterparts. Terminals that do not implement the kitty
        // keyboard protocol ignore this, and Alt+Enter remains as a fallback.
        #[cfg(not(windows))]
        {
            let _ = execute!(
                out,
                PushKeyboardEnhancementFlags(
                    KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                )
            );
        }
        Ok(Self { out })
    }

    pub fn draw(&mut self, app: &mut App) -> io::Result<()> {
        let (width, height) = size()?;
        queue!(self.out, Hide)?;
        let cursor = render::draw(&mut self.out, app, width, height)?;
        if cursor.visible {
            queue!(self.out, MoveTo(cursor.x, cursor.y), Show)?;
        }
        io::Write::flush(&mut self.out)
    }

    /// Enables or disables terminal mouse reporting. Disabling it hands drag
    /// selection and the terminal's copy shortcut back to the emulator, which is
    /// how Ctrl-G lets the user select transcript text.
    pub fn set_mouse_capture(&mut self, enabled: bool) -> io::Result<()> {
        mouse_capture_sequence(&mut self.out, enabled)?;
        io::Write::flush(&mut self.out)
    }

    /// Runs an interactive external command (such as an editor) by handing the
    /// terminal back to it, then restores the TUI. Without this, `vi` would run
    /// against raw mode and the alternate screen and draw over the transcript.
    pub fn run_external(&mut self, command: &mut std::process::Command) -> io::Result<bool> {
        restore_sequence(&mut self.out);
        io::Write::flush(&mut self.out)?;
        let _ = disable_raw_mode();

        let success = command.status().map(|status| status.success());

        // Re-enter no matter how the command ended, so the TUI keeps drawing.
        enable_raw_mode()?;
        execute!(self.out, EnterAlternateScreen, EnableBracketedPaste)?;
        mouse_capture_sequence(&mut self.out, true)?;
        #[cfg(not(windows))]
        {
            let _ = execute!(
                self.out,
                PushKeyboardEnhancementFlags(
                    KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                )
            );
        }
        success
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        restore_sequence(&mut self.out);
        let _ = disable_raw_mode();
    }
}

/// Writes the escape sequences that enable or disable mouse reporting.
///
/// Only button and wheel events are requested: `?1000h` (press/release) plus
/// `?1002h` (drag) and `?1006h` (SGR coordinates). Crossterm's
/// `EnableMouseCapture` additionally turns on `?1003h` — *any-motion* tracking —
/// which makes the terminal report every pointer movement. The TUI has no use
/// for motion (click-to-collapse and the wheel both need buttons), and every
/// such event used to force a full transcript relayout, so simply moving the
/// mouse across the window pegged the UI on a long session.
///
/// Keeping this separate from [`Terminal`] lets tests inspect the exact modes
/// without a real terminal.
pub(crate) fn mouse_capture_sequence(
    out: &mut impl io::Write,
    enabled: bool,
) -> io::Result<()> {
    if enabled {
        // The order matches crossterm's, minus `?1003h` and the RXVT-only `?1015h`
        // (SGR `?1006h` supersedes it).
        execute!(out, Print("\x1b[?1000h\x1b[?1002h\x1b[?1006h"))
    } else {
        execute!(out, DisableMouseCapture)
    }
}

/// Writes the escape sequences that undo [`Terminal::enter`].
///
/// `DisableMouseCapture` matters: `EnableMouseCapture` turns on any-motion
/// tracking (`?1003h`) plus SGR coordinates (`?1006h`), so leaving it enabled
/// makes the terminal report every pointer movement. After cooked mode comes
/// back the shell echoes those reports as literal `35;x;yM` text. Keeping the
/// sequence in its own function lets the enter error path reuse it and lets a
/// test inspect it without a real terminal.
pub(crate) fn restore_sequence(out: &mut impl io::Write) {
    #[cfg(not(windows))]
    let _ = execute!(out, PopKeyboardEnhancementFlags);
    let _ = execute!(
        out,
        DisableMouseCapture,
        DisableBracketedPaste,
        Show,
        LeaveAlternateScreen
    );
}
