//! Shared drawing for the composer palettes (`/` commands and `@` mentions).
//!
//! Both palettes are the same widget — a column of rows above the input with a
//! cursor — so the column arithmetic lives here once and each palette supplies
//! only its own rows and description.

use std::io::{self, Write};

use crossterm::style::Color;

use crate::markdown::{Span, Style};

use super::draw_spans;
use super::wrap::{clip_to_width, text_width};

/// Most palette rows drawn at once. Longer lists scroll around the selection.
pub(super) const MAX_ROWS: usize = 8;

/// Leaves room for a readable description even when one row has a wide target.
pub(super) const MIN_DESCRIPTION_WIDTH: usize = 8;

/// Description columns for the slash-command palette, where an argument hint
/// (`/agents`) competes with the description.
pub(super) const COMMAND_MAX_DESCRIPTION_WIDTH: usize = 24;

/// Description columns for the mention palette, which has no argument hint and
/// therefore affords the detail more room.
pub(super) const MENTION_MAX_DESCRIPTION_WIDTH: usize = 28;

pub(super) struct Palette {
    /// One entry per row: `label` is padded, `hint` and `detail` follow it.
    rows: Vec<Row>,
    selected: usize,
    max_description_width: usize,
}

pub(super) struct Row {
    pub(super) label: String,
    pub(super) hint: String,
    pub(super) detail: String,
}

impl Palette {
    pub(super) fn new(rows: Vec<Row>, selected: usize, max_description_width: usize) -> Self {
        Self {
            rows,
            selected,
            max_description_width,
        }
    }

    /// Draws rows starting at `start_y`, occupying at most `max_rows` lines.
    pub(super) fn draw(
        &self,
        out: &mut impl Write,
        width: usize,
        start_y: usize,
        max_rows: usize,
    ) -> io::Result<()> {
        let width = width.max(1);
        let visible = max_rows.min(MAX_ROWS).min(self.rows.len());
        if visible == 0 {
            return Ok(());
        }

        let label_width = self
            .column_width(0)
            .min(width.saturating_sub(self.description_width(width) + 4).max(1));
        let hint_width = self.hint_column_width(label_width, width);

        let selected = self.selected.min(self.rows.len() - 1);
        let start = self.scroll_start(selected, visible);

        for (offset, row) in self.rows[start..start + visible].iter().enumerate() {
            let is_selected = start + offset == selected;
            let marker = if is_selected { "▸ " } else { "  " };
            let hint = if hint_width > 0 {
                format!("{:<hint_width$}  ", row.hint)
            } else {
                String::new()
            };
            let mut content = format!("{marker}{:<label_width$} {hint}{}", row.label, row.detail);
            if is_selected {
                content.push_str(&" ".repeat(width.saturating_sub(text_width(&content))));
            }
            let content = clip_to_width(&content, width);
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

    fn column_width(&self, column: usize) -> usize {
        let width = self
            .rows
            .iter()
            .map(|row| match column {
                0 => text_width(&row.label),
                _ => text_width(&row.hint),
            })
            .max()
            .unwrap_or(0);
        if column == 0 {
            width.max(10)
        } else {
            width
        }
    }

    fn description_width(&self, width: usize) -> usize {
        (width / 3).clamp(MIN_DESCRIPTION_WIDTH, self.max_description_width)
    }

    /// An empty hint column is dropped rather than padded, so a palette with no
    /// per-row hint reads as one column.
    fn hint_column_width(&self, label_width: usize, width: usize) -> usize {
        let raw = self.column_width(1);
        if raw == 0 {
            return 0;
        }
        let available = width.saturating_sub(label_width + 3 + self.description_width(width));
        if available < 3 {
            0
        } else {
            raw.min(available)
        }
    }

    /// Rows scroll around the selection once they overflow the budget.
    fn scroll_start(&self, selected: usize, visible: usize) -> usize {
        if self.rows.len() > visible {
            selected
                .saturating_sub(visible / 2)
                .min(self.rows.len() - visible)
        } else {
            0
        }
    }
}
