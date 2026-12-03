use crossterm::style::Color;

use crate::markdown::{Align, Span, Style};

use super::wrap::{push_span_merged, spans_width, wrap_spans};
use super::RenderedLine;

pub(super) fn render_table(
    aligns: &[Align],
    header: &[Vec<Span>],
    rows: &[Vec<Vec<Span>>],
    width: usize,
    base: Style,
    out: &mut Vec<RenderedLine>,
) {
    let columns = header
        .len()
        .max(rows.iter().map(|row| row.len()).max().unwrap_or(0));
    if columns == 0 {
        return;
    }

    let mut natural = vec![1usize; columns];
    for (column, cell) in header.iter().enumerate() {
        natural[column] = natural[column].max(spans_width(cell));
    }
    for row in rows {
        for (column, cell) in row.iter().enumerate() {
            natural[column] = natural[column].max(spans_width(cell));
        }
    }

    let separators = 3 * columns + 1;
    let available = width.saturating_sub(separators).max(columns);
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

    let border = Style::fg(Color::DarkGrey);
    out.push(table_border("┌", "┬", "┐", &widths, border));
    if !header.is_empty() {
        render_table_row(header, &widths, aligns, true, base, out);
        if !rows.is_empty() {
            out.push(table_border("├", "┼", "┤", &widths, border));
        }
    }
    for row in rows {
        render_table_row(row, &widths, aligns, false, base, out);
    }
    out.push(table_border("└", "┴", "┘", &widths, border));
}

fn table_border(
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

fn render_table_row(
    cells: &[Vec<Span>],
    widths: &[usize],
    aligns: &[Align],
    header: bool,
    base: Style,
    out: &mut Vec<RenderedLine>,
) {
    let cell_style = if header {
        base.merge(Style {
            bold: true,
            ..Style::default()
        })
    } else {
        base
    };

    let mut wrapped: Vec<Vec<Vec<Span>>> = Vec::with_capacity(widths.len());
    for (column, cell_width) in widths.iter().enumerate() {
        let empty = Vec::new();
        let cell = cells.get(column).unwrap_or(&empty);
        wrapped.push(wrap_cell(cell, *cell_width, cell_style));
    }

    let height = wrapped.iter().map(Vec::len).max().unwrap_or(1);
    for row_index in 0..height {
        let mut spans = Vec::new();
        push_span_merged(&mut spans, Span::new("│", Style::fg(Color::DarkGrey)));

        for (column, cell_width) in widths.iter().enumerate() {
            let content = wrapped[column].get(row_index).cloned().unwrap_or_default();
            let padding = cell_width.saturating_sub(spans_width(&content));
            let (left, right) = match aligns.get(column).copied().unwrap_or(Align::Left) {
                Align::Left => (0, padding),
                Align::Right => (padding, 0),
                Align::Center => (padding / 2, padding - padding / 2),
            };

            push_span_merged(&mut spans, Span::new(" ", base));
            if left > 0 {
                push_span_merged(&mut spans, Span::new(" ".repeat(left), base));
            }
            for span in content {
                push_span_merged(&mut spans, span);
            }
            if right > 0 {
                push_span_merged(&mut spans, Span::new(" ".repeat(right), base));
            }
            push_span_merged(&mut spans, Span::new(" ", base));
            push_span_merged(&mut spans, Span::new("│", Style::fg(Color::DarkGrey)));
        }

        out.push(RenderedLine { spans });
    }
}

fn wrap_cell(spans: &[Span], width: usize, base: Style) -> Vec<Vec<Span>> {
    let mut lines = Vec::new();
    wrap_spans(spans, width, &[], &[], base, &mut lines);
    lines.into_iter().map(|line| line.spans).collect()
}
