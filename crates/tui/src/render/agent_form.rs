//! Rendering for the interactive agent creation form (`/agents add` in the TUI).
//!
//! Each step of the form is drawn as a centered boxed panel over the transcript.

use std::io::{self, Write};

use crossterm::style::Color;

use crate::app::{AgentForm, AgentFormStep};
use crate::markdown::{Span, Style};

use super::draw_spans;
use super::wrap::{clip_to_width, push_span_merged, spans_width, text_width};

const FORM_WIDTH: usize = 86;

/// Draws the agent creation form over the transcript.
pub(super) fn draw_agent_form(
    out: &mut impl Write,
    app: &crate::app::App,
    width: usize,
    bottom_row: usize,
) -> io::Result<()> {
    let Some(form) = app.agent_form() else {
        return Ok(());
    };

    let area = bottom_row.saturating_sub(1);
    if area < 4 || width < 20 {
        return Ok(());
    }

    let panel_width = width.min(FORM_WIDTH);
    let inner = panel_width.saturating_sub(4);
    let title = match form.step {
        AgentFormStep::Name => " Create Agent — Name ",
        AgentFormStep::Description => " Create Agent — Description ",
        AgentFormStep::Model => " Create Agent — Preferred Model ",
        AgentFormStep::Provider => " Create Agent — Preferred Provider ",
        AgentFormStep::Generate => " Create Agent — System Prompt ",
        AgentFormStep::Review => " Create Agent — Review ",
        AgentFormStep::Permissions => " Create Agent — Permissions ",
        AgentFormStep::Done => " Create Agent — Saved ",
    };

    let border = Style::fg(Color::DarkGrey);
    let title_style = Style {
        fg: Some(Color::Cyan),
        bold: true,
        ..Style::default()
    };
    let margin = vec![Span::new(" ".repeat((width.saturating_sub(panel_width)) / 2), Style::default())];

    // Compute how many text rows we need for the body so we can center the box.
    // The text-editing steps draw `app.input()` at `inner - 4` (same as
    // draw_text_rows), so we must measure at that width to keep the box
    // aligned with what gets drawn. Cap the box to the space above the status
    // line so a very long field cannot run off the screen.
    let desired_body_rows = form_body_rows(form, app, inner);
    // Top border + body + help + bottom border.
    let panel_height = (desired_body_rows + 3).min(area).max(4);
    let body_rows = panel_height.saturating_sub(3).max(1);
    let top = 1 + area.saturating_sub(panel_height) / 2;
    let left = (width - panel_width) / 2;

    // Top border
    let mut top_spans = margin.clone();
    push_span_merged(&mut top_spans, Span::new("┌", border));
    push_span_merged(&mut top_spans, Span::new(title, title_style));
    let fill = panel_width.saturating_sub(2 + text_width(title));
    push_span_merged(&mut top_spans, Span::new("─".repeat(fill), border));
    push_span_merged(&mut top_spans, Span::new("┐", border));
    draw_spans(out, top, width, &top_spans)?;

    // Body
    let mut row = top + 1;
    draw_form_body(out, app, form, width, left, inner, border, body_rows, &mut row)?;

    // Help line
    let row = top + 1 + body_rows;
    let help = form.help();
    let help_span = Span::new(
        clip_to_width(&format!("  {}", help), inner.saturating_sub(2)),
        Style {
            fg: Some(Color::DarkGrey),
            italic: true,
            ..Style::default()
        },
    );
    let mut help_spans = margin.clone();
    push_span_merged(&mut help_spans, Span::new("│", border));
    push_span_merged(&mut help_spans, Span::new(" ", Style::default()));
    let used = spans_width(&[help_span.clone()]);
    push_span_merged(&mut help_spans, help_span);
    if used < inner {
        let pad_style = Style::default();
        push_span_merged(
            &mut help_spans,
            Span::new(" ".repeat(inner - used), pad_style),
        );
    }
    push_span_merged(&mut help_spans, Span::new(" ", Style::default()));
    push_span_merged(&mut help_spans, Span::new("│", border));
    draw_spans(out, row, width, &help_spans)?;

    // Bottom border
    let mut bottom_spans = margin;
    push_span_merged(&mut bottom_spans, Span::new("└", border));
    push_span_merged(
        &mut bottom_spans,
        Span::new("─".repeat(panel_width.saturating_sub(2)), border),
    );
    push_span_merged(&mut bottom_spans, Span::new("┘", border));
    draw_spans(out, row + 1, width, &bottom_spans)?;

    Ok(())
}

