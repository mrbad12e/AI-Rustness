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
        // Not crossterm's: its sequence also requests any-motion tracking.
        mouse_capture_sequence(&mut out, true)?;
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
    /// selection back to the emulator, which is how Ctrl-G selects transcript text.
    pub fn set_mouse_capture(&mut self, enabled: bool) -> io::Result<()> {
        mouse_capture_sequence(&mut self.out, enabled)?;
        io::Write::flush(&mut self.out)
    }

    /// Runs an interactive external command by handing the terminal back to it,
    /// then restores the TUI.
    pub fn run_external(&mut self, command: &mut std::process::Command) -> io::Result<bool> {
        restore_sequence(&mut self.out);
        io::Write::flush(&mut self.out)?;
        let _ = disable_raw_mode();

        let success = command.status().map(|status| status.success());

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

/// Mouse reporting modes, deliberately not crossterm's `EnableMouseCapture`:
/// that also turns on `?1003h` any-motion tracking, and every motion event used
/// to force a full transcript relayout.
pub(crate) fn mouse_capture_sequence(
    out: &mut impl io::Write,
    enabled: bool,
) -> io::Result<()> {
    if enabled {
        execute!(out, Print("\x1b[?1000h\x1b[?1002h\x1b[?1006h"))
    } else {
        execute!(out, DisableMouseCapture)
    }
}

/// Undoes [`Terminal::enter`]. `DisableMouseCapture` matters: left on, the shell
/// echoes pointer reports as literal `35;x;yM` text once cooked mode is back.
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
