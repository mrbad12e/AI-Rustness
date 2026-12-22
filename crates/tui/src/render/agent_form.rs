//! Rendering for the interactive agent creation form (`/agents add` in the TUI).
//!
//! The form is a dedicated screen: the chat transcript, status line, and input
//! are hidden while it is open, and each step gets the full terminal area with
//! its own field cursor.

use std::io::{self, Write};

use crossterm::style::Color;

use crate::app::{AgentForm, AgentFormStep, App};
use crate::markdown::{Span, Style};

use super::input::InputLayout;
use super::wrap::{clip_to_width, push_span_merged, spans_width, text_width};
use super::{Cursor, draw_spans};

const FORM_WIDTH: usize = 86;
/// Room left for the box border and padding when wrapping "Label: value" rows.
const TEXT_WRAP_PAD: usize = 4;

/// The full-screen form, drawn as one centred box with a header and a help row.
struct FormView<'a> {
    form: &'a AgentForm,
    app: &'a App,
    width: usize,
    height: usize,
}

impl<'a> FormView<'a> {
    fn new(form: &'a AgentForm, app: &'a App, width: usize, height: usize) -> Self {
        Self {
            form,
            app,
            width: width.max(1),
            height: height.max(1),
        }
    }

    /// Draws the screen and returns where the cursor belongs: inside the active
    /// text field, or hidden on a screen with no editable field.
    fn draw(&self, out: &mut impl Write) -> io::Result<Cursor> {
        self.draw_header(out)?;
        if self.height < 5 || self.width < 20 {
            self.draw_help(out)?;
            return Ok(Cursor::hidden());
        }

        let box_top = 1;
        let box_bottom = self.height.saturating_sub(2).max(box_top + 2);
        let panel_width = self.width.min(FORM_WIDTH);
        let inner = panel_width.saturating_sub(4);
        let left = (self.width - panel_width) / 2;
        let border = Style::fg(Color::DarkGrey);

        self.draw_top_border(out, box_top, panel_width, left, border)?;

        let mut row = box_top + 1;
        let mut cursor = None;
        self.draw_body(out, left, inner, border, box_bottom, &mut row, &mut cursor)?;
        // Fill the remaining body rows with the box's side borders so the screen
        // looks like one panel instead of a cropped overlay.
        while row < box_bottom {
            self.draw_box_row(out, row, left, inner, border, &[])?;
            row += 1;
        }

        self.draw_bottom_border(out, box_bottom, panel_width, left, border)?;
        self.draw_help(out)?;
        Ok(cursor.unwrap_or_else(Cursor::hidden))
    }

    fn title(&self) -> String {
        let panel_width = self.width.min(FORM_WIDTH);
        clip_to_width(
            &format!(" Create Agent — {} ", self.form.step_label()),
            panel_width.saturating_sub(2),
        )
    }

    fn draw_header(&self, out: &mut impl Write) -> io::Result<()> {
        let header = format!(
            " Agent builder  ·  step {} of 7  ·  {} ",
            self.form.step_number(),
            self.form.step_label()
        );
        draw_spans(
            out,
            0,
            self.width,
            &[Span::new(
                clip_to_width(&header, self.width),
                Style {
                    fg: Some(Color::Cyan),
                    bold: true,
                    ..Style::default()
                },
            )],
        )
    }

    fn draw_help(&self, out: &mut impl Write) -> io::Result<()> {
        let row = self.height.saturating_sub(1);
        draw_spans(
            out,
            row,
            self.width,
            &[Span::new(
                clip_to_width(&format!("  {}", self.form.help()), self.width),
                Style {
                    fg: Some(Color::DarkGrey),
                    italic: true,
                    ..Style::default()
                },
            )],
        )
    }

    fn draw_top_border(
        &self,
        out: &mut impl Write,
        row: usize,
        panel_width: usize,
        left: usize,
        border: Style,
    ) -> io::Result<()> {
        let title = self.title();
        let title_style = Style {
            fg: Some(Color::Cyan),
            bold: true,
            ..Style::default()
        };
        let mut spans = vec![Span::new(" ".repeat(left), Style::default())];
        push_span_merged(&mut spans, Span::new("┌", border));
        push_span_merged(&mut spans, Span::new(title.clone(), title_style));
        let fill = panel_width.saturating_sub(2 + text_width(&title));
        push_span_merged(&mut spans, Span::new("─".repeat(fill), border));
        push_span_merged(&mut spans, Span::new("┐", border));
        draw_spans(out, row, self.width, &spans)
    }

