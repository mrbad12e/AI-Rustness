//! Centered boxed list shared by the session and shell pickers.
//!
//! Rows scroll around the selection, so a long list stays usable, and the box
//! is clipped to the terminal width.

use std::io::{self, Write};

use crossterm::style::Color;

use crate::markdown::{Span, Style};

use super::draw_spans;
use super::wrap::{clip_to_width, push_span_merged, spans_width, text_width};

/// Draws a centered list over the transcript. `title` labels the box and
/// `empty` is shown instead of rows, so an open panel never looks broken.
pub(super) fn draw_panel(
    out: &mut impl Write,
    title: &str,
    rows: &[String],
    selected: usize,
    empty: &str,
    width: usize,
    bottom_row: usize,
) -> io::Result<()> {
    let area = bottom_row.saturating_sub(1);
    let panel_width = width.min(88);
    if area < 3 || panel_width < 10 {
        return Ok(());
    }

    let inner = panel_width - 4;
    let item_rows = area.saturating_sub(2).max(1);
    let visible = item_rows.min(rows.len());
    let empty_row = rows.is_empty();
    let panel_height = visible + 2 + usize::from(empty_row);
    let top = 1 + area.saturating_sub(panel_height) / 2;
    let left = (width - panel_width) / 2;

    let border = Style::fg(Color::DarkGrey);
    let title_style = Style {
        fg: Some(Color::Cyan),
        bold: true,
        ..Style::default()
    };
    let margin = vec![Span::new(" ".repeat(left), Style::default())];

    let title = clip_to_width(title, panel_width.saturating_sub(4));
    let mut top_spans = margin.clone();
    push_span_merged(&mut top_spans, Span::new("┌", border));
    push_span_merged(&mut top_spans, Span::new(title.clone(), title_style));
    let fill = panel_width.saturating_sub(2 + text_width(&title));
    push_span_merged(&mut top_spans, Span::new("─".repeat(fill), border));
    push_span_merged(&mut top_spans, Span::new("┐", border));
    draw_spans(out, top, width, &top_spans)?;

    // `usize::MAX` means "no selection": a read-only list (the permission
    // prompt) then draws without a highlight, instead of `min()` collapsing it
    // onto the last row and making a static item look like the current cursor
    // position.
    let no_selection = selected == usize::MAX;
    let selected = if no_selection {
        0
    } else {
        selected.min(rows.len().saturating_sub(1))
    };
    let start = if rows.len() > visible {
        selected
            .saturating_sub(visible / 2)
            .min(rows.len() - visible)
    } else {
        0
    };

    if empty_row {
        draw_panel_row(
            out,
            top + 1,
            width,
            inner,
            &margin,
            &[Span::new(
                format!("  {}", empty),
                Style {
                    fg: Some(Color::DarkGrey),
                    italic: true,
                    ..Style::default()
                },
            )],
            border,
        )?;
    } else {
        for (offset, row) in rows[start..start + visible].iter().enumerate() {
            let is_selected = !no_selection && start + offset == selected;
            let marker = if is_selected { "▸ " } else { "  " };
            let content = clip_to_width(&format!("{}{}", marker, row), inner);
            let style = if is_selected {
                Style {
                    bg: Some(Color::DarkGrey),
                    bold: true,
                    ..Style::default()
                }
            } else {
                Style::default()
            };
            draw_panel_row(
                out,
                top + 1 + offset,
                width,
                inner,
                &margin,
                &[Span::new(content, style)],
                border,
            )?;
        }
    }

    let mut bottom_spans = margin;
    push_span_merged(&mut bottom_spans, Span::new("└", border));
    push_span_merged(
        &mut bottom_spans,
        Span::new("─".repeat(panel_width.saturating_sub(2)), border),
    );
    push_span_merged(&mut bottom_spans, Span::new("┘", border));
    draw_spans(
        out,
        top + 1 + empty_row as usize + visible,
        width,
        &bottom_spans,
    )?;

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn draw_panel_row(
    out: &mut impl Write,
    row: usize,
    width: usize,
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
    draw_spans(out, row, width, &spans)
}
