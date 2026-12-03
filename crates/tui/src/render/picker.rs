//! Session picker: saved sessions as a centered boxed list.

use std::io::{self, Write};

use crate::app::Picker;

use super::panel::draw_panel;

/// Draws the session list. `detail` is already formatted by the binary, so the
/// UI crate stays ignorant of the store.
pub(super) fn draw_picker(
    out: &mut impl Write,
    picker: &Picker,
    width: usize,
    bottom_row: usize,
) -> io::Result<()> {
    let rows: Vec<String> = picker
        .items
        .iter()
        .map(|choice| {
            let mut row = choice.title.clone();
            if !choice.detail.is_empty() {
                row.push_str("  ·  ");
                row.push_str(&choice.detail);
            }
            row
        })
        .collect();

    let title = if picker.items.is_empty() {
        " Sessions ".to_string()
    } else {
        format!(
            " Sessions {}/{} ",
            picker.selected + 1,
            picker.items.len()
        )
    };

    draw_panel(
        out,
        &title,
        &rows,
        picker.selected,
        "No saved sessions yet.",
        width,
        bottom_row,
    )
}
