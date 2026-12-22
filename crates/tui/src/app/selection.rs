//! Mouse selection and terminal clipboard text.

use crossterm::style::Color;
use unicode_width::UnicodeWidthChar;

use crate::markdown::{Span, Style};

use super::{App, RenderedLine};

/// The transcript rows visible in the last frame. Keeping the rendered lines
/// here lets a drag highlight and copy exactly what was on screen, even while a
/// streamed response keeps appending to the live transcript.
#[derive(Debug, Clone, Default)]
pub(crate) struct TranscriptSnapshot {
    pub(crate) top: usize,
    pub(crate) lines: Vec<RenderedLine>,
    pub(crate) selection: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct TranscriptDrag {
    pub(crate) start_row: usize,
    pub(crate) start_col: usize,
    pub(crate) end_row: usize,
    pub(crate) end_col: usize,
}

impl TranscriptDrag {
    /// The anchor and focus with the earlier one first, in row-major order.
    fn ordered(&self) -> (usize, usize, usize, usize) {
        if (self.start_row, self.start_col) <= (self.end_row, self.end_col) {
            (self.start_row, self.start_col, self.end_row, self.end_col)
        } else {
            (self.end_row, self.end_col, self.start_row, self.start_col)
        }
    }
}

pub(crate) enum SelectionResult {
    Copy(String),
    Click,
    None,
}

impl App {
    pub(crate) fn set_transcript_snapshot(&mut self, top: usize, lines: &[RenderedLine]) {
        let selection = self.transcript_snapshot.selection.take();
        self.transcript_snapshot = TranscriptSnapshot {
            top,
            lines: lines.to_vec(),
            selection,
        };
    }

    pub(crate) fn transcript_drag_active(&self) -> bool {
        self.transcript_drag.is_some()
    }

    pub(crate) fn transcript_snapshot_lines(&self) -> &[RenderedLine] {
        &self.transcript_snapshot.lines
    }

    /// The selected display-column range on `row`, as `[from, to)`.
    pub(crate) fn transcript_row_selection(&self, row: usize) -> Option<(usize, usize)> {
        let drag = self.transcript_drag.as_ref()?;
        let (first_row, first_col, last_row, last_col) = drag.ordered();
        if row < first_row || row > last_row {
            return None;
        }
        let from = if row == first_row { first_col } else { 0 };
        let to = if row == last_row {
            last_col.saturating_add(1)
        } else {
            usize::MAX
        };
        Some((from, to))
    }

    pub(crate) fn begin_transcript_drag(&mut self, row: usize, column: usize) -> bool {
        if !self.transcript_cell(row) {
            return false;
        }
        self.transcript_drag = Some(TranscriptDrag {
            start_row: row,
            start_col: column,
            end_row: row,
            end_col: column,
        });
        true
    }

    pub(crate) fn update_transcript_drag(&mut self, row: usize, column: usize) {
        let (top, last) = (self.transcript_snapshot.top, self.transcript_last_row());
        if let Some(drag) = self.transcript_drag.as_mut() {
            let row = row.clamp(top, last);
            drag.end_row = row;
            drag.end_col = column;
        }
    }

    pub(crate) fn finish_transcript_drag(&mut self, row: usize, column: usize) -> SelectionResult {
        let Some(mut drag) = self.transcript_drag.take() else {
            return SelectionResult::None;
        };
        if self.transcript_cell(row) {
            drag.end_row = row;
            drag.end_col = column;
        }
        if drag.start_row == drag.end_row && drag.start_col == drag.end_col {
            return SelectionResult::Click;
        }
        let text = self.selected_transcript_text(&drag);
        if text.is_empty() {
            SelectionResult::None
        } else {
            self.transcript_snapshot.selection = Some(text.clone());
            SelectionResult::Copy(text)
        }
    }

    fn transcript_last_row(&self) -> usize {
        self.transcript_snapshot
            .top
            .saturating_add(self.transcript_snapshot.lines.len().saturating_sub(1))
    }

