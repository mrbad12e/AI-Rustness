//! Pure rendering: takes an [`App`] and writes ANSI to any writer.
//!
//! Transcript entries carry width-independent Markdown blocks. This module wraps
//! them for the current terminal width, so prose reflows on resize instead of
//! carrying stale line breaks. Wrapping is word-aware; only words wider than the
//! available space are split.

use std::io::{self, Write};

use crossterm::cursor::MoveTo;
use crossterm::queue;
use crossterm::style::{
    Attribute, Color, Print, ResetColor, SetAttribute, SetBackgroundColor, SetForegroundColor,
};
use crossterm::terminal::{Clear, ClearType};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::{App, Entry, Picker, Role};
use crate::markdown::{self, Align, Block, Span, Style};

const INPUT_PREFIX: &str = "❯ ";
const SPINNER: [char; 4] = ['|', '/', '-', '\\'];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub x: u16,
    pub y: u16,
}

/// One already-wrapped line of transcript.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RenderedLine {
    pub spans: Vec<Span>,
}

impl RenderedLine {
    pub fn text(&self) -> String {
        self.spans.iter().map(|span| span.text.as_str()).collect()
    }

    pub fn width(&self) -> usize {
        spans_width(&self.spans)
    }

    fn blank() -> Self {
        Self { spans: Vec::new() }
    }
}

/// Draws the whole screen and returns where the terminal cursor should sit.
pub fn draw(out: &mut impl Write, app: &mut App, width: u16, height: u16) -> io::Result<Cursor> {
    let width = width.max(1) as usize;
    let height = height.max(1) as usize;

    queue!(out, MoveTo(0, 0), Clear(ClearType::All))?;

    let status_y = height.saturating_sub(2);
    let input_y = height.saturating_sub(1);

    draw_text(
        out,
        0,
        width,
        Style {
            fg: Some(Color::Cyan),
            bold: true,
            ..Style::default()
        },
        app.title(),
    )?;

    let lines = wrapped_lines(app.entries(), width);
    let transcript_rows = status_y.saturating_sub(1);
    let max_scroll = lines.len().saturating_sub(transcript_rows);

    // When the reader is scrolled up and new output arrives below, grow the
    // offset by the same number of lines so the visible region stays put.
    // `revision` avoids doing this for a pure terminal resize.
    if !app.follow() && app.revision() != app.last_revision() {
        let growth = max_scroll.saturating_sub(app.last_max_scroll());
        if growth > 0 {
            app.set_rendered_scroll(app.scroll().saturating_add(growth));
        }
    }
    app.set_render_state(app.revision(), max_scroll);

    let scroll = app.scroll().min(max_scroll);
    app.set_rendered_scroll(scroll);
    let end = lines.len().saturating_sub(scroll);
    let start = end.saturating_sub(transcript_rows);
    for (row, line) in lines[start..end].iter().enumerate() {
        draw_spans(out, 1 + row, width, &line.spans)?;
    }

    if height >= 2 {
        draw_text(
            out,
            status_y,
            width,
            Style {
                fg: Some(Color::DarkGrey),
                ..Style::default()
            },
            &status_line(app, width),
        )?;
    }

    if let Some(picker) = app.picker() {
        draw_picker(out, picker, width, status_y)?;
    }

    draw_input(out, app, width, input_y)
}