    fn draw_bottom_border(
        &self,
        out: &mut impl Write,
        row: usize,
        panel_width: usize,
        left: usize,
        border: Style,
    ) -> io::Result<()> {
        let mut spans = vec![Span::new(" ".repeat(left), Style::default())];
        push_span_merged(&mut spans, Span::new("└", border));
        push_span_merged(
            &mut spans,
            Span::new("─".repeat(panel_width.saturating_sub(2)), border),
        );
        push_span_merged(&mut spans, Span::new("┘", border));
        draw_spans(out, row, self.width, &spans)
    }

    /// One bordered row, padding `content` to the panel's inner width.
    fn draw_box_row(
        &self,
        out: &mut impl Write,
        row: usize,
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
        draw_spans(out, row, self.width, &spans)
    }

    /// A row of content clipped to the box, unless the body is full.
    fn draw_row_line(
        &self,
        out: &mut impl Write,
        row: usize,
        left: usize,
        inner: usize,
        border: Style,
        body_end: usize,
        content: String,
        style: Style,
    ) -> io::Result<()> {
        if row >= body_end {
            return Ok(());
        }
        let content = clip_to_width(&content, inner.saturating_sub(2));
        self.draw_box_row(out, row, left, inner, border, &[Span::new(content, style)])
    }

    /// The bold label row a text field sits under.
    fn draw_label_row(
        &self,
        out: &mut impl Write,
        row: usize,
        left: usize,
        inner: usize,
        border: Style,
        body_end: usize,
        label: &str,
    ) -> io::Result<()> {
        self.draw_row_line(
            out,
            row,
            left,
            inner,
            border,
            body_end,
            format!("  {label}"),
            Style {
                bold: true,
                ..Style::default()
            },
        )
    }

    fn draw_error_row(
        &self,
        out: &mut impl Write,
        row: usize,
        left: usize,
        inner: usize,
        border: Style,
        body_end: usize,
        error: &str,
    ) -> io::Result<()> {
        self.draw_row_line(
            out,
            row,
            left,
            inner,
            border,
            body_end,
            format!("  ✗ {error}"),
            Style {
                fg: Some(Color::Red),
                bold: true,
                ..Style::default()
            },
        )
    }

    /// Pre-wrapped "Label: value" rows, stopping when the body is full. Returns
    /// how many rows were drawn.
    fn draw_wrapped_label_rows(
        &self,
        out: &mut impl Write,
        row: usize,
        left: usize,
        inner: usize,
        border: Style,
        body_end: usize,
        lines: &[String],
    ) -> io::Result<usize> {
        let count = lines.len().min(body_end.saturating_sub(row).max(1));
        for (index, line) in lines[..count].iter().enumerate() {
            self.draw_row_line(
                out,
                row + index,
                left,
                inner,
                border,
                body_end,
                line.clone(),
                Style {
                    bold: true,
                    ..Style::default()
                },
            )?;
        }
        Ok(count)
    }

