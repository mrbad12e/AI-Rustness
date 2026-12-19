//! Command autocomplete: slash commands attached directly above the input.
//!
//! The list is part of the composer rather than a floating box, so it reads as
//! one unit with the line the user is typing and consumes rows above it.

use std::io::{self, Write};

use crate::app::App;

use super::palette::{COMMAND_MAX_DESCRIPTION_WIDTH, Palette, Row};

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
    let rows: Vec<Row> = menu
        .items
        .iter()
        .map(|entry| Row {
            label: entry.name.clone(),
            hint: entry.arguments.clone(),
            detail: entry.description.clone(),
        })
        .collect();

    Palette::new(rows, menu.selected, COMMAND_MAX_DESCRIPTION_WIDTH)
        .draw(out, width, start_y, max_rows)
}
