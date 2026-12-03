//! Session and rewind pickers: a centered boxed list over the transcript.

use std::io::{self, Write};

use crate::app::{Picker, PickerKind};

use super::panel::draw_panel;

/// Draws the picker list. `title`/`detail` are already formatted by the binary,
/// so the UI crate stays ignorant of the store.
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

    let (name, empty) = match picker.kind {
        PickerKind::Sessions => ("Sessions", "No saved sessions yet."),
        PickerKind::Rewind => ("Rewind", "No earlier messages to rewind to."),
    };
    let title = if picker.items.is_empty() {
        format!(" {} ", name)
    } else {
        format!(" {} {}/{} ", name, picker.selected + 1, picker.items.len())
    };

    draw_panel(
        out,
        &title,
        &rows,
        picker.selected,
        empty,
        width,
        bottom_row,
    )
}
