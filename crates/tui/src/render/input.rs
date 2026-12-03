use std::io::{self, Write};

use crossterm::style::Color;

use crate::app::App;
use crate::markdown::{Span, Style};

use super::wrap::{char_width, text_width};
use super::{draw_spans, Cursor, INPUT_PREFIX};

pub(super) fn draw_input(
    out: &mut impl Write,
    app: &App,
    width: usize,
    row: usize,
) -> io::Result<Cursor> {
    let prefix_width = text_width(INPUT_PREFIX);
    let available = width.saturating_sub(prefix_width + 1).max(1);

    let chars: Vec<char> = app.input().chars().collect();
    let cursor = app.cursor().min(chars.len());

    let mut start = cursor;
    let mut used = 0;
    while start > 0 {
        let char_width = char_width(chars[start - 1]);
        if used + char_width > available {
            break;
        }
        used += char_width;
        start -= 1;
    }

    let mut end = cursor;
    while end < chars.len() {
        let char_width = char_width(chars[end]);
        if used + char_width > available {
            break;
        }
        used += char_width;
        end += 1;
    }

    let visible: String = chars[start..end].iter().collect();
    let cursor_column: usize = chars[start..cursor].iter().map(|ch| char_width(*ch)).sum();

    let mut spans = vec![Span::new(
        INPUT_PREFIX,
        Style {
            fg: Some(Color::Green),
            bold: true,
            ..Style::default()
        },
    )];
    if visible.is_empty() {
        spans.push(Span::new(
            "Type a message…",
            Style {
                fg: Some(Color::DarkGrey),
                italic: true,
                ..Style::default()
            },
        ));
    } else {
        spans.push(Span::new(visible, Style::default()));
    }
    draw_spans(out, row, width, &spans)?;

    let x = (prefix_width + cursor_column).min(width.saturating_sub(1)) as u16;
    Ok(Cursor { x, y: row as u16 })
}
