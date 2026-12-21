//! Terminal lifecycle: raw mode, alternate screen, and drawing.

use std::io::{self, BufWriter, Stdout, Write};

use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
};
#[cfg(not(windows))]
use crossterm::event::{
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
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
        let mut out = BufWriter::with_capacity(64 * 1024, io::stdout());
        if let Err(error) = activate_sequence(&mut out) {
            restore_sequence(&mut out);
            let _ = disable_raw_mode();
            return Err(error);
        }
        #[cfg(not(windows))]
        {
            let _ = execute!(
                out,
                PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
            );
        }
        Ok(Self { out })
    }

    pub fn draw(&mut self, app: &mut App) -> io::Result<()> {
        let (width, height) = size()?;
        draw_frame(&mut self.out, app, width, height)
    }

    /// Copy selected text to the terminal emulator clipboard using OSC 52.
    /// This works in common local terminals and over SSH/tmux when clipboard
    /// forwarding is enabled, and avoids invoking any shell command.
    pub fn copy_text(&mut self, text: &str) -> io::Result<()> {
        write_clipboard(&mut self.out, text)?;
        self.out.flush()
    }

    pub fn run_external(&mut self, command: &mut std::process::Command) -> io::Result<bool> {
        restore_sequence(&mut self.out);
        io::Write::flush(&mut self.out)?;
        let _ = disable_raw_mode();

        let success = command.status().map(|status| status.success());

        enable_raw_mode()?;
        activate_sequence(&mut self.out)?;
        #[cfg(not(windows))]
        {
            let _ = execute!(
                self.out,
                PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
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

/// Writes the OSC 52 clipboard escape sequence to `out`.
pub(crate) fn write_clipboard(out: &mut impl Write, text: &str) -> io::Result<()> {
    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    queue!(
        out,
        crossterm::style::Print(format!("\x1b]52;c;{encoded}\x07"))
    )
}

/// Enters the alternate screen and enables input modes for the TUI.
pub(crate) fn activate_sequence(out: &mut impl Write) -> io::Result<()> {
    execute!(
        out,
        EnterAlternateScreen,
        EnableBracketedPaste,
        EnableMouseCapture
    )
}

/// Undoes the terminal setup. Mouse reporting is enabled while the TUI is active
/// so clicks can toggle transcript sections; terminal emulators conventionally
/// reserve Shift-drag for text selection while mouse reporting is enabled.
pub(crate) fn restore_sequence(out: &mut impl Write) {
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
