use std::io::{self, Write};

use crossterm::style::Color;

use crate::app::App;
use crate::markdown::{Span, Style};

use super::wrap::{char_width, text_width};
use super::{draw_spans, Cursor, INPUT_PREFIX};

/// The wrapped rows of an input buffer and, for every character boundary
/// (including the end), the row and display column where the cursor belongs.
pub(super) struct InputLayout {
    pub(super) rows: Vec<String>,
    pub(super) positions: Vec<(usize, usize)>,
}

impl InputLayout {
    /// Splits `input` into rows at `width` display columns. A `\n` always starts
    /// a new row, including a trailing empty row when the input ends with one.
    pub(super) fn new(input: &str, width: usize) -> Self {
        let width = width.max(1);
        let mut rows = vec![String::new()];
        let mut positions = Vec::with_capacity(input.chars().count() + 1);
        let mut row = 0usize;
        let mut col = 0usize;

        for ch in input.chars() {
            positions.push((row, col));
            if ch == '\n' {
                rows.push(String::new());
                row += 1;
                col = 0;
                continue;
            }

            let char_width = char_width(ch);
            if col > 0 && col + char_width > width {
                rows.push(String::new());
                row += 1;
                col = 0;
            }
            rows[row].push(ch);
            col += char_width;
        }
        positions.push((row, col));
        Self { rows, positions }
    }

    /// The rows drawn when only `max_rows` fit, which is the window that follows
    /// the cursor once the input is taller than the screen.
    pub(super) fn window(&self, cursor: usize, max_rows: usize) -> (usize, usize, (usize, usize)) {
        let max_rows = max_rows.max(1).min(self.rows.len());
        let cursor = cursor.min(self.positions.len().saturating_sub(1));
        let (cursor_row, cursor_column) = self.positions[cursor];
        let start = cursor_row
            .saturating_sub(max_rows.saturating_sub(1))
            .min(self.rows.len().saturating_sub(max_rows));
        let end = (start + max_rows).min(self.rows.len());
        (start, end, (cursor_row, cursor_column))
    }
}

/// Draws the chat input, wrapping long or multi-line text across multiple rows
/// starting at `start_y`. At most `max_rows` rows are shown; when the input is
/// taller, the viewport follows the cursor. Returns the cursor position.
pub(super) fn draw_input(
    out: &mut impl Write,
    app: &App,
    width: usize,
    start_y: usize,
    max_rows: usize,
) -> io::Result<Cursor> {
    let prefix_width = text_width(INPUT_PREFIX);
    let available = width.saturating_sub(prefix_width + 1).max(1);
    let layout = InputLayout::new(app.input(), available);
    let (start, end, (cursor_row, cursor_column)) =
        layout.window(app.cursor(), max_rows.max(1));

    let mut last_cursor = Cursor::visible(0, start_y as u16);
    for (index, row_text) in layout.rows[start..end].iter().enumerate() {
        let input_row = start + index;
        let row = start_y + index;
        let prefix = if input_row == 0 { INPUT_PREFIX } else { "  " };
        let mut spans = vec![Span::new(
            prefix,
            Style {
                fg: Some(Color::Green),
                bold: true,
                ..Style::default()
            },
        )];
        if app.input().is_empty() && input_row == 0 && row_text.is_empty() {
            spans.push(Span::new(
                "Type a message…",
                Style {
                    fg: Some(Color::DarkGrey),
                    italic: true,
                    ..Style::default()
                },
            ));
        } else {
            spans.push(Span::new(row_text.clone(), Style::default()));
        }
        draw_spans(out, row, width, &spans)?;

        if input_row == cursor_row {
            let x = (prefix_width + cursor_column).min(width.saturating_sub(1)) as u16;
            last_cursor = Cursor::visible(x, row as u16);
        }
    }
    Ok(last_cursor)
}
