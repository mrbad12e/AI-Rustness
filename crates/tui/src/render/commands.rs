//! Command autocomplete: the filtered slash commands as a centered list.

use std::io::{self, Write};

use crate::app::App;

use super::panel::draw_panel;
use super::wrap::{clip_to_width, text_width};

/// Leaves room for a readable description even when one command (such as
/// `/agents`) has a long argument hint.
const MIN_DESCRIPTION_WIDTH: usize = 8;
const MAX_DESCRIPTION_WIDTH: usize = 24;

pub(super) fn draw_commands(
    out: &mut impl Write,
    app: &App,
    width: usize,
    bottom_row: usize,
) -> io::Result<()> {
    let Some(menu) = app.command_menu() else {
        return Ok(());
    };

    let panel_width = width.min(88);
    if panel_width < 10 {
        return Ok(());
    }
    let inner = panel_width - 4;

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

    let min_description = (inner / 3).clamp(MIN_DESCRIPTION_WIDTH, MAX_DESCRIPTION_WIDTH);
    // Keep the command name and at least part of the description visible; a
    // very long argument hint is shortened with an ellipsis.
    let name_width = name_width.min(inner.saturating_sub(min_description + 4).max(1));
    let args_width = if raw_args_width == 0 {
        0
    } else {
        let available = inner.saturating_sub(name_width + 3 + min_description);
        if available < 3 {
            0
        } else {
            raw_args_width.min(available)
        }
    };

    let rows: Vec<String> = menu
        .items
        .iter()
        .map(|entry| {
            let name = fit(&entry.name, name_width);
            if args_width == 0 {
                format!("{:<name_width$}  {}", name, entry.description)
            } else {
                let arguments = fit(&entry.arguments, args_width);
                format!(
                    "{:<name_width$} {:<args_width$}  {}",
                    name, arguments, entry.description
                )
            }
        })
        .collect();
    let title = format!(" Commands {}/{} ", menu.selected + 1, menu.items.len());

    draw_panel(
        out,
        &title,
        &rows,
        menu.selected,
        "No matching commands.",
        width,
        bottom_row,
    )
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