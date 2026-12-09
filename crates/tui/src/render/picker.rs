//! Session, rewind and model pickers: a centered boxed list over the transcript.

use std::io::{self, Write};

use crate::app::{Picker, PickerKind};

use super::panel::Panel;

impl Picker {
    /// Draws the list. `title`/`detail` are already formatted by the binary, so
    /// the UI crate stays ignorant of the store.
    pub(super) fn draw(&self, out: &mut impl Write, width: usize, bottom_row: usize) -> io::Result<()> {
        let rows: Vec<String> = self.items.iter().map(|choice| self.row_text(choice)).collect();
        let name = match self.kind {
            PickerKind::Sessions => "Sessions",
            PickerKind::Rewind => "Rewind",
            PickerKind::Models => "Models",
        };
        let empty = match self.kind {
            PickerKind::Sessions => "No saved sessions yet.",
            PickerKind::Rewind => "No earlier messages to rewind to.",
            PickerKind::Models => "No models available.",
        };
        let title = if self.items.is_empty() {
            format!(" {name} ")
        } else {
            format!(" {name} {}/{} ", self.selected + 1, self.items.len())
        };

        Panel::new(
            &title,
            &rows,
            self.selected,
            empty,
            width,
            bottom_row,
        )
        .draw(out)
    }

    fn row_text(&self, choice: &crate::app::SessionChoice) -> String {
        if choice.detail.is_empty() {
            choice.title.clone()
        } else {
            format!("{}  ·  {}", choice.title, choice.detail)
        }
    }
}