/// Width used for wrapping text-editing rows (matches draw_text_rows).
const TEXT_WRAP_PAD: usize = 4;

/// How many rows the form body needs at the given inner width.
fn form_body_rows(form: &AgentForm, app: &crate::app::App, inner: usize) -> usize {
    use std::cmp::max;

    // Text-editing width is inner - 4 because draw_text_rows wraps at
    // `inner.saturating_sub(4)` (four columns of padding inside the box).
    let text_width = inner.saturating_sub(TEXT_WRAP_PAD);

    match form.step {
        AgentFormStep::Name => {
            let label_rows = 1;
            // Show whatever the user is typing (app.input), not just the
            // stored form.name (which is only set on Enter).
            let value_text = app.input();
            let value_rows = wrapped_count(value_text, text_width);
            let error_rows = if form.error.is_some() { 1 } else { 0 };
            label_rows + max(value_rows, 1) + error_rows
        }
        AgentFormStep::Description => {
            let label_rows = 1;
            let value_text = app.input();
            let value_rows = wrapped_count(value_text, text_width);
            let error_rows = if form.error.is_some() { 1 } else { 0 };
            label_rows + max(value_rows, 1) + error_rows
        }
        AgentFormStep::Model => {
            let label_rows = 1;
            let value_text = app.input();
            let value_rows = wrapped_count(value_text, text_width);
            let error_rows = if form.error.is_some() { 1 } else { 0 };
            label_rows + max(value_rows, 1) + error_rows
        }
        AgentFormStep::Provider => {
            let label_rows = 1;
            let value_text = app.input();
            let value_rows = wrapped_count(value_text, text_width);
            let error_rows = if form.error.is_some() { 1 } else { 0 };
            label_rows + max(value_rows, 1) + error_rows
        }
        AgentFormStep::Generate => {
            let label_rows = 1;
            let value_text = app.input();
            let value_rows = wrapped_count(value_text, text_width);
            let gen_rows = if form.generating { 1 } else { 0 };
            let error_rows = if form.error.is_some() { 1 } else { 0 };
            label_rows + max(value_rows, 1) + gen_rows + error_rows
        }
        AgentFormStep::Review => {
            let text_width = inner.saturating_sub(TEXT_WRAP_PAD);
            let name_rows = 1;
            // Wrapped so a longer description or prompt stays readable instead
            // of being clipped at the right edge.
            let desc_rows = wrapped_label_rows(
                &format!("Description: {}", form.description),
                text_width,
            )
            .len();
            let model_rows = if form.model.is_some() { 1 } else { 0 };
            let provider_rows = if form.provider.is_some() { 1 } else { 0 };
            let prompt_rows = wrapped_label_rows(
                &format!("System prompt: {}", form.system_prompt),
                text_width,
            )
            .len();
            // Hint line is always drawn.
            name_rows + desc_rows + model_rows + provider_rows + prompt_rows + 1
        }
        AgentFormStep::Permissions => {
            // Each permission rule is one row (or one "no rules" note); plus
            // header and hint.
            let rule_rows = form.permissions.len().max(1);
            1 + rule_rows + 1
        }
        AgentFormStep::Done => 2,
    }
}

/// How many wrapped rows a string needs at the given width (at least 1).
fn wrapped_count(text: &str, width: usize) -> usize {
    text_rows(text, width).len()
}