/// Draws a centered session list over the transcript area.
fn draw_picker(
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

fn draw_input(out: &mut impl Write, app: &App, width: usize, row: usize) -> io::Result<Cursor> {
    let prefix_width = text_width(INPUT_PREFIX);
    let available = width.saturating_sub(prefix_width + 1).max(1);

    let chars: Vec<char> = app.input().chars().collect();
    let cursor = app.cursor().min(chars.len());

    let mut start = cursor;
    let mut used = 0;
    while start > 0 {
        let char_width = char_width(chars[start - 1]);
        if used + char_width > available {
            break;
        }
        used += char_width;
        start -= 1;
    }

    let mut end = cursor;
    while end < chars.len() {
        let char_width = char_width(chars[end]);
        if used + char_width > available {
            break;
        }
        used += char_width;
        end += 1;
    }

    let visible: String = chars[start..end].iter().collect();
    let cursor_column: usize = chars[start..cursor].iter().map(|ch| char_width(*ch)).sum();

    let mut spans = vec![Span::new(
        INPUT_PREFIX,
        Style {
            fg: Some(Color::Green),
            bold: true,
            ..Style::default()
        },
    )];
    if visible.is_empty() {
        spans.push(Span::new(
            "Type a message…",
            Style {
                fg: Some(Color::DarkGrey),
                italic: true,
                ..Style::default()
            },
        ));
    } else {
        spans.push(Span::new(visible, Style::default()));
    }
    draw_spans(out, row, width, &spans)?;

    let x = (prefix_width + cursor_column).min(width.saturating_sub(1)) as u16;
    Ok(Cursor { x, y: row as u16 })
}

fn draw_text(
    out: &mut impl Write,
    row: usize,
    width: usize,
    style: Style,
    text: &str,
) -> io::Result<()> {
    draw_spans(out, row, width, &[Span::new(text, style)])
}

fn draw_spans(out: &mut impl Write, row: usize, width: usize, spans: &[Span]) -> io::Result<()> {
    queue!(out, MoveTo(0, row as u16), Clear(ClearType::UntilNewLine))?;

    let mut remaining = width;
    for span in spans {
        if remaining == 0 {
            break;
        }
        let text = clip_to_width(&span.text, remaining);
        if text.is_empty() {
            continue;
        }
        let used = text_width(&text);
        queue!(out, ResetColor, SetAttribute(Attribute::Reset))?;
        if let Some(background) = span.style.bg {
            queue!(out, SetBackgroundColor(background))?;
        }
        if let Some(foreground) = span.style.fg {
            queue!(out, SetForegroundColor(foreground))?;
        }
        if span.style.bold {
            queue!(out, SetAttribute(Attribute::Bold))?;
        }
        if span.style.italic {
            queue!(out, SetAttribute(Attribute::Italic))?;
        }
        if span.style.underline {
            queue!(out, SetAttribute(Attribute::Underlined))?;
        }
        if span.style.crossed {
            queue!(out, SetAttribute(Attribute::CrossedOut))?;
        }
        if span.style.dim {
            queue!(out, SetAttribute(Attribute::Dim))?;
        }
        queue!(out, Print(text))?;
        remaining = remaining.saturating_sub(used);
    }

    queue!(out, ResetColor, SetAttribute(Attribute::Reset))
}

fn status_line(app: &App, width: usize) -> String {
    if app.picker().is_some() {
        return clip_to_width("Sessions  ·  ↑/↓ move  ·  Enter open  ·  Esc close", width);
    }

    let modes = format!(
        "thinking:{}  stream:{}",
        if app.thinking() { "ON" } else { "OFF" },
        if app.stream() { "ON" } else { "OFF" }
    );
    let state = if app.busy() {
        let spinner = SPINNER[(app.tick_count() as usize) % SPINNER.len()];
        format!("{} working…  {}", spinner, modes)
    } else {
        format!(
            "{}  Enter send  ↑↓/PgUp/PgDn scroll  Ctrl-S sessions  Ctrl-T thinking  Ctrl-C quit",
            modes
        )
    };
    let state = if app.scroll() > 0 {
        format!("{}  ↑ scrolled (Ctrl-End bottom)", state)
    } else {
        state
    };
    clip_to_width(&state, width)
}

fn role_style(role: Role) -> Style {
    match role {
        Role::User => Style::fg(Color::Green),
        Role::Assistant => Style::default(),
        Role::Thinking => Style {
            fg: Some(Color::DarkGrey),
            italic: true,
            ..Style::default()
        },
        Role::ToolCall => Style {
            fg: Some(Color::Cyan),
            bold: true,
            ..Style::default()
        },
        Role::Tool => Style::fg(Color::DarkGrey),
        Role::Error => Style::fg(Color::Red),
        Role::Warning => Style::fg(Color::Yellow),
        Role::Info => Style::fg(Color::DarkCyan),
    }
}

/// Gutter widths are deliberately tiny: assistant text uses the full terminal,
/// user turns get a two-column marker, and tool/thinking lines get a rule.
fn role_prefixes(role: Role) -> (&'static str, &'static str) {
    match role {
        Role::User => ("▌ ", "  "),
        Role::Assistant => ("", ""),
        Role::Thinking => ("│ ", "│ "),
        Role::ToolCall => ("→ ", "  "),
        Role::Tool => ("│ ", "│ "),
        Role::Error => ("! ", "  "),
        Role::Warning => ("! ", "  "),
        Role::Info => ("· ", "  "),
    }
}

/// Wraps transcript entries to `width` display cells.
pub fn wrapped_lines(entries: &[Entry], width: usize) -> Vec<RenderedLine> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut previous: Option<Role> = None;

    for entry in entries {
        let gap = !lines.is_empty()
            && (entry.role == Role::User
                || (entry.role == Role::Assistant
                    && matches!(previous, Some(Role::Tool | Role::ToolCall | Role::Thinking)))
                || (entry.role == Role::ToolCall && previous == Some(Role::Assistant)));
        if gap {
            lines.push(RenderedLine::blank());
        }

        let base = role_style(entry.role);
        render_blocks(&entry.blocks, entry.role, base, width, &mut lines);
        previous = Some(entry.role);
    }

    while lines.last().is_some_and(|line| line.spans.is_empty()) {
        lines.pop();
    }
    lines
}

