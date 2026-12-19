//! Centered boxed list shared by the session and shell pickers.
//!
//! Rows scroll around the selection, so a long list stays usable, and the box
//! is clipped to the terminal width.

use std::io::{self, Write};

use crossterm::style::Color;

use crate::markdown::{Span, Style};

use super::draw_spans;
use super::wrap::{clip_to_width, push_span_merged, spans_width, text_width};

/// A centered boxed list over the transcript.
pub(super) struct Panel<'a> {
    title: &'a str,
    rows: &'a [String],
    /// `usize::MAX` means no selection: a read-only list draws without a
    /// highlight instead of `min()` collapsing it onto the last row and making
    /// a static item look like the cursor position.
    selected: usize,
    empty: &'a str,
    width: usize,
    bottom_row: usize,
    /// Optional cap used by pickers whose list should leave the transcript
    /// visible even when the provider returns a large number of entries.
    max_rows: Option<usize>,
}

impl<'a> Panel<'a> {
    pub(super) fn new(
        title: &'a str,
        rows: &'a [String],
        selected: usize,
        empty: &'a str,
        width: usize,
        bottom_row: usize,
    ) -> Self {
        Self {
            title,
            rows,
            selected,
            empty,
            width,
            bottom_row,
            max_rows: None,
        }
    }

    /// Caps the number of rows shown without changing the picker navigation
    /// list. This keeps large provider lists from turning into a full-screen
    /// overlay; the selection still scrolls through every item.
    pub(super) fn with_max_rows(mut self, max_rows: usize) -> Self {
        self.max_rows = Some(max_rows.max(1));
        self
    }

    /// Draws nothing when the area is too small for a box.
    pub(super) fn draw(&self, out: &mut impl Write) -> io::Result<()> {
        let Some(area) = self.area() else {
            return Ok(());
        };
        let inner = self.width().saturating_sub(4);
        let visible = self.visible();
        let empty_row = self.rows.is_empty();
        let top = self.geometry(area).top;
        let margin = vec![Span::new(" ".repeat(self.left()), Style::default())];
        let border = Style::fg(Color::DarkGrey);

        self.draw_top_border(out, top, &margin, border)?;

        if empty_row {
            self.draw_row(
                out,
                top + 1,
                inner,
                &margin,
                &[Span::new(
                    format!("  {}", self.empty),
                    Style {
                        fg: Some(Color::DarkGrey),
                        italic: true,
                        ..Style::default()
                    },
                )],
                border,
            )?;
        } else {
            let start = self.scroll_start(visible);
            for (offset, row) in self.rows[start..start + visible].iter().enumerate() {
                let is_selected = self.selected != usize::MAX && start + offset == self.selected;
                let marker = if is_selected { "▸ " } else { "  " };
                let style = if is_selected {
                    Style {
                        bg: Some(Color::DarkGrey),
                        bold: true,
                        ..Style::default()
                    }
                } else {
                    Style::default()
                };
                self.draw_row(
                    out,
                    top + 1 + offset,
                    inner,
                    &margin,
                    &[Span::new(
                        clip_to_width(&format!("{marker}{row}"), inner),
                        style,
                    )],
                    border,
                )?;
            }
        }

        self.draw_bottom_border(out, top, visible, empty_row, &margin, border)
    }

    /// `None` when the space above the composer cannot hold a box.
    fn area(&self) -> Option<usize> {
        let area = self.bottom_row.saturating_sub(1);
        (area >= 3 && self.width() >= 10).then_some(area)
    }

    fn width(&self) -> usize {
        self.width.min(88)
    }

    fn left(&self) -> usize {
        (self.width.saturating_sub(self.width())) / 2
    }

    fn visible(&self) -> usize {
        let max_rows = self.max_rows.unwrap_or(self.rows.len());
        self.area()
            .map(|area| {
                area.saturating_sub(2)
                    .max(1)
                    .min(max_rows)
                    .min(self.rows.len())
            })
            .unwrap_or(0)
    }

    /// The box's rows, so a caller can reserve the same space the draw uses.
    pub(super) fn geometry(&self, area: usize) -> PanelGeometry {
        let visible = self.visible();
        let height = visible + 2 + usize::from(self.rows.is_empty());
        PanelGeometry {
            width: self.width(),
            height,
            top: 1 + area.saturating_sub(height) / 2,
            left: self.left(),
        }
    }

    /// Rows scroll around the selection once they overflow the budget.
    fn scroll_start(&self, visible: usize) -> usize {
        let selected = self.selected.min(self.rows.len().saturating_sub(1));
        if self.rows.len() > visible {
            selected
                .saturating_sub(visible / 2)
                .min(self.rows.len() - visible)
        } else {
            0
        }
    }

    fn draw_top_border(
        &self,
        out: &mut impl Write,
        top: usize,
        margin: &[Span],
        border: Style,
    ) -> io::Result<()> {
        let title = clip_to_width(self.title, self.width().saturating_sub(4));
        let title_style = Style {
            fg: Some(Color::Cyan),
            bold: true,
            ..Style::default()
        };
        let mut spans = margin.to_vec();
        push_span_merged(&mut spans, Span::new("┌", border));
        push_span_merged(&mut spans, Span::new(title.clone(), title_style));
        let fill = self.width().saturating_sub(2 + text_width(&title));
        push_span_merged(&mut spans, Span::new("─".repeat(fill), border));
        push_span_merged(&mut spans, Span::new("┐", border));
        draw_spans(out, top, self.width, &spans)
    }

    fn draw_bottom_border(
        &self,
        out: &mut impl Write,
        top: usize,
        visible: usize,
        empty_row: bool,
        margin: &[Span],
        border: Style,
    ) -> io::Result<()> {
        let mut spans = margin.to_vec();
        push_span_merged(&mut spans, Span::new("└", border));
        push_span_merged(
            &mut spans,
            Span::new("─".repeat(self.width().saturating_sub(2)), border),
        );
        push_span_merged(&mut spans, Span::new("┘", border));
        draw_spans(
            out,
            top + 1 + usize::from(empty_row) + visible,
            self.width,
            &spans,
        )
    }

    /// One bordered row: content padded to the inner width. It never clears the
    /// terminal, so a pane beside the transcript leaves it untouched.
    #[allow(clippy::too_many_arguments)]
    fn draw_row(
        &self,
        out: &mut impl Write,
        row: usize,
        inner: usize,
        margin: &[Span],
        content: &[Span],
        border: Style,
    ) -> io::Result<()> {
        let mut spans = margin.to_vec();
        push_span_merged(&mut spans, Span::new("│", border));
        push_span_merged(&mut spans, Span::new(" ", Style::default()));
        let used = spans_width(content);
        for span in content {
            push_span_merged(&mut spans, span.clone());
        }
        if used < inner {
            let pad_style = content.first().map(|span| span.style).unwrap_or_default();
            push_span_merged(&mut spans, Span::new(" ".repeat(inner - used), pad_style));
        }
        push_span_merged(&mut spans, Span::new(" ", Style::default()));
        push_span_merged(&mut spans, Span::new("│", border));
        draw_spans(out, row, self.width, &spans)
    }
}

/// Where a boxed list lands, so a caller can reserve the space a draw uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PanelGeometry {
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) top: usize,
    pub(super) left: usize,
}
