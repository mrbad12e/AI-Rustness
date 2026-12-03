//! Command autocomplete: the filtered slash commands as a centered list.

use std::io::{self, Write};

use crate::app::App;

use super::panel::draw_panel;

pub(super) fn draw_commands(
    out: &mut impl Write,
    app: &App,
    width: usize,
    bottom_row: usize,
) -> io::Result<()> {
    let Some(menu) = app.command_menu() else {
        return Ok(());
    };

    let name_width = menu
        .items
        .iter()
        .map(|entry| entry.name.chars().count())
        .max()
        .unwrap_or(0)
        .max(10);
    let args_width = menu
        .items
        .iter()
        .map(|entry| entry.arguments.chars().count())
        .max()
        .unwrap_or(0);
    let rows: Vec<String> = menu
        .items
        .iter()
        .map(|entry| {
            if args_width == 0 {
                format!("{:<name_width$}  {}", entry.name, entry.description)
            } else {
                format!(
                    "{:<name_width$} {:<args_width$}  {}",
                    entry.name, entry.arguments, entry.description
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
