//! Rendering for the interactive agent creation form (`/agents add` in the TUI).
//!
//! The form is a dedicated screen: the chat transcript, status line, and input
//! are hidden while it is open, and each step gets the full terminal area with
//! its own field cursor.

use std::io::{self, Write};

use crossterm::style::Color;

use crate::app::{AgentForm, AgentFormStep};
use crate::markdown::{Span, Style};

use super::input;
use super::wrap::{clip_to_width, push_span_merged, spans_width, text_width};
use super::{draw_spans, Cursor};

const FORM_WIDTH: usize = 86;
/// Width used for wrapping "Label: value" rows at the review step.
const TEXT_WRAP_PAD: usize = 4;

/// Draws the full-screen agent creation form and returns where the cursor
/// belongs (inside the active text field, or on the bottom help row).
pub(super) fn draw_agent_form(
    out: &mut impl Write,
    app: &crate::app::App,
    width: usize,
    height: usize,
) -> io::Result<Cursor> {
    let Some(form) = app.agent_form() else {
        return Ok(Cursor::hidden());
    };
    let width = width.max(1);
    let height = height.max(1);
    let status_row = height.saturating_sub(1);

    draw_header(out, width, form)?;

    if height < 5 || width < 20 {
        draw_help(out, width, status_row, &form.help())?;
        return Ok(Cursor::hidden());
    }

    let box_top = 1;
    let box_bottom = height.saturating_sub(2).max(box_top + 2);
    let panel_width = width.min(FORM_WIDTH);
    let inner = panel_width.saturating_sub(4);
    let left = (width - panel_width) / 2;
    let body_top = box_top + 1;
    let body_end = box_bottom;

    let border = Style::fg(Color::DarkGrey);
    let title = clip_to_width(
        &format!(" Create Agent — {} ", step_label(form.step)),
        panel_width.saturating_sub(2),
    );
    let title_style = Style {
        fg: Some(Color::Cyan),
        bold: true,
        ..Style::default()
    };

    // Top border
    let mut top_spans = vec![Span::new(
        " ".repeat(left),
        Style::default(),
    )];
    push_span_merged(&mut top_spans, Span::new("┌", border));
    push_span_merged(&mut top_spans, Span::new(title.clone(), title_style));
    let fill = panel_width.saturating_sub(2 + text_width(&title));
    push_span_merged(&mut top_spans, Span::new("─".repeat(fill), border));
    push_span_merged(&mut top_spans, Span::new("┐", border));
    draw_spans(out, box_top, width, &top_spans)?;

    // Body
    let mut row = body_top;
    let mut cursor = None;
    draw_form_body(
        out,
        app,
        form,
        width,
        left,
        inner,
        border,
        body_end,
        &mut row,
        &mut cursor,
    )?;
    // Fill the remaining body rows with the box's side borders so the screen
    // looks like one panel instead of a cropped overlay.
    while row < body_end {
        draw_box_row(out, row, width, left, inner, border, &[])?;
        row += 1;
    }

    // Bottom border
    let mut bottom_spans = vec![Span::new(
        " ".repeat(left),
        Style::default(),
    )];
    push_span_merged(&mut bottom_spans, Span::new("└", border));
    push_span_merged(
        &mut bottom_spans,
        Span::new("─".repeat(panel_width.saturating_sub(2)), border),
    );
    push_span_merged(&mut bottom_spans, Span::new("┘", border));
    draw_spans(out, box_bottom, width, &bottom_spans)?;

    draw_help(out, width, status_row, &form.help())?;

    Ok(cursor.unwrap_or_else(Cursor::hidden))
}

/// Draws the small header above the form box.
fn draw_header(out: &mut impl Write, width: usize, form: &AgentForm) -> io::Result<()> {
    let header = format!(
        " Agent builder  ·  step {} of 7  ·  {} ",
        step_number(form.step),
        step_label(form.step)
    );
    draw_spans(
        out,
        0,
        width,
        &[Span::new(
            clip_to_width(&header, width),
            Style {
                fg: Some(Color::Cyan),
                bold: true,
                ..Style::default()
            },
        )],
    )
}

