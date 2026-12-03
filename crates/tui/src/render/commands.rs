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

    let rows: Vec<String> = menu
        .items
        .iter()
        .map(|entry| format!("{:<10} {}", entry.name, entry.description))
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
