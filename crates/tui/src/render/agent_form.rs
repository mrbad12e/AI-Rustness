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
    // aligned with what gets drawn.
    let body_rows = form_body_rows(form, app, inner);
    let panel_height = body_rows + 4; // title + body + help + border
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
    draw_form_body(out, app, form, width, left, inner, border, &mut row)?;

    // Help line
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
    row += 1;

    // Bottom border
    let mut bottom_spans = margin;
    push_span_merged(&mut bottom_spans, Span::new("└", border));
    push_span_merged(
        &mut bottom_spans,
        Span::new("─".repeat(panel_width.saturating_sub(2)), border),
    );
    push_span_merged(&mut bottom_spans, Span::new("┘", border));
    draw_spans(out, row, width, &bottom_spans)?;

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
            // Review draws labels clipped to one line each, so budget one row
            // per label regardless of wrapping (wrapped rows are never drawn).
            let name_rows = 1;
            let desc_rows = 1;
            let model_rows = if form.model.is_some() { 1 } else { 0 };
            let provider_rows = if form.provider.is_some() { 1 } else { 0 };
            let prompt_rows = 1;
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
    if text.is_empty() {
        return 1;
    }
    let mut rows = 0;
    for line in text.lines() {
        if line.is_empty() {
            rows += 1;
        } else {
            rows += (text_width(line) + width.saturating_sub(1)) / width;
        }
    }
    rows.max(1)
}