/// Draws the step help at the bottom of the screen.
fn draw_help(out: &mut impl Write, width: usize, row: usize, help: &str) -> io::Result<()> {
    let text = clip_to_width(&format!("  {}", help), width);
    draw_spans(
        out,
        row,
        width,
        &[Span::new(
            text,
            Style {
                fg: Some(Color::DarkGrey),
                italic: true,
                ..Style::default()
            },
        )],
    )
}

fn step_label(step: AgentFormStep) -> &'static str {
    match step {
        AgentFormStep::Name => "Name",
        AgentFormStep::Description => "Description",
        AgentFormStep::Model => "Preferred Model",
        AgentFormStep::Provider => "Preferred Provider",
        AgentFormStep::Generate => "System Prompt",
        AgentFormStep::Review => "Review",
        AgentFormStep::Permissions => "Permissions",
        AgentFormStep::Done => "Saved",
    }
}

fn step_number(step: AgentFormStep) -> usize {
    match step {
        AgentFormStep::Name => 1,
        AgentFormStep::Description => 2,
        AgentFormStep::Model => 3,
        AgentFormStep::Provider => 4,
        AgentFormStep::Generate => 5,
        AgentFormStep::Review => 6,
        AgentFormStep::Permissions => 7,
        AgentFormStep::Done => 7,
    }
}

/// Draws at most `body_end - *row` rows of the form body starting at `*row`.
/// For text steps it records the cursor position inside the active field.
#[allow(clippy::too_many_arguments)]
fn draw_form_body(
    out: &mut impl Write,
    app: &crate::app::App,
    form: &AgentForm,
    width: usize,
    left: usize,
    inner: usize,
    border: Style,
    body_end: usize,
    row: &mut usize,
    cursor: &mut Option<Cursor>,
) -> io::Result<()> {
    macro_rules! label {
        ($label:expr) => {
            if *row < body_end {
                draw_label_row(out, *row, width, left, inner, border, $label)?;
                *row += 1;
            }
        };
    }
    macro_rules! field {
        ($placeholder:expr) => {
            if *row < body_end {
                let (drawn, position) = draw_form_input(
                    out,
                    app,
                    *row,
                    width,
                    left,
                    inner,
                    border,
                    body_end - *row,
                    $placeholder,
                )?;
                *row += drawn;
                *cursor = Some(position);
            }
        };
    }
    macro_rules! error {
        () => {
            if let Some(error) = &form.error {
                if *row < body_end {
                    draw_error_row(out, *row, width, left, inner, border, error)?;
                    *row += 1;
                }
            }
        };
    }
    macro_rules! row_line {
        ($content:expr, $style:expr) => {{
            if *row < body_end {
                let content = clip_to_width(&$content, inner.saturating_sub(2));
                draw_box_row(
                    out,
                    *row,
                    width,
                    left,
                    inner,
                    border,
                    &[Span::new(content, $style)],
                )?;
                *row += 1;
            }
        }};
    }

    match form.step {
        AgentFormStep::Name => {
            label!("Agent name:");
            field!("e.g. code-reviewer");
            error!();
        }
        AgentFormStep::Description => {
            label!("Brief description:");
            field!("What is this agent for?");
            error!();
        }
        AgentFormStep::Model => {
            label!("Preferred model:");
            field!("blank = keep session default");
            error!();
        }
        AgentFormStep::Provider => {
            label!("Preferred provider:");
            field!("blank = keep session default");
            error!();
        }
        AgentFormStep::Generate => {
            label!("AI-generated system prompt:");
            field!("System prompt");
            if form.generating && *row < body_end {
                row_line!(
                    "  Generating… (the model is writing your system prompt)",
                    Style {
                        fg: Some(Color::DarkGrey),
                        italic: true,
                        ..Style::default()
                    }
                );
            }
            error!();
        }
        AgentFormStep::Review => {
            let text_width = inner.saturating_sub(TEXT_WRAP_PAD);
            label!(&format!("Name: {}", form.name));

            let description =
                wrapped_label_rows(&format!("Description: {}", form.description), text_width);
            if *row < body_end {
                let drawn = draw_wrapped_label_rows(
                    out,
                    *row,
                    width,
                    left,
                    inner,
                    border,
                    &description,
                    body_end - *row,
                )?;
                *row += drawn;
            }

            if let Some(model) = &form.model {
                label!(&format!("Preferred model: {model}"));
            }
            if let Some(provider) = &form.provider {
                label!(&format!("Preferred provider: {provider}"));
            }

            let prompt =
                wrapped_label_rows(&format!("System prompt: {}", form.system_prompt), text_width);
            if *row < body_end {
                let drawn = draw_wrapped_label_rows(
                    out,
                    *row,
                    width,
                    left,
                    inner,
                    border,
                    &prompt,
                    body_end - *row,
                )?;
                *row += drawn;
            }
        }
        AgentFormStep::Permissions => {
            label!("Grant permissions:");
            if form.permissions.is_empty() {
                row_line!(
                    "  (no rules: every tool action is allowed)",
                    Style {
                        fg: Some(Color::DarkGrey),
                        italic: true,
                        ..Style::default()
                    }
                );
            } else {
                for (index, rule) in form.permissions.iter().enumerate() {
                    if *row >= body_end {
                        break;
                    }
                    let is_selected = index == form.permission_selected;
                    let marker = if is_selected { "▸ " } else { "  " };
                    let allow = match rule.decision {
                        permissions::Decision::Allow => "✓",
                        permissions::Decision::Ask => "?",
                        permissions::Decision::Deny => "○",
                    };
                    let kind_label = match rule.kind {
                        permissions::ActionKind::ReadFile => "read",
                        permissions::ActionKind::WriteFile => "write",
                        permissions::ActionKind::RunCommand => "command",
                        permissions::ActionKind::Network => "network",
                        permissions::ActionKind::Tool => "tool",
                    };
                    let content = format!(
                        "{}{} [{}] {}",
                        marker, allow, kind_label, rule.pattern
                    );
                    let style = if is_selected {
                        Style {
                            bg: Some(Color::DarkGrey),
                            bold: true,
                            ..Style::default()
                        }
                    } else {
                        Style::default()
                    };
                    row_line!(content, style);
                }
            }
        }
        AgentFormStep::Done => {
            row_line!(
                "  Ready to save — press any key to create the agent.",
                Style {
                    fg: Some(Color::Green),
                    bold: true,
                    ..Style::default()
                }
            );
            row_line!(
                "  Enter/Esc saves and returns to chat.",
                Style {
                    fg: Some(Color::DarkGrey),
                    italic: true,
                    ..Style::default()
                }
            );
        }
    }

    Ok(())
}