    /// The current step's rows: a label, a text field, an error, and whatever
    /// the step itself shows.
    fn draw_body(
        &self,
        out: &mut impl Write,
        left: usize,
        inner: usize,
        border: Style,
        body_end: usize,
        row: &mut usize,
        cursor: &mut Option<Cursor>,
    ) -> io::Result<()> {
        match self.form.step {
            AgentFormStep::Name => {
                self.text_step(
                    out,
                    left,
                    inner,
                    border,
                    body_end,
                    row,
                    cursor,
                    "Agent name:",
                    "e.g. code-reviewer",
                )?;
            }
            AgentFormStep::Description => {
                self.text_step(
                    out,
                    left,
                    inner,
                    border,
                    body_end,
                    row,
                    cursor,
                    "Brief description:",
                    "What is this agent for?",
                )?;
            }
            AgentFormStep::Model => {
                self.text_step(
                    out,
                    left,
                    inner,
                    border,
                    body_end,
                    row,
                    cursor,
                    "Preferred model:",
                    "blank = keep session default",
                )?;
            }
            AgentFormStep::Provider => {
                self.text_step(
                    out,
                    left,
                    inner,
                    border,
                    body_end,
                    row,
                    cursor,
                    "Preferred provider:",
                    "blank = keep session default",
                )?;
            }
            AgentFormStep::Generate => {
                self.text_step(
                    out,
                    left,
                    inner,
                    border,
                    body_end,
                    row,
                    cursor,
                    "AI-generated system prompt:",
                    "System prompt",
                )?;
                if self.form.generating {
                    self.draw_row_line(
                        out,
                        *row,
                        left,
                        inner,
                        border,
                        body_end,
                        "  Generating… (the model is writing your system prompt)".to_string(),
                        Style {
                            fg: Some(Color::DarkGrey),
                            italic: true,
                            ..Style::default()
                        },
                    )?;
                    *row += 1;
                }
                self.draw_error(out, left, inner, border, body_end, row)?;
            }
            AgentFormStep::Review => self.draw_review(out, left, inner, border, body_end, row)?,
            AgentFormStep::Permissions => {
                self.draw_permissions(out, left, inner, border, body_end, row)?;
            }
            AgentFormStep::Done => {
                self.draw_row_line(
                    out,
                    *row,
                    left,
                    inner,
                    border,
                    body_end,
                    "  Ready to save — press any key to create the agent.".to_string(),
                    Style {
                        fg: Some(Color::Green),
                        bold: true,
                        ..Style::default()
                    },
                )?;
                *row += 1;
                self.draw_row_line(
                    out,
                    *row,
                    left,
                    inner,
                    border,
                    body_end,
                    "  Enter/Esc saves and returns to chat.".to_string(),
                    Style {
                        fg: Some(Color::DarkGrey),
                        italic: true,
                        ..Style::default()
                    },
                )?;
                *row += 1;
            }
        }
        Ok(())
    }

    /// A step that is one label plus one editable field plus its error row.
    fn text_step(
        &self,
        out: &mut impl Write,
        left: usize,
        inner: usize,
        border: Style,
        body_end: usize,
        row: &mut usize,
        cursor: &mut Option<Cursor>,
        label: &str,
        placeholder: &str,
    ) -> io::Result<()> {
        self.draw_label_row(out, *row, left, inner, border, body_end, label)?;
        *row += 1;
        let (drawn, position) =
            self.draw_field(out, *row, left, inner, border, body_end, placeholder)?;
        *row += drawn;
        *cursor = Some(position);
        self.draw_error(out, left, inner, border, body_end, row)
    }

    fn draw_error(
        &self,
        out: &mut impl Write,
        left: usize,
        inner: usize,
        border: Style,
        body_end: usize,
        row: &mut usize,
    ) -> io::Result<()> {
        if let Some(error) = &self.form.error {
            self.draw_error_row(out, *row, left, inner, border, body_end, error)?;
            *row += 1;
        }
        Ok(())
    }

    /// The review step: every field as a wrapped `Label: value` row.
    fn draw_review(
        &self,
        out: &mut impl Write,
        left: usize,
        inner: usize,
        border: Style,
        body_end: usize,
        row: &mut usize,
    ) -> io::Result<()> {
        let text_width = inner.saturating_sub(TEXT_WRAP_PAD);
        self.draw_label_row(
            out,
            *row,
            left,
            inner,
            border,
            body_end,
            &format!("Name: {}", self.form.name),
        )?;
        *row += 1;

        let description = wrapped_label_rows(
            &format!("Description: {}", self.form.description),
            text_width,
        );
        *row +=
            self.draw_wrapped_label_rows(out, *row, left, inner, border, body_end, &description)?;

        if let Some(model) = &self.form.model {
            self.draw_label_row(
                out,
                *row,
                left,
                inner,
                border,
                body_end,
                &format!("Preferred model: {model}"),
            )?;
            *row += 1;
        }
        if let Some(provider) = &self.form.provider {
            self.draw_label_row(
                out,
                *row,
                left,
                inner,
                border,
                body_end,
                &format!("Preferred provider: {provider}"),
            )?;
            *row += 1;
        }

        let prompt = wrapped_label_rows(
            &format!("System prompt: {}", self.form.system_prompt),
            text_width,
        );
        *row += self.draw_wrapped_label_rows(out, *row, left, inner, border, body_end, &prompt)?;
        Ok(())
    }