fn render_blocks(
    blocks: &[Block],
    role: Role,
    base: Style,
    width: usize,
    out: &mut Vec<RenderedLine>,
) {
    let mut previous: Option<&Block> = None;
    for block in blocks {
        if previous.is_some()
            && needs_gap(previous.expect("checked above"), block)
            && !out.last().is_some_and(|line| line.spans.is_empty())
        {
            out.push(RenderedLine::blank());
        }

        match block {
            Block::Paragraph(spans) => {
                let (first, _) = role_prefixes(role);
                let marker_style = if role == Role::User {
                    base.merge(Style {
                        bold: true,
                        ..Style::default()
                    })
                } else {
                    base
                };
                let first = limit_prefix(first, marker_style, width);
                let rest = prefix_padding(&first, base);
                wrap_spans(spans, width, &first, &rest, base, out);
            }
            Block::Heading { level, spans } => {
                let style = base.merge(markdown::heading_style(*level));
                let (first, _) = role_prefixes(role);
                let first = limit_prefix(first, style, width);
                let rest = prefix_padding(&first, style);
                wrap_spans(spans, width, &first, &rest, style, out);
            }
            Block::Preformatted { lines } => {
                render_hard_lines(lines, width, base, base, out);
            }
            Block::Code { lines, .. } => {
                let content = base.merge(Style::fg(Color::Green));
                let gutter = base.merge(Style::fg(Color::DarkGrey));
                render_hard_lines(lines, width, content, gutter, out);
            }
            Block::Quote(spans) => {
                let style = base.merge(Style {
                    fg: Some(Color::DarkGrey),
                    italic: true,
                    ..Style::default()
                });
                let first = limit_prefix("│ ", style, width);
                let rest = limit_prefix("│ ", style, width);
                wrap_spans(spans, width, &first, &rest, style, out);
            }
            Block::ListItem {
                marker,
                depth,
                spans,
            } => {
                let indent = " ".repeat((depth * 2).min(width.saturating_sub(2)));
                let prefix = format!("{}{}", indent, marker);
                let marker_style = base.merge(Style {
                    fg: Some(Color::Cyan),
                    bold: true,
                    ..Style::default()
                });
                let first = limit_prefix(&prefix, marker_style, width);
                let rest = prefix_padding(&first, base);
                wrap_spans(spans, width, &first, &rest, base, out);
            }
            Block::Table {
                aligns,
                header,
                rows,
            } => render_table(aligns, header, rows, width, base, out),
            Block::Rule => {
                let style = base.merge(Style::fg(Color::DarkGrey));
                out.push(RenderedLine {
                    spans: vec![Span::new("─".repeat(width), style)],
                });
            }
        }
        previous = Some(block);
    }
}

fn needs_gap(previous: &Block, current: &Block) -> bool {
    match (previous, current) {
        (
            Block::ListItem {
                marker: previous,
                depth: previous_depth,
                ..
            },
            Block::ListItem {
                marker: current,
                depth: current_depth,
                ..
            },
        ) => {
            // Keep list items tight, but separate two top-level lists of
            // different kinds (e.g. ordered followed by unordered).
            *previous_depth == 0
                && *current_depth == 0
                && ordered_marker(previous) != ordered_marker(current)
        }
        _ => true,
    }
}

fn ordered_marker(marker: &str) -> bool {
    marker.chars().next().is_some_and(|ch| ch.is_ascii_digit())
}

fn limit_prefix(text: &str, style: Style, width: usize) -> Vec<Span> {
    if text.is_empty() {
        return Vec::new();
    }
    let max = width.saturating_sub(1).max(1);
    vec![Span::new(clip_to_width(text, max), style)]
}