/// Draws one text field inside the form as `❯ ...` and returns how many rows
/// it used plus the cursor position. The viewport follows the cursor when the
/// value is taller than the available area.
#[allow(clippy::too_many_arguments)]
fn draw_form_input(
    out: &mut impl Write,
    app: &crate::app::App,
    row: usize,
    width: usize,
    left: usize,
    inner: usize,
    border: Style,
    max_rows: usize,
    placeholder: &str,
) -> io::Result<(usize, Cursor)> {
    // `❯ ` is two columns, so the text area is `inner - 2`.
    let text_width = inner.saturating_sub(2).max(1);
    let layout = input::layout(app.input(), text_width);
    let cursor_index = app.cursor().min(layout.positions.len().saturating_sub(1));
    let (cursor_row, cursor_column) = layout.positions[cursor_index];
    let max_rows = max_rows.max(1).min(layout.rows.len());
    let start = cursor_row
        .saturating_sub(max_rows.saturating_sub(1))
        .min(layout.rows.len().saturating_sub(max_rows));
    let end = (start + max_rows).min(layout.rows.len());

    let cursor = Cursor::visible(
        (left + 4 + cursor_column).min(width.saturating_sub(1)) as u16,
        (row + cursor_row.saturating_sub(start)) as u16,
    );

    for (offset, line) in layout.rows[start..end].iter().enumerate() {
        let first_visible = start + offset == 0;
        let prefix = if first_visible { "❯ " } else { "  " };
        let mut spans = vec![Span::new(
            prefix,
            Style {
                fg: Some(Color::Green),
                bold: true,
                ..Style::default()
            },
        )];
        if app.input().is_empty() && first_visible {
            spans.push(Span::new(
                placeholder.to_string(),
                Style {
                    fg: Some(Color::DarkGrey),
                    italic: true,
                    ..Style::default()
                },
            ));
        } else {
            spans.push(Span::new(line.clone(), Style::default()));
        }
        draw_box_row(out, row + offset, width, left, inner, border, &spans)?;
    }

    Ok((end - start, cursor))
}

