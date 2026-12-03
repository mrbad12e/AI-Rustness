//! Pure rendering: takes an [`App`] and writes ANSI to any writer.
//!
//! Transcript entries carry width-independent Markdown blocks. The transcript
//! module wraps them for the current terminal width, so prose reflows on resize
//! instead of carrying stale line breaks. Wrapping is word-aware; only words
//! wider than the available space are split.

use std::io::{self, Write};

use crossterm::cursor::MoveTo;
use crossterm::queue;
use crossterm::style::{
    Attribute, Color, Print, ResetColor, SetAttribute, SetBackgroundColor, SetForegroundColor,
};
use crossterm::terminal::{Clear, ClearType};

use crate::app::App;
use crate::markdown::{Span, Style};

mod input;
mod panel;
mod picker;
mod shells;
mod table;
mod transcript;
mod wrap;

use input::draw_input;
use picker::draw_picker;
use shells::draw_shells;
pub use transcript::wrapped_lines;
use wrap::{clip_to_width, spans_width, text_width};

const INPUT_PREFIX: &str = "❯ ";
const SPINNER: [char; 4] = ['|', '/', '-', '\\'];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub x: u16,
    pub y: u16,
}

/// One already-wrapped line of transcript.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RenderedLine {
    pub spans: Vec<Span>,
}

impl RenderedLine {
    pub fn text(&self) -> String {
        self.spans.iter().map(|span| span.text.as_str()).collect()
    }

    pub fn width(&self) -> usize {
        spans_width(&self.spans)
    }

    fn blank() -> Self {
        Self { spans: Vec::new() }
    }
}

/// Draws the whole screen and returns where the terminal cursor should sit.
pub fn draw(out: &mut impl Write, app: &mut App, width: u16, height: u16) -> io::Result<Cursor> {
    let width = width.max(1) as usize;
    let height = height.max(1) as usize;

    queue!(out, MoveTo(0, 0), Clear(ClearType::All))?;

    let status_y = height.saturating_sub(2);
    let input_y = height.saturating_sub(1);

    draw_text(
        out,
        0,
        width,
        Style {
            fg: Some(Color::Cyan),
            bold: true,
            ..Style::default()
        },
        app.title(),
    )?;

    let lines = wrapped_lines(app.entries(), width, app.shows_tool_output());
    let transcript_rows = status_y.saturating_sub(1);
    let max_scroll = lines.len().saturating_sub(transcript_rows);

    // When the reader is scrolled up and new output arrives below, grow the
    // offset by the same number of lines so the visible region stays put.
    // `revision` avoids doing this for a pure terminal resize.
    if !app.follow() && app.revision() != app.last_revision() {
        let growth = max_scroll.saturating_sub(app.last_max_scroll());
        if growth > 0 {
            app.set_rendered_scroll(app.scroll().saturating_add(growth));
        }
    }
    app.set_render_state(app.revision(), max_scroll);

    let scroll = app.scroll().min(max_scroll);
    app.set_rendered_scroll(scroll);
    let end = lines.len().saturating_sub(scroll);
    let start = end.saturating_sub(transcript_rows);
    for (row, line) in lines[start..end].iter().enumerate() {
        draw_spans(out, 1 + row, width, &line.spans)?;
    }

    if height >= 2 {
        draw_text(
            out,
            status_y,
            width,
            Style {
                fg: Some(Color::DarkGrey),
                ..Style::default()
            },
            &status_line(app, width),
        )?;
    }

    if let Some(picker) = app.picker() {
        draw_picker(out, picker, width, status_y)?;
    }
    if app.shell_picker().is_some() {
        draw_shells(out, app, width, status_y)?;
    }

    draw_input(out, app, width, input_y)
}

fn draw_text(
    out: &mut impl Write,
    row: usize,
    width: usize,
    style: Style,
    text: &str,
) -> io::Result<()> {
    draw_spans(out, row, width, &[Span::new(text, style)])
}

fn draw_spans(out: &mut impl Write, row: usize, width: usize, spans: &[Span]) -> io::Result<()> {
    queue!(out, MoveTo(0, row as u16), Clear(ClearType::UntilNewLine))?;

    let mut remaining = width;
    for span in spans {
        if remaining == 0 {
            break;
        }
        let text = clip_to_width(&span.text, remaining);
        if text.is_empty() {
            continue;
        }
        let used = text_width(&text);
        queue!(out, ResetColor, SetAttribute(Attribute::Reset))?;
        if let Some(background) = span.style.bg {
            queue!(out, SetBackgroundColor(background))?;
        }
        if let Some(foreground) = span.style.fg {
            queue!(out, SetForegroundColor(foreground))?;
        }
        if span.style.bold {
            queue!(out, SetAttribute(Attribute::Bold))?;
        }
        if span.style.italic {
            queue!(out, SetAttribute(Attribute::Italic))?;
        }
        if span.style.underline {
            queue!(out, SetAttribute(Attribute::Underlined))?;
        }
        if span.style.crossed {
            queue!(out, SetAttribute(Attribute::CrossedOut))?;
        }
        if span.style.dim {
            queue!(out, SetAttribute(Attribute::Dim))?;
        }
        queue!(out, Print(text))?;
        remaining = remaining.saturating_sub(used);
    }

    queue!(out, ResetColor, SetAttribute(Attribute::Reset))
}

fn status_line(app: &App, width: usize) -> String {
    if app.picker().is_some() {
        return clip_to_width("Sessions  ·  ↑/↓ move  ·  Enter open  ·  Esc close", width);
    }
    if app.shell_picker().is_some() {
        return clip_to_width(
            "Shells  ·  ↑/↓ move  ·  Ctrl-D kill  ·  Ctrl-B/Esc close",
            width,
        );
    }

    // Mode flags and the background-shell count come first: the hint list is
    // longer than most terminals, so anything after it is clipped away.
    let mut modes = format!(
        "thinking:{}  stream:{}  tools:{}",
        if app.thinking() { "ON" } else { "OFF" },
        if app.stream() { "ON" } else { "OFF" },
        if app.shows_tool_output() {
            "shown"
        } else {
            "hidden"
        }
    );
    let running = app.running_shells();
    if running > 0 {
        let shells = if running == 1 { "shell" } else { "shells" };
        modes = format!("{}  {} {} running", modes, running, shells);
    }

    let state = if app.busy() {
        let spinner = SPINNER[(app.tick_count() as usize) % SPINNER.len()];
        format!("{} working…  {}", spinner, modes)
    } else {
        format!(
            "{}  Enter send  ↑↓ scroll  Ctrl-S sessions  Ctrl-T thinking  Ctrl-O tools  Ctrl-B shells  Ctrl-C quit",
            modes
        )
    };
    let state = if app.scroll() > 0 {
        format!("{}  ↑ scrolled (Ctrl-End bottom)", state)
    } else {
        state
    };
    clip_to_width(&state, width)
}