/// Draws the form body rows.
fn draw_form_body(
    out: &mut impl Write,
    app: &crate::app::App,
    form: &AgentForm,
    width: usize,
    left: usize,
    inner: usize,
    border: Style,
    row: &mut usize,
) -> io::Result<()> {
    let margin = vec![Span::new(" ".repeat(left), Style::default())];

    match form.step {
        AgentFormStep::Name => {
            draw_label_row(out, *row, width, left, inner, border, "Agent name:")?;
            *row += 1;
            // Draw app.input() (what the user is typing) instead of only the
            // stored form.name, which is only set on Enter. Wrap at inner - 4
            // to match draw_text_rows so the measured height matches.
            draw_text_rows(out, *row, width, left, inner, border, app.input())?;
            *row += wrapped_count(app.input(), inner.saturating_sub(TEXT_WRAP_PAD)).max(1);
            if let Some(error) = &form.error {
                draw_error_row(out, *row, width, left, inner, border, error)?;
                *row += 1;
            }
        }
        AgentFormStep::Description => {
            draw_label_row(out, *row, width, left, inner, border, "Brief description:")?;
            *row += 1;
            draw_text_rows(out, *row, width, left, inner, border, app.input())?;
            *row += wrapped_count(app.input(), inner.saturating_sub(TEXT_WRAP_PAD)).max(1);
            if let Some(error) = &form.error {
                draw_error_row(out, *row, width, left, inner, border, error)?;
                *row += 1;
            }
        }
        AgentFormStep::Model => {
            draw_label_row(out, *row, width, left, inner, border, "Preferred model:")?;
            *row += 1;
            draw_text_rows(out, *row, width, left, inner, border, app.input())?;
            *row += wrapped_count(app.input(), inner.saturating_sub(TEXT_WRAP_PAD)).max(1);
            if let Some(error) = &form.error {
                draw_error_row(out, *row, width, left, inner, border, error)?;
                *row += 1;
            }
        }
        AgentFormStep::Provider => {
            draw_label_row(out, *row, width, left, inner, border, "Preferred provider:")?;
            *row += 1;
            draw_text_rows(out, *row, width, left, inner, border, app.input())?;
            *row += wrapped_count(app.input(), inner.saturating_sub(TEXT_WRAP_PAD)).max(1);
            if let Some(error) = &form.error {
                draw_error_row(out, *row, width, left, inner, border, error)?;
                *row += 1;
            }
        }
        AgentFormStep::Generate => {
            draw_label_row(out, *row, width, left, inner, border, "AI-generated system prompt:")?;
            *row += 1;
            draw_text_rows(out, *row, width, left, inner, border, app.input())?;
            *row += wrapped_count(app.input(), inner.saturating_sub(TEXT_WRAP_PAD)).max(1);
            if form.generating {
                let generating = Span::new(
                    "  Generating… (the model is writing your system prompt)",
                    Style {
                        fg: Some(Color::DarkGrey),
                        italic: true,
                        ..Style::default()
                    },
                );
                let mut spans = margin.clone();
                push_span_merged(&mut spans, Span::new("│", border));
                push_span_merged(&mut spans, Span::new(" ", Style::default()));
                push_span_merged(&mut spans, generating);
                draw_spans(out, *row, width, &spans)?;
                *row += 1;
            }
            if let Some(error) = &form.error {
                draw_error_row(out, *row, width, left, inner, border, error)?;
                *row += 1;
            }
        }
        AgentFormStep::Review => {
            // Review draws labels clipped to one line each. Budget exactly one
            // row per label (the wrapped rows are never drawn).
            draw_label_row(out, *row, width, left, inner, border, &format!("Name: {}", form.name))?;
            *row += 1;
            draw_label_row(
                out,
                *row,
                width,
                left,
                inner,
                border,
                &format!("Description: {}", form.description),
            )?;
            *row += 1;
            if let Some(model) = &form.model {
                draw_label_row(
                    out,
                    *row,
                    width,
                    left,
                    inner,
                    border,
                    &format!("Preferred model: {model}"),
                )?;
                *row += 1;
            }
            if let Some(provider) = &form.provider {
                draw_label_row(
                    out,
                    *row,
                    width,
                    left,
                    inner,
                    border,
                    &format!("Preferred provider: {provider}"),
                )?;
                *row += 1;
            }
            draw_label_row(
                out,
                *row,
                width,
                left,
                inner,
                border,
                &format!("System prompt: {}", form.system_prompt),
            )?;
            *row += 1;
            let hint = Span::new(
                "  ←/h back  ·  Enter choose permissions  ·  Esc cancel.",
                Style {
                    fg: Some(Color::DarkGrey),
                    italic: true,
                    ..Style::default()
                },
            );
            let mut spans = margin.clone();
            push_span_merged(&mut spans, Span::new("│", border));
            push_span_merged(&mut spans, Span::new(" ", Style::default()));
            push_span_merged(&mut spans, hint);
            draw_spans(out, *row, width, &spans)?;
            *row += 1;
        }
        AgentFormStep::Permissions => {
            draw_label_row(out, *row, width, left, inner, border, "Grant permissions:")?;
            *row += 1;
            if form.permissions.is_empty() {
                let empty = Span::new(
                    "  (no rules: every tool action is allowed)",
                    Style {
                        fg: Some(Color::DarkGrey),
                        italic: true,
                        ..Style::default()
                    },
                );
                let mut spans = margin.clone();
                push_span_merged(&mut spans, Span::new("│", border));
                push_span_merged(&mut spans, Span::new(" ", Style::default()));
                push_span_merged(&mut spans, empty);
                draw_spans(out, *row, width, &spans)?;
                *row += 1;
            } else {
                for (index, rule) in form.permissions.iter().enumerate() {
                    let is_selected = index == form.permission_selected;
                    let marker = if is_selected { "▸ " } else { "  " };
                    let allow = if rule.allow { "✓" } else { "○" };
                    let kind_label = match rule.kind {
                        permissions::ActionKind::ReadFile => "read",
                        permissions::ActionKind::WriteFile => "write",
                        permissions::ActionKind::RunCommand => "command",
                        permissions::ActionKind::Network => "network",
                    };
                    // line already begins with marker, so don't prepend it again.
                    let line = format!(
                        "{}{} [{}] {}",
                        marker, allow, kind_label, rule.pattern
                    );
                    let content = clip_to_width(&line, inner);
                    let style = if is_selected {
                        Style {
                            bg: Some(Color::DarkGrey),
                            bold: true,
                            ..Style::default()
                        }
                    } else {
                        Style::default()
                    };
                    let mut spans = margin.clone();
                    push_span_merged(&mut spans, Span::new("│", border));
                    push_span_merged(&mut spans, Span::new(" ", Style::default()));
                    push_span_merged(&mut spans, Span::new(content, style));
                    draw_spans(out, *row, width, &spans)?;
                    *row += 1;
                }
            }
            let hint = Span::new(
                "  ↑/↓ move  ·  Space toggle allow/deny  ·  A toggle allow-all  ·  Enter save  ·  Esc cancel",
                Style {
                    fg: Some(Color::DarkGrey),
                    italic: true,
                    ..Style::default()
                },
            );
            let mut spans = margin.clone();
            push_span_merged(&mut spans, Span::new("│", border));
            push_span_merged(&mut spans, Span::new(" ", Style::default()));
            push_span_merged(&mut spans, hint);
            draw_spans(out, *row, width, &spans)?;
            *row += 1;
        }
        AgentFormStep::Done => {
            let saved = Span::new(
                "  Ready to save — press any key to create the agent.",
                Style {
                    fg: Some(Color::Green),
                    bold: true,
                    ..Style::default()
                },
            );
            let mut spans = margin.clone();
            push_span_merged(&mut spans, Span::new("│", border));
            push_span_merged(&mut spans, Span::new(" ", Style::default()));
            push_span_merged(&mut spans, saved);
            draw_spans(out, *row, width, &spans)?;
            *row += 1;
            let hint = Span::new(
                "  Enter/Esc saves and returns to chat.",
                Style {
                    fg: Some(Color::DarkGrey),
                    italic: true,
                    ..Style::default()
                },
            );
            let mut spans = margin;
            push_span_merged(&mut spans, Span::new("│", border));
            push_span_merged(&mut spans, Span::new(" ", Style::default()));
            push_span_merged(&mut spans, hint);
            draw_spans(out, *row, width, &spans)?;
            *row += 1;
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

fn draw_text_rows(
    out: &mut impl Write,
    row: usize,
    width: usize,
    left: usize,
    inner: usize,
    border: Style,
    text: &str,
) -> io::Result<()> {
    let margin = vec![Span::new(" ".repeat(left), Style::default())];
    // Match form_body_rows: wrap at inner - 4 so the measured height matches
    // what is actually drawn.
    let available = inner.saturating_sub(TEXT_WRAP_PAD);

    let mut current_row = row;
    let mut drew_any = false;
    for line in text.lines() {
        drew_any = true;
        if line.is_empty() {
            let mut spans = margin.clone();
            push_span_merged(&mut spans, Span::new("│", border));
            push_span_merged(&mut spans, Span::new(" ", Style::default()));
            push_span_merged(&mut spans, Span::new(" ".repeat(inner), Style::default()));
            push_span_merged(&mut spans, Span::new(" ", Style::default()));
            push_span_merged(&mut spans, Span::new("│", border));
            draw_spans(out, current_row, width, &spans)?;
            current_row += 1;
            continue;
        }
        let mut remaining = line;
        while !remaining.is_empty() {
            let (chunk, rest) = split_at_width(remaining, available);
            let content = clip_to_width(&format!("    {}", chunk), inner);
            let mut spans = margin.clone();
            push_span_merged(&mut spans, Span::new("│", border));
            push_span_merged(&mut spans, Span::new(" ", Style::default()));
            let content_span = Span::new(content.clone(), Style::default());
            let used = spans_width(&[content_span.clone()]);
            push_span_merged(&mut spans, content_span);
            if used < inner {
                push_span_merged(&mut spans, Span::new(" ".repeat(inner - used), Style::default()));
            }
            push_span_merged(&mut spans, Span::new(" ", Style::default()));
            push_span_merged(&mut spans, Span::new("│", border));
            draw_spans(out, current_row, width, &spans)?;
            current_row += 1;
            remaining = rest;
        }
    }
    if !drew_any {
        // `form_body_rows` budgets one row for an empty value; draw it so the
        // panel has no unpainted gap and its borders stay closed.
        let mut spans = margin.clone();
        push_span_merged(&mut spans, Span::new("│", border));
        push_span_merged(&mut spans, Span::new(" ", Style::default()));
        push_span_merged(&mut spans, Span::new(" ".repeat(inner), Style::default()));
        push_span_merged(&mut spans, Span::new(" ", Style::default()));
        push_span_merged(&mut spans, Span::new("│", border));
        draw_spans(out, current_row, width, &spans)?;
    }
    Ok(())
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
