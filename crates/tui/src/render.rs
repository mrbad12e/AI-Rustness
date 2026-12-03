//! Pure rendering: takes an [`App`] and writes ANSI to any writer.
//!
//! Keeping this separate from [`crate::Terminal`] makes the layout testable by
//! drawing into a `Vec<u8>`.

use std::io::{self, Write};

use crossterm::cursor::MoveTo;
use crossterm::queue;
use crossterm::style::{Attribute, Color, Print, ResetColor, SetAttribute, SetForegroundColor};
use crossterm::terminal::{Clear, ClearType};

use crate::app::{App, Entry, Role};

const INPUT_PREFIX: &str = "> ";
const SPINNER: [char; 4] = ['|', '/', '-', '\\'];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub x: u16,
    pub y: u16,
}

/// One already-wrapped line of transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedLine {
    pub role: Role,
    pub text: String,
}

/// Draws the whole screen and returns where the terminal cursor should sit.
pub fn draw(out: &mut impl Write, app: &App, width: u16, height: u16) -> io::Result<Cursor> {
    let width = width.max(1) as usize;
    let height = height.max(1) as usize;

    queue!(out, MoveTo(0, 0), Clear(ClearType::All))?;

    let status_y = height.saturating_sub(2);
    let input_y = height.saturating_sub(1);

    draw_line(out, 0, width, Color::Cyan, Attribute::Bold, app.title())?;

    let lines = wrapped_lines(app.entries(), width);
    let transcript_rows = status_y.saturating_sub(1);
    let max_scroll = lines.len().saturating_sub(transcript_rows);
    let scroll = app.scroll().min(max_scroll);
    let end = lines.len().saturating_sub(scroll);
    let start = end.saturating_sub(transcript_rows);
    for (row, line) in lines[start..end].iter().enumerate() {
        draw_line(
            out,
            1 + row,
            width,
            role_color(line.role),
            role_attribute(line.role),
            &line.text,
        )?;
    }

    if height >= 2 {
        draw_line(
            out,
            status_y,
            width,
            Color::DarkGrey,
            Attribute::Reset,
            &status_line(app, width),
        )?;
    }

    draw_input(out, app, width, input_y)
}

fn draw_input(out: &mut impl Write, app: &App, width: usize, row: usize) -> io::Result<Cursor> {
    let prefix_len = INPUT_PREFIX.chars().count().min(width.saturating_sub(1));
    let prefix: String = INPUT_PREFIX.chars().take(prefix_len).collect();
    let available = width.saturating_sub(prefix_len).saturating_sub(1).max(1);

    let chars: Vec<char> = app.input().chars().collect();
    let cursor = app.cursor().min(chars.len());
    let start = cursor.saturating_sub(available);
    let end = (start + available).min(chars.len());
    let visible: String = chars[start..end].iter().collect();
    let cursor_column = cursor - start;

    queue!(
        out,
        MoveTo(0, row as u16),
        Clear(ClearType::UntilNewLine),
        SetForegroundColor(Color::Green),
        SetAttribute(Attribute::Bold),
        Print(&prefix),
        SetAttribute(Attribute::Reset),
        SetForegroundColor(Color::Reset),
        SetAttribute(Attribute::Reset)
    )?;

    if visible.is_empty() {
        queue!(
            out,
            SetForegroundColor(Color::DarkGrey),
            SetAttribute(Attribute::Italic),
            Print(truncate("Type a message…", available)),
            ResetColor,
            SetAttribute(Attribute::Reset)
        )?;
    } else {
        queue!(out, Print(&visible))?;
    }

    let x = (prefix_len + cursor_column).min(width.saturating_sub(1)) as u16;
    Ok(Cursor { x, y: row as u16 })
}

fn draw_line(
    out: &mut impl Write,
    row: usize,
    width: usize,
    color: Color,
    attribute: Attribute,
    text: &str,
) -> io::Result<()> {
    queue!(
        out,
        MoveTo(0, row as u16),
        Clear(ClearType::UntilNewLine),
        SetForegroundColor(color),
        SetAttribute(attribute),
        Print(truncate(text, width)),
        ResetColor,
        SetAttribute(Attribute::Reset)
    )
}

fn status_line(app: &App, width: usize) -> String {
    let thinking = if app.thinking() {
        "thinking:ON"
    } else {
        "thinking:OFF"
    };
    let state = if app.busy() {
        let spinner = SPINNER[(app.tick_count() as usize) % SPINNER.len()];
        format!("{} working…  {}", spinner, thinking)
    } else {
        format!(
            "{}  Enter send  ↑↓ scroll  Ctrl-T thinking  Ctrl-C quit",
            thinking
        )
    };
    truncate(&state, width)
}

fn role_color(role: Role) -> Color {
    match role {
        Role::User => Color::Green,
        Role::Assistant => Color::Reset,
        Role::Thinking => Color::DarkGrey,
        Role::Tool => Color::DarkGrey,
        Role::Error => Color::Red,
        Role::Warning => Color::Yellow,
        Role::Info => Color::DarkCyan,
    }
}

fn role_attribute(role: Role) -> Attribute {
    match role {
        Role::Thinking => Attribute::Italic,
        _ => Attribute::Reset,
    }
}

fn role_prefix(role: Role) -> &'static str {
    match role {
        Role::User => "You: ",
        Role::Assistant => "Assistant: ",
        Role::Thinking => "[thinking] ",
        Role::Tool => "  ",
        Role::Error => "error: ",
        Role::Warning => "warning: ",
        Role::Info => "· ",
    }
}

/// Wraps transcript entries to `width` characters. Character wrapping (rather
/// than word wrapping) keeps code and tool output aligned, at the cost of
/// splitting long words.
pub fn wrapped_lines(entries: &[Entry], width: usize) -> Vec<RenderedLine> {
    let width = width.max(1);
    let mut lines = Vec::new();
    for entry in entries {
        wrap_entry(&mut lines, entry, width);
    }
    lines
}

fn wrap_entry(lines: &mut Vec<RenderedLine>, entry: &Entry, width: usize) {
    let role = entry.role;
    let raw_prefix = role_prefix(role);
    let prefix_len = raw_prefix.chars().count().min(width.saturating_sub(1));
    let prefix: String = raw_prefix.chars().take(prefix_len).collect();
    let indent = " ".repeat(prefix_len);
    let available = width.saturating_sub(prefix_len).max(1);

    let normalized = entry.text.replace("\r\n", "\n").replace('\r', "\n");
    let mut first = true;

    for logical in normalized.split('\n') {
        let expanded = logical.replace('\t', "    ");
        let chars: Vec<char> = expanded.chars().collect();
        if chars.is_empty() {
            lines.push(RenderedLine {
                role,
                text: if first {
                    prefix.clone()
                } else {
                    indent.clone()
                },
            });
            first = false;
            continue;
        }

        let mut position = 0;
        while position < chars.len() {
            let lead = if first { &prefix } else { &indent };
            let take = available.min(chars.len() - position);
            let chunk: String = chars[position..position + take].iter().collect();
            lines.push(RenderedLine {
                role,
                text: format!("{}{}", lead, chunk),
            });
            position += take;
            first = false;
        }
    }
}

fn truncate(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let mut truncated: String = text.chars().take(width).collect();
    if text.chars().count() > width && width > 1 {
        truncated.pop();
        truncated.push('…');
    }
    truncated
}
