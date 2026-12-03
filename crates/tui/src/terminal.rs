//! Terminal lifecycle: raw mode, alternate screen, and drawing.

use std::io::{self, Stdout};

use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{DisableBracketedPaste, EnableBracketedPaste, EnableMouseCapture};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode, size,
};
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
            EnableBracketedPaste,
            EnableMouseCapture
        ) {
            let _ = disable_raw_mode();
            return Err(error);
        }
        Ok(Self { out })
    }

    pub fn draw(&mut self, app: &mut App) -> io::Result<()> {
        let (width, height) = size()?;
        queue!(self.out, Hide)?;
        let cursor = render::draw(&mut self.out, app, width, height)?;
        queue!(self.out, MoveTo(cursor.x, cursor.y), Show)?;
        io::Write::flush(&mut self.out)
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = execute!(
            self.out,
            DisableBracketedPaste,
            Show,
            LeaveAlternateScreen
        );
        let _ = disable_raw_mode();
    }
}