fn draw_label_row(
    out: &mut impl Write,
    row: usize,
    width: usize,
    left: usize,
    inner: usize,
    border: Style,
    label: &str,
) -> io::Result<()> {
    let content = clip_to_width(&format!("  {}", label), inner.saturating_sub(2));
    draw_box_row(
        out,
        row,
        width,
        left,
        inner,
        border,
        &[Span::new(
            content,
            Style {
                bold: true,
                ..Style::default()
            },
        )],
    )
}

/// Draws pre-wrapped label rows (from `wrapped_label_rows`), stopping after
/// `max_rows`. Returns how many rows were drawn.
#[allow(clippy::too_many_arguments)]
fn draw_wrapped_label_rows(
    out: &mut impl Write,
    row: usize,
    width: usize,
    left: usize,
    inner: usize,
    border: Style,
    lines: &[String],
    max_rows: usize,
) -> io::Result<usize> {
    let count = lines.len().min(max_rows.max(1));
    for (index, line) in lines[..count].iter().enumerate() {
        let content = clip_to_width(line, inner.saturating_sub(2));
        draw_box_row(
            out,
            row + index,
            width,
            left,
            inner,
            border,
            &[Span::new(
                content,
                Style {
                    bold: true,
                    ..Style::default()
                },
            )],
        )?;
    }
    Ok(count)
}

fn draw_error_row(
    out: &mut impl Write,
    row: usize,
    width: usize,
    left: usize,
    inner: usize,
    border: Style,
    error: &str,
) -> io::Result<()> {
    let content = clip_to_width(&format!("  ✗ {}", error), inner.saturating_sub(2));
    draw_box_row(
        out,
        row,
        width,
        left,
        inner,
        border,
        &[Span::new(
            content,
            Style {
                fg: Some(Color::Red),
                bold: true,
                ..Style::default()
            },
        )],
    )
}

/// Draws one row inside the form box, padding `content` to the panel width.
fn draw_box_row(
    out: &mut impl Write,
    row: usize,
    width: usize,
    left: usize,
    inner: usize,
    border: Style,
    content: &[Span],
) -> io::Result<()> {
    let mut spans = vec![Span::new(" ".repeat(left), Style::default())];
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

/// Wraps a "Label: value" pair for the review step. The first row keeps the
/// label; continuation rows indent under the value.
fn wrapped_label_rows(label: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let prefix_len = label.find(':').map(|index| index + 2).unwrap_or(0);
    let (prefix, value) = label.split_at(prefix_len);
    let value = value.trim_start();
    let value_width = width.saturating_sub(prefix_len).max(1);

    let mut rows = Vec::new();
    let mut first = true;
    for physical_line in value.split('\n') {
        let mut remaining = physical_line;
        loop {
            let (chunk, rest) = split_at_width(remaining, value_width);
            let chunk = if chunk.is_empty() && !remaining.is_empty() {
                // Guarantee progress for an oversized width-2 character.
                let mut chars = remaining.chars();
                match chars.next() {
                    Some(ch) => {
                        remaining = chars.as_str();
                        ch.to_string()
                    }
                    None => String::new(),
                }
            } else {
                remaining = rest;
                chunk.to_string()
            };
            rows.push(if first {
                format!("  {}{}", prefix, chunk)
            } else {
                format!("  {:indent$}{}", "", chunk, indent = prefix_len)
            });
            first = false;
            if remaining.is_empty() {
                break;
            }
        }
    }
    if rows.is_empty() {
        rows.push(format!("  {}", prefix));
    }
    rows
}

/// Splits `text` at `width` display columns, returning the chunk and the rest.
fn split_at_width<'a>(text: &'a str, width: usize) -> (&'a str, &'a str) {
    let mut used = 0;
    for (byte_index, ch) in text.char_indices() {
        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + cw > width {
            return (&text[..byte_index], &text[byte_index..]);
        }
        used += cw;
    }
    (text, "")
}