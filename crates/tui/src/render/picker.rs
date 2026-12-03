use std::io::{self, Write};

use crossterm::style::Color;

use crate::app::Picker;
use crate::markdown::{Span, Style};

use super::wrap::{clip_to_width, push_span_merged, spans_width, text_width};
use super::draw_spans;

/// Draws a centered session list over the transcript area.
pub(super) fn draw_picker(
    out: &mut impl Write,
    picker: &Picker,
    width: usize,
    bottom_row: usize,
) -> io::Result<()> {
    let rows = bottom_row.saturating_sub(1);
    let panel_width = width.min(88);
    if rows < 3 || panel_width < 10 {
        return Ok(());
    }

    let inner = panel_width - 4;
    let item_rows = rows.saturating_sub(2).max(1);
    let visible = if picker.items.is_empty() {
        0
    } else {
        item_rows.min(picker.items.len())
    };
    let empty_row = picker.items.is_empty();
    let panel_height = visible + 2 + usize::from(empty_row);
    let top = 1 + rows.saturating_sub(panel_height) / 2;
    let left = (width - panel_width) / 2;

    let border = Style::fg(Color::DarkGrey);
    let title_style = Style {
        fg: Some(Color::Cyan),
        bold: true,
        ..Style::default()
    };
    let margin = vec![Span::new(" ".repeat(left), Style::default())];

    let title = if picker.items.is_empty() {
        " Sessions ".to_string()
    } else {
        format!(" Sessions {}/{} ", picker.selected + 1, picker.items.len())
    };
    let title = clip_to_width(&title, panel_width.saturating_sub(4));
    let mut top_spans = margin.clone();
    push_span_merged(&mut top_spans, Span::new("┌", border));
    push_span_merged(&mut top_spans, Span::new(title.clone(), title_style));
    let fill = panel_width.saturating_sub(2 + text_width(&title));
    push_span_merged(&mut top_spans, Span::new("─".repeat(fill), border));
    push_span_merged(&mut top_spans, Span::new("┐", border));
    draw_spans(out, top, width, &top_spans)?;

    let start = if picker.items.len() > visible {
        picker
            .selected
            .saturating_sub(visible / 2)
            .min(picker.items.len() - visible)
    } else {
        0
    };

    if empty_row {
        draw_picker_row(
            out,
            top + 1,
            width,
            inner,
            &margin,
            &[Span::new(
                "  No saved sessions yet.",
                Style {
                    fg: Some(Color::DarkGrey),
                    italic: true,
                    ..Style::default()
                },
            )],
            border,
        )?;
    } else {
        for (offset, choice) in picker.items[start..start + visible].iter().enumerate() {
            let selected = start + offset == picker.selected;
            let marker = if selected { "▸ " } else { "  " };
            let mut content = format!("{}{}", marker, choice.title);
            if !choice.detail.is_empty() {
                let detail = format!("  ·  {}", choice.detail);
                if text_width(&content) + text_width(&detail) <= inner {
                    content.push_str(&detail);
                }
            }
            let content = clip_to_width(&content, inner);
            let style = if selected {
                Style {
                    bg: Some(Color::DarkGrey),
                    bold: true,
                    ..Style::default()
                }
            } else {
                Style::default()
            };
            draw_picker_row(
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
fn draw_picker_row(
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