    fn transcript_cell(&self, row: usize) -> bool {
        row >= self.transcript_snapshot.top && row <= self.transcript_last_row()
    }

    fn selected_transcript_text(&self, drag: &TranscriptDrag) -> String {
        let (first_row, first_col, last_row, last_col) = drag.ordered();
        let mut selected = String::new();
        for row in first_row..=last_row {
            let Some(line) = self
                .transcript_snapshot
                .lines
                .get(row.saturating_sub(self.transcript_snapshot.top))
            else {
                continue;
            };
            let from = if row == first_row { first_col } else { 0 };
            let to = if row == last_row {
                last_col.saturating_add(1)
            } else {
                usize::MAX
            };
            if !selected.is_empty() {
                selected.push('\n');
            }
            selected.push_str(&slice_display_width(&line.text(), from, to));
        }
        selected
            .lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n")
            .trim_end()
            .to_string()
    }
}

/// Repaints one rendered line with the selected cells highlighted.
pub(crate) fn highlight_line(line: &RenderedLine, from: usize, to: usize) -> RenderedLine {
    let mut spans: Vec<Span> = Vec::new();
    let mut column = 0usize;
    for span in &line.spans {
        for ch in span.text.chars() {
            let width = ch.width().unwrap_or(0);
            let end = column.saturating_add(width);
            let selected = end > from && column < to;
            let style = if selected {
                Style {
                    fg: Some(Color::Black),
                    bg: Some(Color::Cyan),
                    ..span.style
                }
            } else {
                span.style
            };
            if let Some(last) = spans.last_mut() {
                if last.style == style {
                    last.text.push(ch);
                    column = end;
                    continue;
                }
            }
            spans.push(Span::new(ch.to_string(), style));
            column = end;
        }
    }
    RenderedLine { spans }
}

fn slice_display_width(text: &str, from: usize, to: usize) -> String {
    let mut result = String::new();
    let mut column: usize = 0;
    for ch in text.chars() {
        let width = ch.width().unwrap_or(0);
        let end = column.saturating_add(width);
        if end > from && column < to {
            result.push(ch);
        }
        column = end;
        if column >= to {
            break;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str) -> RenderedLine {
        RenderedLine {
            spans: vec![Span::new(text, Style::default())],
        }
    }

    #[test]
    fn selection_preserves_rows_and_unicode() {
        let mut app = App::new("test");
        app.set_transcript_snapshot(1, &[line("hello"), line("世界")]);
        assert!(app.begin_transcript_drag(1, 1));
        app.update_transcript_drag(2, 4);
        let SelectionResult::Copy(text) = app.finish_transcript_drag(2, 4) else {
            panic!("expected copied text");
        };
        assert_eq!(text, "ello\n世界");
        assert_eq!(app.selection(), Some("ello\n世界"));
    }

    #[test]
    fn reverse_selection_produces_forward_text() {
        let mut app = App::new("test");
        app.set_transcript_snapshot(1, &[line("alpha"), line("beta")]);
        assert!(app.begin_transcript_drag(2, 3));
        app.update_transcript_drag(1, 1);
        let SelectionResult::Copy(text) = app.finish_transcript_drag(1, 1) else {
            panic!("expected copied text");
        };
        assert_eq!(text, "lpha\nbeta");
    }

    #[test]
    fn highlight_only_changes_selected_cells() {
        let highlighted = highlight_line(&line("hello"), 1, 4);
        let text: String = highlighted
            .spans
            .iter()
            .map(|span| span.text.as_str())
            .collect();
        assert_eq!(text, "hello");
        assert!(
            highlighted
                .spans
                .iter()
                .any(|span| span.style.bg == Some(Color::Cyan)),
            "{:?}",
            highlighted.spans
        );
        assert_eq!(highlighted.spans[0].style.bg, None);
    }
}