/// Wraps `text` at `width` display columns, preserving explicit newlines
/// (including a trailing empty line). Returns at least one row.
fn text_rows(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = Vec::new();
    for line in text.split('\n') {
        if line.is_empty() {
            rows.push(String::new());
            continue;
        }
        let mut remaining = line;
        while !remaining.is_empty() {
            let (chunk, rest) = split_at_width(remaining, width);
            if chunk.is_empty() {
                // A padding character wider than the row: take it anyway so
                // the loop always makes progress.
                let mut chars = remaining.chars();
                if let Some(ch) = chars.next() {
                    rows.push(ch.to_string());
                    remaining = chars.as_str();
                    continue;
                }
                break;
            }
            rows.push(chunk.to_string());
            remaining = rest;
        }
    }
    if rows.is_empty() {
        rows.push(String::new());
    }
    rows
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

/// Draws at most `max_rows` rows of the form body starting at `*row`. Content
/// past the limit is dropped, so a very long field cannot draw over the help
/// line, bottom border, or status line.
fn draw_form_body(
    out: &mut impl Write,
    app: &crate::app::App,
    form: &AgentForm,
    width: usize,
    left: usize,
    inner: usize,
    border: Style,
    max_rows: usize,
    row: &mut usize,
) -> io::Result<()> {
    let margin = vec![Span::new(" ".repeat(left), Style::default())];
    let body_end = row.saturating_add(max_rows);

    macro_rules! label {
        ($label:expr) => {
            if *row < body_end {
                draw_label_row(out, *row, width, left, inner, border, $label)?;
                *row += 1;
            }
        };
    }
    macro_rules! text {
        ($text:expr) => {
            if *row < body_end {
                let drawn = draw_text_rows(
                    out,
                    *row,
                    width,
                    left,
                    inner,
                    border,
                    $text,
                    body_end - *row,
                )?;
                *row += drawn;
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
                let mut spans = margin.clone();
                push_span_merged(&mut spans, Span::new("│", border));
                push_span_merged(&mut spans, Span::new(" ", Style::default()));
                push_span_merged(&mut spans, Span::new(content, $style));
                draw_spans(out, *row, width, &spans)?;
                *row += 1;
            }
        }};
    }

    match form.step {
        AgentFormStep::Name => {
            label!("Agent name:");
            // Draw app.input() (what the user is typing) instead of only the
            // stored form.name, which is only set on Enter.
            text!(app.input());
            error!();
        }
        AgentFormStep::Description => {
            label!("Brief description:");
            text!(app.input());
            error!();
        }
        AgentFormStep::Model => {
            label!("Preferred model:");
            text!(app.input());
            error!();
        }
        AgentFormStep::Provider => {
            label!("Preferred provider:");
            text!(app.input());
            error!();
        }
        AgentFormStep::Generate => {
            label!("AI-generated system prompt:");
            text!(app.input());
            if form.generating {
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

            row_line!(
                "  ←/h back  ·  Enter choose permissions  ·  Esc cancel.",
                Style {
                    fg: Some(Color::DarkGrey),
                    italic: true,
                    ..Style::default()
                }
            );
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
                    let allow = if rule.allow { "✓" } else { "○" };
                    let kind_label = match rule.kind {
                        permissions::ActionKind::ReadFile => "read",
                        permissions::ActionKind::WriteFile => "write",
                        permissions::ActionKind::RunCommand => "command",
                        permissions::ActionKind::Network => "network",
                    };
                    // The line already begins with the marker, so don't prepend it again.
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
            row_line!(
                "  ↑/↓ move  ·  Space toggle allow/deny  ·  A toggle allow-all  ·  Enter save  ·  Esc cancel",
                Style {
                    fg: Some(Color::DarkGrey),
                    italic: true,
                    ..Style::default()
                }
            );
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

fn draw_label_row(
    out: &mut impl Write,
    row: usize,
    width: usize,
    left: usize,
    inner: usize,
    border: Style,
    label: &str,
) -> io::Result<()> {
    let margin = vec![Span::new(" ".repeat(left), Style::default())];
    let content = clip_to_width(&format!("  {}", label), inner.saturating_sub(2));
    let content_span = Span::new(
        content.clone(),
        Style {
            bold: true,
            ..Style::default()
        },
    );
    let used = spans_width(&[content_span.clone()]);
    let mut spans = margin.clone();
    push_span_merged(&mut spans, Span::new("│", border));
    push_span_merged(&mut spans, Span::new(" ", Style::default()));
    push_span_merged(&mut spans, content_span);
    if used < inner {
        push_span_merged(&mut spans, Span::new(" ".repeat(inner - used), Style::default()));
    }
    push_span_merged(&mut spans, Span::new(" ", Style::default()));
    push_span_merged(&mut spans, Span::new("│", border));
    draw_spans(out, row, width, &spans)
}

/// Draws pre-wrapped label rows (from `wrapped_label_rows`), stopping after
/// `max_rows`. Returns how many rows were drawn.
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
    let margin = vec![Span::new(" ".repeat(left), Style::default())];
    let count = lines.len().min(max_rows.max(1));
    for (index, line) in lines[..count].iter().enumerate() {
        let content_span = Span::new(
            clip_to_width(line, inner.saturating_sub(2)),
            Style {
                bold: true,
                ..Style::default()
            },
        );
        let used = spans_width(&[content_span.clone()]);
        let mut spans = margin.clone();
        push_span_merged(&mut spans, Span::new("│", border));
        push_span_merged(&mut spans, Span::new(" ", Style::default()));
        push_span_merged(&mut spans, content_span);
        if used < inner {
            push_span_merged(&mut spans, Span::new(" ".repeat(inner - used), Style::default()));
        }
        push_span_merged(&mut spans, Span::new(" ", Style::default()));
        push_span_merged(&mut spans, Span::new("│", border));
        draw_spans(out, row + index, width, &spans)?;
    }
    Ok(count)
}

/// Draws up to `max_rows` wrapped rows for a text field. When the text is
/// taller than the available space, the last rows stay visible so the most
/// recently typed text is not hidden. Returns how many rows were drawn.
fn draw_text_rows(
    out: &mut impl Write,
    row: usize,
    width: usize,
    left: usize,
    inner: usize,
    border: Style,
    text: &str,
    max_rows: usize,
) -> io::Result<usize> {
    let margin = vec![Span::new(" ".repeat(left), Style::default())];
    // Match form_body_rows: wrap at inner - 4 so the measured height matches
    // what is actually drawn.
    let available = inner.saturating_sub(TEXT_WRAP_PAD);
    let rows = text_rows(text, available);
    let max_rows = max_rows.max(1);
    let start = rows.len().saturating_sub(max_rows);
    let visible = &rows[start..];

    for (index, line) in visible.iter().enumerate() {
        let content = clip_to_width(&format!("    {}", line), inner);
        let content_span = Span::new(content, Style::default());
        let used = spans_width(&[content_span.clone()]);
        let mut spans = margin.clone();
        push_span_merged(&mut spans, Span::new("│", border));
        push_span_merged(&mut spans, Span::new(" ", Style::default()));
        push_span_merged(&mut spans, content_span);
        if used < inner {
            push_span_merged(&mut spans, Span::new(" ".repeat(inner - used), Style::default()));
        }
        push_span_merged(&mut spans, Span::new(" ", Style::default()));
        push_span_merged(&mut spans, Span::new("│", border));
        draw_spans(out, row + index, width, &spans)?;
    }
    Ok(visible.len())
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

fn draw_error_row(
    out: &mut impl Write,
    row: usize,
    width: usize,
    left: usize,
    inner: usize,
    border: Style,
    error: &str,
) -> io::Result<()> {
    let margin = vec![Span::new(" ".repeat(left), Style::default())];
    let content = clip_to_width(&format!("  ✗ {}", error), inner.saturating_sub(2));
    let style = Style {
        fg: Some(Color::Red),
        bold: true,
        ..Style::default()
    };
    let content_span = Span::new(content.clone(), style);
    let used = spans_width(&[content_span.clone()]);
    let mut spans = margin.clone();
    push_span_merged(&mut spans, Span::new("│", border));
    push_span_merged(&mut spans, Span::new(" ", Style::default()));
    push_span_merged(&mut spans, content_span);
    if used < inner {
        push_span_merged(&mut spans, Span::new(" ".repeat(inner - used), Style::default()));
    }
    push_span_merged(&mut spans, Span::new(" ", Style::default()));
    push_span_merged(&mut spans, Span::new("│", border));
    draw_spans(out, row, width, &spans)
}
