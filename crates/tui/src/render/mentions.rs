//! `@`-mention autocomplete: agents, files, and directories attached directly
//! above the input.
//!
//! The rows mirror the slash-command palette so the two read as one widget. Each
//! row shows the kind (`agent`/`file`/`dir`) instead of an argument hint, which
//! is what tells the user whether `@src` names a folder or a persona.

use std::io::{self, Write};

use crossterm::style::Color;

use crate::app::App;
use crate::markdown::{Span, Style};

use super::draw_spans;
use super::wrap::{clip_to_width, text_width};

/// Most mention rows drawn at once. Longer lists scroll around the selection.
pub(super) const MAX_ROWS: usize = 8;

/// Leaves room for a readable description even when one target (such as a long
/// path) is wide.
const MIN_DESCRIPTION_WIDTH: usize = 8;
const MAX_DESCRIPTION_WIDTH: usize = 28;

/// Draws the filtered mention rows starting at `start_y`, occupying at most
/// `max_rows` lines. The rows sit directly above the input.
pub(super) fn draw_mentions(
    out: &mut impl Write,
    app: &App,
    width: usize,
    start_y: usize,
    max_rows: usize,
) -> io::Result<()> {
    let Some(menu) = app.mention_menu() else {
        return Ok(());
    };
    let width = width.max(1);
    let visible = max_rows.min(MAX_ROWS).min(menu.items.len());
    if visible == 0 {
        return Ok(());
    }

    let target_width = menu
        .items
        .iter()
        .map(|entry| text_width(&entry.target))
        .max()
        .unwrap_or(0)
        .max(8);
    let kind_width = menu
        .items
        .iter()
        .map(|entry| text_width(entry.kind.label()))
        .max()
        .unwrap_or(0);

    let min_description = (width / 3).clamp(MIN_DESCRIPTION_WIDTH, MAX_DESCRIPTION_WIDTH);
    let target_width =
        target_width.min(width.saturating_sub(kind_width + min_description + 5).max(1));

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
        let target = fit(&entry.target, target_width);
        let mut row = if is_selected {
            format!("▸ @{target:<target_width$}")
        } else {
            format!("  @{target:<target_width$}")
        };
        row.push_str(&format!(" {:<kind_width$}", entry.kind.label()));
        row.push_str("  ");
        row.push_str(&entry.detail);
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