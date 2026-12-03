//! Command autocomplete: slash commands attached directly above the input.
//!
//! The list is part of the composer rather than a floating box, so it reads as
//! one unit with the line the user is typing and consumes rows above it.

use std::io::{self, Write};

use crossterm::style::Color;

use crate::app::App;
use crate::markdown::{Span, Style};

use super::draw_spans;
use super::wrap::{clip_to_width, text_width};

/// Most command rows drawn at once. Longer lists scroll around the selection.
pub(super) const MAX_ROWS: usize = 8;

/// Leaves room for a readable description even when one command (such as
/// `/agents`) has a long argument hint.
const MIN_DESCRIPTION_WIDTH: usize = 8;
const MAX_DESCRIPTION_WIDTH: usize = 24;

/// Draws the filtered command rows starting at `start_y`, occupying at most
/// `max_rows` lines. The rows sit directly above the input.
pub(super) fn draw_commands(
    out: &mut impl Write,
    app: &App,
    width: usize,
    start_y: usize,
    max_rows: usize,
) -> io::Result<()> {
    let Some(menu) = app.command_menu() else {
        return Ok(());
    };
    let width = width.max(1);
    let visible = max_rows.min(MAX_ROWS).min(menu.items.len());
    if visible == 0 {
        return Ok(());
    }

    let name_width = menu
        .items
        .iter()
        .map(|entry| text_width(&entry.name))
        .max()
        .unwrap_or(0)
        .max(10);
    let raw_args_width = menu
        .items
        .iter()
        .map(|entry| text_width(&entry.arguments))
        .max()
        .unwrap_or(0);

    let min_description = (width / 3).clamp(MIN_DESCRIPTION_WIDTH, MAX_DESCRIPTION_WIDTH);
    // Keep the command name and at least part of the description visible; a
    // very long argument hint is shortened with an ellipsis.
    let name_width = name_width.min(width.saturating_sub(min_description + 4).max(1));
    let args_width = if raw_args_width == 0 {
        0
    } else {
        let available = width.saturating_sub(name_width + 3 + min_description);
        if available < 3 {
            0
        } else {
            raw_args_width.min(available)
        }
    };

    let selected = menu.selected.min(menu.items.len() - 1);
    let start = if menu.items.len() > visible {
        selected
            .saturating_sub(visible / 2)
            .min(menu.items.len() - visible)
    } else {
        0
    };

    for (offset, entry) in menu.items[start..start + visible].iter().enumerate() {
        let is_selected = start + offset == selected;
        let name = fit(&entry.name, name_width);
        let mut row = if is_selected {
            format!("▸ {name:<name_width$}")
        } else {
            format!("  {name:<name_width$}")
        };
        if args_width > 0 {
            let arguments = fit(&entry.arguments, args_width);
            row.push_str(&format!(" {arguments:<args_width$}"));
        }
        row.push_str("  ");
        row.push_str(&entry.description);
        let mut content = clip_to_width(&row, width);
        if is_selected {
            let pad = width.saturating_sub(text_width(&content));
            content.push_str(&" ".repeat(pad));
        }
        let style = if is_selected {
            Style {
                bg: Some(Color::DarkGrey),
                fg: Some(Color::Cyan),
                bold: true,
                ..Style::default()
            }
        } else {
            Style::default()
        };
        draw_spans(out, start_y + offset, width, &[Span::new(content, style)])?;
    }

    Ok(())
}

/// Clips `text` to `max` columns, marking a shortened value with an ellipsis.
fn fit(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if text_width(text) <= max {
        return text.to_string();
    }
    format!("{}…", clip_to_width(text, max.saturating_sub(1)))
}