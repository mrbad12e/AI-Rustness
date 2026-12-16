//! Terminal lifecycle: raw mode, alternate screen, and drawing.

use std::io::{self, BufWriter, Stdout, Write};

use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste};
#[cfg(not(windows))]
use crossterm::event::{
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::style::Print;
use crossterm::terminal::{
    BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen,
    disable_raw_mode, enable_raw_mode, size,
};
use crossterm::{execute, queue};

use crate::app::App;
use crate::render;

/// Owns the terminal for the lifetime of the TUI. Dropping it restores the
/// previous screen and cooked input mode, including on `?`/panic unwinds.
pub struct Terminal {
    out: BufWriter<Stdout>,
}

impl Terminal {
    pub fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        // Stdout can flush mid-frame. Batch ANSI writes even when the terminal
        // (or multiplexer) does not support synchronized updates.
        let mut out = BufWriter::with_capacity(64 * 1024, io::stdout());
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
        draw_frame(&mut self.out, app, width, height)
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

/// Keep the previous frame visible while the emulator processes the clear,
/// repaint and cursor update. End the synchronized update even on a render error.
pub(crate) fn draw_frame(
    out: &mut impl Write,
    app: &mut App,
    width: u16,
    height: u16,
) -> io::Result<()> {
    let frame = (|| {
        queue!(out, BeginSynchronizedUpdate, Hide)?;
        let cursor = render::draw(out, app, width, height)?;
        if cursor.visible {
            queue!(out, MoveTo(cursor.x, cursor.y), Show)?;
        }
        Ok(())
    })();
    let end = execute!(out, EndSynchronizedUpdate);
    frame.and(end)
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
        EndSynchronizedUpdate,
        DisableMouseCapture,
        DisableBracketedPaste,
        Show,
        LeaveAlternateScreen
    );
}
