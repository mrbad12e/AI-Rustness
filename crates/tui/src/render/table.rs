use crossterm::style::Color;

use crate::markdown::{Align, Span, Style};

use super::RenderedLine;
use super::wrap::{push_span_merged, spans_width, wrap_spans};

/// A Markdown table drawn as a bordered grid.
pub(super) struct Table<'a> {
    aligns: &'a [Align],
    header: &'a [Vec<Span>],
    rows: &'a [Vec<Vec<Span>>],
    base: Style,
}

impl<'a> Table<'a> {
    pub(super) fn new(
        aligns: &'a [Align],
        header: &'a [Vec<Span>],
        rows: &'a [Vec<Vec<Span>>],
        base: Style,
    ) -> Self {
        Self {
            aligns,
            header,
            rows,
            base,
        }
    }

    /// Appends the bordered rows to `out`, shrinking columns until the grid fits
    /// `width`.
    pub(super) fn draw(&self, width: usize, out: &mut Vec<RenderedLine>) {
        let widths = self.column_widths(width);
        if widths.is_empty() {
            return;
        }
        let border = Style::fg(Color::DarkGrey);
        out.push(self.border("┌", "┬", "┐", &widths, border));
        if !self.header.is_empty() {
            self.draw_row(self.header, &widths, true, out);
            if !self.rows.is_empty() {
                out.push(self.border("├", "┼", "┤", &widths, border));
            }
        }
        for row in self.rows {
            self.draw_row(row, &widths, false, out);
        }
        out.push(self.border("└", "┴", "┘", &widths, border));
    }

    /// One column per cell, at its widest content, narrowed by taking a column
    /// off the widest one until the separators fit.
    fn column_widths(&self, width: usize) -> Vec<usize> {
        let columns = self
            .header
            .len()
            .max(self.rows.iter().map(Vec::len).max().unwrap_or(0));
        if columns == 0 {
            return Vec::new();
        }

        let mut natural = vec![1usize; columns];
        for (column, cell) in self.header.iter().enumerate() {
            natural[column] = natural[column].max(spans_width(cell));
        }
        for row in self.rows {
            for (column, cell) in row.iter().enumerate() {
                natural[column] = natural[column].max(spans_width(cell));
            }
        }

        let available = width.saturating_sub(3 * columns + 1).max(columns);
        let mut widths = natural;
        while widths.iter().sum::<usize>() > available {
            let Some((index, _)) = widths
                .iter()
                .enumerate()
                .filter(|(_, column)| **column > 1)
                .max_by_key(|(_, column)| **column)
            else {
                break;
            };
            widths[index] -= 1;
        }
        widths
    }

    fn border(
        &self,
        left: &str,
        middle: &str,
        right: &str,
        widths: &[usize],
        style: Style,
    ) -> RenderedLine {
        let mut spans = Vec::new();
        push_span_merged(&mut spans, Span::new(left, style));
        for (index, width) in widths.iter().enumerate() {
            push_span_merged(&mut spans, Span::new("─".repeat(width + 2), style));
            if index + 1 < widths.len() {
                push_span_merged(&mut spans, Span::new(middle, style));
            }
        }
        push_span_merged(&mut spans, Span::new(right, style));
        RenderedLine { spans }
    }

    /// One logical row, which may span several terminal rows when a cell wraps.
    fn draw_row(
        &self,
        cells: &[Vec<Span>],
        widths: &[usize],
        header: bool,
        out: &mut Vec<RenderedLine>,
    ) {
        let cell_style = if header {
            self.base.merge(Style {
                bold: true,
                ..Style::default()
            })
        } else {
            self.base
        };

        let wrapped: Vec<Vec<Vec<Span>>> = widths
            .iter()
            .enumerate()
            .map(|(column, cell_width)| {
                let empty = Vec::new();
                let cell = cells.get(column).unwrap_or(&empty);
                let mut lines = Vec::new();
                wrap_spans(cell, *cell_width, &[], &[], cell_style, &mut lines);
                lines.into_iter().map(|line| line.spans).collect()
            })
            .collect();

        let height = wrapped.iter().map(Vec::len).max().unwrap_or(1);
        for row_index in 0..height {
            let mut spans = Vec::new();
            push_span_merged(&mut spans, Span::new("│", Style::fg(Color::DarkGrey)));
            for (column, cell_width) in widths.iter().enumerate() {
                let content = wrapped[column].get(row_index).cloned().unwrap_or_default();
                let padding = cell_width.saturating_sub(spans_width(&content));
                let (left, right) = match self.aligns.get(column).copied().unwrap_or(Align::Left) {
                    Align::Left => (0, padding),
                    Align::Right => (padding, 0),
                    Align::Center => (padding / 2, padding - padding / 2),
                };
                push_span_merged(&mut spans, Span::new(" ", self.base));
                push_span_merged(&mut spans, Span::new(" ".repeat(left), self.base));
                for span in content {
                    push_span_merged(&mut spans, span);
                }
                push_span_merged(&mut spans, Span::new(" ".repeat(right), self.base));
                push_span_merged(&mut spans, Span::new(" ", self.base));
                push_span_merged(&mut spans, Span::new("│", Style::fg(Color::DarkGrey)));
            }
            out.push(RenderedLine { spans });
        }
    }
}
