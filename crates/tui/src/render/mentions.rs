//! `@`-mention autocomplete: agents, files, and directories attached directly
//! above the input.
//!
//! The rows mirror the slash-command palette so the two read as one widget. Each
//! row shows the kind (`agent`/`file`/`dir`) instead of an argument hint, which
//! is what tells the user whether `@src` names a folder or a persona.

use std::io::{self, Write};

use crate::app::App;

use super::palette::{MENTION_MAX_DESCRIPTION_WIDTH, Palette, Row};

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
    let rows: Vec<Row> = menu
        .items
        .iter()
        .map(|entry| Row {
            label: format!("@{}", entry.target),
            // The kind is this palette's hint column: it is what tells the
            // reader whether `@src` names a folder or a persona.
            hint: entry.kind.label().to_string(),
            detail: entry.detail.clone(),
        })
        .collect();

    Palette::new(rows, menu.selected, MENTION_MAX_DESCRIPTION_WIDTH)
        .draw(out, width, start_y, max_rows)
}
