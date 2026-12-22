//! Session, rewind and model pickers: a centered boxed list over the transcript.

use std::io::{self, Write};

use crate::app::{Picker, PickerKind};

use super::panel::Panel;

/// Keep the model catalog useful without hiding the conversation behind it.
const MAX_VISIBLE_MODELS: usize = 8;

impl Picker {
    /// Draws the list. `title`/`detail` are already formatted by the binary, so
    /// the UI crate stays ignorant of the store.
    pub(super) fn draw(
        &self,
        out: &mut impl Write,
        width: usize,
        bottom_row: usize,
    ) -> io::Result<()> {
        let rows: Vec<String> = self
            .items
            .iter()
            .map(|choice| self.row_text(choice))
            .collect();
        let name = match self.kind {
            PickerKind::Sessions => "Sessions",
            PickerKind::Rewind => "Rewind",
            PickerKind::Models => "Models",
            PickerKind::SkillScope => "Store this skill where?",
            PickerKind::ProviderModels => "Choose a model",
            PickerKind::Providers => "Choose a provider",
            PickerKind::Effort => "Thinking effort",
        };
        let empty = match self.kind {
            PickerKind::Sessions => "No saved sessions yet.",
            PickerKind::Rewind => "No earlier messages to rewind to.",
            PickerKind::Models => "No models available.",
            PickerKind::SkillScope => "Choose project or global scope.",
            PickerKind::ProviderModels => "No models available.",
            PickerKind::Providers => "No providers configured.",
            PickerKind::Effort => "No effort levels available.",
        };
        let title = if self.items.is_empty() {
            format!(" {name} ")
        } else {
            format!(" {name} {}/{} ", self.selected + 1, self.items.len())
        };

        let panel = Panel::new(&title, &rows, self.selected, empty, width, bottom_row);
        let panel = match self.kind {
            PickerKind::SkillScope
            | PickerKind::Models
            | PickerKind::ProviderModels
            | PickerKind::Providers => {
                // Provider and model catalogs can be very large. Keep this overlay
                // compact and let Panel scroll around the selected item instead
                // of hiding most of the transcript behind it.
                let max_rows = (bottom_row.saturating_sub(1) / 2).saturating_sub(2).max(1);
                panel.with_max_rows(MAX_VISIBLE_MODELS.min(max_rows))
            }
            _ => panel,
        };
        panel.draw(out)
    }

    fn row_text(&self, choice: &crate::app::SessionChoice) -> String {
        if choice.detail.is_empty() {
            choice.title.clone()
        } else {
            format!("{}  ·  {}", choice.title, choice.detail)
        }
    }
}