    /// The permissions step: one row per rule, or a note when none are selected.
    fn draw_permissions(
        &self,
        out: &mut impl Write,
        left: usize,
        inner: usize,
        border: Style,
        body_end: usize,
        row: &mut usize,
    ) -> io::Result<()> {
        self.draw_label_row(
            out,
            *row,
            left,
            inner,
            border,
            body_end,
            "Grant permissions:",
        )?;
        *row += 1;
        if self.form.permissions.is_empty() {
            self.draw_row_line(
                out,
                *row,
                left,
                inner,
                border,
                body_end,
                "  (no rules: every tool action is allowed)".to_string(),
                Style {
                    fg: Some(Color::DarkGrey),
                    italic: true,
                    ..Style::default()
                },
            )?;
            return Ok(());
        }
        for (index, rule) in self.form.permissions.iter().enumerate() {
            if *row >= body_end {
                break;
            }
            let is_selected = index == self.form.permission_selected;
            let marker = if is_selected { "▸ " } else { "  " };
            let allow = match rule.decision {
                permissions::Decision::Allow => "✓",
                permissions::Decision::Ask => "?",
                permissions::Decision::Deny => "○",
            };
            let kind = match rule.kind {
                permissions::ActionKind::ReadFile => "read",
                permissions::ActionKind::WriteFile => "write",
                permissions::ActionKind::RunCommand => "command",
                permissions::ActionKind::Network => "network",
                permissions::ActionKind::Tool => "tool",
            };
            let style = if is_selected {
                Style {
                    bg: Some(Color::DarkGrey),
                    bold: true,
                    ..Style::default()
                }
            } else {
                Style::default()
            };
            self.draw_row_line(
                out,
                *row,
                left,
                inner,
                border,
                body_end,
                format!("{marker}{allow} [{kind}] {}", rule.pattern),
                style,
            )?;
            *row += 1;
        }
        Ok(())
    }

    /// One text field as `❯ ...`, returning how many rows it used and the cursor
    /// position. The viewport follows the cursor when the value is taller than
    /// the rows left in the body.
    fn draw_field(
        &self,
        out: &mut impl Write,
        row: usize,
        left: usize,
        inner: usize,
        border: Style,
        body_end: usize,
        placeholder: &str,
    ) -> io::Result<(usize, Cursor)> {
        // `❯ ` is two columns, so the text area is `inner - 2`.
        let text_width = inner.saturating_sub(2).max(1);
        let layout = InputLayout::new(self.app.input(), text_width);
        let cursor_index = self
            .app
            .cursor()
            .min(layout.positions.len().saturating_sub(1));
        let (cursor_row, cursor_column) = layout.positions[cursor_index];
        let max_rows = body_end.saturating_sub(row).min(layout.rows.len());
        let start = cursor_row
            .saturating_sub(max_rows.saturating_sub(1))
            .min(layout.rows.len().saturating_sub(max_rows));
        let end = (start + max_rows).min(layout.rows.len());

        let cursor = Cursor::visible(
            (left + 4 + cursor_column).min(self.width.saturating_sub(1)) as u16,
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
            if self.app.input().is_empty() && first_visible {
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
            self.draw_box_row(out, row + offset, left, inner, border, &spans)?;
        }
        Ok((end - start, cursor))
    }
}

/// Draws the full-screen agent creation form.
pub(super) fn draw_agent_form(
    out: &mut impl Write,
    app: &App,
    width: usize,
    height: usize,
) -> io::Result<Cursor> {
    let Some(form) = app.agent_form() else {
        return Ok(Cursor::hidden());
    };
    FormView::new(form, app, width, height).draw(out)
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