fn prefix_padding(prefix: &[Span], style: Style) -> Vec<Span> {
    let width = spans_width(prefix);
    if width == 0 {
        Vec::new()
    } else {
        vec![Span::new(" ".repeat(width), style)]
    }
}

fn render_hard_lines(
    lines: &[String],
    width: usize,
    content_style: Style,
    gutter_style: Style,
    out: &mut Vec<RenderedLine>,
) {
    let prefix = limit_prefix("│ ", gutter_style, width);
    let prefix_width = spans_width(&prefix);
    let available = width.saturating_sub(prefix_width).max(1);

    for line in lines {
        let expanded = expand_tabs(line);
        if expanded.is_empty() {
            out.push(RenderedLine {
                spans: prefix.clone(),
            });
            continue;
        }

        let mut rest = expanded;
        loop {
            let (head, tail) = split_str_at_width(&rest, available);
            let mut spans = prefix.clone();
            if !head.is_empty() {
                push_span_merged(&mut spans, Span::new(head, content_style));
            }
            out.push(RenderedLine { spans });
            if tail.is_empty() {
                break;
            }
            rest = tail;
        }
    }
}

fn render_table(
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChunkKind {
    Word,
    Space,
    Newline,
}

struct Chunk {
    kind: ChunkKind,
    spans: Vec<Span>,
    width: usize,
}

#[derive(Default)]
struct ChunkBuilder {
    chunks: Vec<Chunk>,
    kind: Option<ChunkKind>,
    spans: Vec<Span>,
    width: usize,
}

impl ChunkBuilder {
    fn start(&mut self, kind: ChunkKind) {
        if self.kind != Some(kind) {
            self.flush();
            self.kind = Some(kind);
        }
    }

    fn word_char(&mut self, ch: char, style: Style) {
        self.start(ChunkKind::Word);
        let width = char_width(ch);
        if let Some(last) = self.spans.last_mut()
            && last.style == style
        {
            last.text.push(ch);
        } else {
            self.spans.push(Span::new(ch.to_string(), style));
        }
        self.width += width;
    }

    fn space(&mut self, style: Style) {
        self.start(ChunkKind::Space);
        if self.spans.is_empty() {
            self.spans.push(Span::new(" ", style));
        }
    }

    fn newline(&mut self) {
        self.flush();
        self.chunks.push(Chunk {
            kind: ChunkKind::Newline,
            spans: Vec::new(),
            width: 0,
        });
        self.kind = None;
    }

    fn flush(&mut self) {
        if let Some(kind) = self.kind.take()
            && !self.spans.is_empty()
        {
            self.chunks.push(Chunk {
                kind,
                spans: std::mem::take(&mut self.spans),
                width: self.width,
            });
        }
        self.spans.clear();
        self.width = 0;
    }

    fn finish(mut self) -> Vec<Chunk> {
        self.flush();
        self.chunks
    }
}

fn tokenize(spans: &[Span], base: Style) -> Vec<Chunk> {
    let mut builder = ChunkBuilder::default();
    for span in spans {
        let style = base.merge(span.style);
        for ch in span.text.chars() {
            if ch == '\n' {
                builder.newline();
            } else if ch.is_whitespace() {
                builder.space(style);
            } else {
                builder.word_char(ch, style);
            }
        }
    }
    builder.finish()
}

fn wrap_spans(
    spans: &[Span],
    width: usize,
    first_prefix: &[Span],
    rest_prefix: &[Span],
    base: Style,
    out: &mut Vec<RenderedLine>,
) {
    let tokens = tokenize(spans, base);
    wrap_tokens(&tokens, width.max(1), first_prefix, rest_prefix, out);
}

fn wrap_tokens(
    tokens: &[Chunk],
    width: usize,
    first_prefix: &[Span],
    rest_prefix: &[Span],
    out: &mut Vec<RenderedLine>,
) {
    let mut line = first_prefix.to_vec();
    let mut line_width = spans_width(&line);
    let mut has_content = false;
    let mut pending_space: Option<Style> = None;
    let mut emitted = false;
    let rest_width = spans_width(rest_prefix);

    for token in tokens {
        match token.kind {
            ChunkKind::Newline => {
                out.push(RenderedLine {
                    spans: std::mem::take(&mut line),
                });
                line = rest_prefix.to_vec();
                line_width = rest_width;
                has_content = false;
                pending_space = None;
                emitted = true;
            }
            ChunkKind::Space => {
                if has_content {
                    pending_space = token.spans.first().map(|span| span.style);
                }
            }
            ChunkKind::Word => {
                if has_content && pending_space.is_some() {
                    if line_width + 1 + token.width <= width {
                        push_span_merged(
                            &mut line,
                            Span::new(" ", pending_space.unwrap_or_default()),
                        );
                        line_width += 1;
                    } else {
                        out.push(RenderedLine {
                            spans: std::mem::take(&mut line),
                        });
                        line = rest_prefix.to_vec();
                        line_width = rest_width;
                        has_content = false;
                    }
                }
                pending_space = None;

                if line_width + token.width <= width {
                    append_spans(&mut line, &token.spans);
                    line_width += token.width;
                    has_content = true;
                    continue;
                }

                if has_content {
                    out.push(RenderedLine {
                        spans: std::mem::take(&mut line),
                    });
                    line = rest_prefix.to_vec();
                    line_width = rest_width;
                }

                let mut remaining = token.spans.clone();
                loop {
                    let available = width.saturating_sub(line_width).max(1);
                    let (head, tail) = split_spans_at_width(&remaining, available);
                    append_spans(&mut line, &head);
                    line_width += spans_width(&head);
                    has_content = true;
                    if tail.is_empty() {
                        break;
                    }
                    out.push(RenderedLine {
                        spans: std::mem::take(&mut line),
                    });
                    line = rest_prefix.to_vec();
                    line_width = rest_width;
                    remaining = tail;
                }
            }
        }
    }

    if has_content || !emitted {
        out.push(RenderedLine { spans: line });
    }
}

fn append_spans(target: &mut Vec<Span>, spans: &[Span]) {
    for span in spans {
        push_span_merged(target, span.clone());
    }
}

fn push_span_merged(target: &mut Vec<Span>, span: Span) {
    if span.text.is_empty() {
        return;
    }
    if let Some(last) = target.last_mut()
        && last.style == span.style
    {
        last.text.push_str(&span.text);
    } else {
        target.push(span);
    }
}

/// Splits styled spans at a display-width boundary. At least one character is
/// taken even when it is wider than `max`, which avoids forward-progress loops.
fn split_spans_at_width(spans: &[Span], max: usize) -> (Vec<Span>, Vec<Span>) {
    let max = max.max(1);
    let mut head = Vec::new();
    let mut width = 0;

    for (index, span) in spans.iter().enumerate() {
        let mut taken = String::new();
        let mut rest = String::new();
        let mut counting = true;

        for ch in span.text.chars() {
            let char_width = char_width(ch);
            let fits = width + char_width <= max;
            if counting && (fits || (head.is_empty() && taken.is_empty())) {
                taken.push(ch);
                width += char_width;
            } else {
                counting = false;
                rest.push(ch);
            }
        }

        push_span_merged(&mut head, Span::new(taken, span.style));
        if !rest.is_empty() || index + 1 < spans.len() {
            let mut tail = Vec::new();
            push_span_merged(&mut tail, Span::new(rest, span.style));
            for span in &spans[index + 1..] {
                push_span_merged(&mut tail, span.clone());
            }
            return (head, tail);
        }
    }

    (head, Vec::new())
}

fn split_str_at_width(text: &str, max: usize) -> (String, String) {
    let max = max.max(1);
    let mut width = 0;
    let mut split = text.len();

    for (index, ch) in text.char_indices() {
        let char_width = char_width(ch);
        if width + char_width > max && width > 0 {
            split = index;
            break;
        }
        width += char_width;
        split = index + ch.len_utf8();
    }

    (text[..split].to_string(), text[split..].to_string())
}

fn expand_tabs(text: &str) -> String {
    let mut expanded = String::new();
    for ch in text.chars() {
        match ch {
            '\t' => expanded.push_str("    "),
            ch if ch.is_control() => {}
            ch => expanded.push(ch),
        }
    }
    expanded
}

fn clip_to_width(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    let mut clipped = String::new();
    let mut width = 0;
    for ch in text.chars() {
        if ch.is_control() {
            continue;
        }
        let char_width = char_width(ch);
        if width + char_width > max {
            break;
        }
        clipped.push(ch);
        width += char_width;
    }
    clipped
}

fn text_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

fn char_width(ch: char) -> usize {
    UnicodeWidthChar::width(ch).unwrap_or(0)
}

fn spans_width(spans: &[Span]) -> usize {
    spans.iter().map(|span| text_width(&span.text)).sum()
}
