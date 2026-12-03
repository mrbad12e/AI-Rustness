use crossterm::style::Color;

use crate::app::{Entry, Role};
use crate::markdown::{self, Block, Span, Style};

use super::table::render_table;
use super::wrap::{
    clip_to_width, expand_tabs, push_span_merged, spans_width, split_str_at_width, wrap_spans,
};
use super::RenderedLine;

/// Wraps transcript entries to `width` display cells.
///
/// Returns the wrapped lines plus, for each line, the index of the entry it
/// came from. This lets the terminal map mouse clicks back to entries so the
/// user can collapse/expand thinking sections.
///
/// Successful tool output (file contents, directory listings, grep hits) would
/// swamp the transcript, so it stays hidden until `Ctrl-O` expands it. Failures
/// always show, and the full output is still sent to the model and printed by
/// the line CLI. Tool requests are summarized instead of dumping their JSON:
/// `str_replace` becomes a diff, `write_file` a path plus size, and `bash` its
/// first line plus a line/character count. Their results, and capped previews
/// of the request bodies under `Ctrl-O`, still expand.
pub fn wrapped_lines(
    entries: &[Entry],
    width: usize,
    show_tool_output: bool,
) -> (Vec<RenderedLine>, Vec<usize>) {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut entry_indices = Vec::new();
    let mut previous: Option<Role> = None;

    for (entry_index, entry) in entries.iter().enumerate() {
        if entry.role == Role::Tool && !show_tool_output {
            continue;
        }

        let gap = !lines.is_empty()
            && (entry.role == Role::User
                || (entry.role == Role::Assistant
                    && matches!(previous, Some(Role::Tool | Role::ToolCall | Role::Thinking)))
                || (entry.role == Role::ToolCall && previous == Some(Role::Assistant)));

        if entry.role == Role::Thinking && entry.collapsed {
            if gap {
                lines.push(RenderedLine::blank());
                entry_indices.push(entry_index);
            }
            lines.push(RenderedLine {
                spans: vec![Span::new(
                    "│ (thinking collapsed — click to expand)".to_string(),
                    role_style(Role::Thinking),
                )],
            });
            entry_indices.push(entry_index);
            previous = Some(entry.role);
            continue;
        }

        if gap {
            lines.push(RenderedLine::blank());
            entry_indices.push(entry_index);
        }

        let base = role_style(entry.role);
        if entry.role != Role::ToolCall
            || !render_tool_call(entry, width, show_tool_output, &mut lines)
        {
            render_blocks(&entry.blocks, entry.role, base, width, &mut lines);
        }

        // Ensure entry_indices stays aligned with lines.
        while entry_indices.len() < lines.len() {
            entry_indices.push(entry_index);
        }
        previous = Some(entry.role);
    }

    while lines.last().is_some_and(|line| line.spans.is_empty()) {
        lines.pop();
        entry_indices.pop();
    }

    (lines, entry_indices)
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
                render_hard_lines(lines, width, "│ ", base, base, out);
            }
            Block::Code { lines, .. } => {
                let content = base.merge(Style::fg(Color::Green));
                let gutter = base.merge(Style::fg(Color::DarkGrey));
                render_hard_lines(lines, width, "│ ", content, gutter, out);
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
    prefix_text: &str,
    content_style: Style,
    gutter_style: Style,
    out: &mut Vec<RenderedLine>,
) {
    let prefix = limit_prefix(prefix_text, gutter_style, width);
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

/// Draws a tool request compactly instead of dumping its JSON arguments.
/// Returns false for tools that have no compact view, so the caller falls back
/// to the generic `→ name(args)` paragraph.
fn render_tool_call(
    entry: &Entry,
    width: usize,
    show_tool_output: bool,
    out: &mut Vec<RenderedLine>,
) -> bool {
    let Some(tool) = entry.tool.as_ref() else {
        return false;
    };
    match tool.name.as_str() {
        "str_replace" => render_str_replace(entry, width, out),
        "write_file" => render_write_file(&tool.arguments, width, show_tool_output, out),
        "bash" => render_command_call("bash", &tool.arguments, width, show_tool_output, out),
        "execute" => render_execute(&tool.arguments, width, show_tool_output, out),
        _ => false,
    }
}

/// `write_file` arguments contain the whole file. Show the path and size, not
/// the content: a 4 KiB source file would otherwise fill the transcript. Ctrl-O
/// expands a capped preview under the same toggle as tool results.
fn render_write_file(
    arguments: &str,
    width: usize,
    show_tool_output: bool,
    out: &mut Vec<RenderedLine>,
) -> bool {
    let Some((path, content)) = parse_write_file(arguments) else {
        return false;
    };
    push_tool_header(&format!("→ write_file {}", path), width, out);
    let lines = content.lines().count();
    let note = format!(
        "  +{} {}, {} bytes",
        lines,
        if lines == 1 { "line" } else { "lines" },
        format_count(content.len())
    );
    push_tool_note(&note, width, out);
    if show_tool_output && !content.is_empty() {
        let preview: Vec<String> = content.lines().map(str::to_string).collect();
        render_diff_side("+ ", Style::fg(Color::Green), &preview, width, out);
    }
    true
}

fn render_command_call(
    name: &str,
    arguments: &str,
    width: usize,
    show_tool_output: bool,
    out: &mut Vec<RenderedLine>,
) -> bool {
    let Some(command) = parse_string_field(arguments, "command") else {
        return false;
    };
    render_command_header(name, &command, width, show_tool_output, out);
    true
}

fn render_execute(
    arguments: &str,
    width: usize,
    show_tool_output: bool,
    out: &mut Vec<RenderedLine>,
) -> bool {
    let Some((program, args)) = parse_execute(arguments) else {
        return false;
    };
    let text = if args.is_empty() {
        program
    } else {
        format!("{} {}", program, args.join(" "))
    };
    render_command_header("execute", &text, width, show_tool_output, out);
    true
}

/// A shell command is summarized by its first line. Multi-line scripts (heredocs,
/// `for` loops) get a `… N lines, M chars` note instead of every line, and a
/// long one-liner is clipped with an ellipsis. Ctrl-O expands the body.
fn render_command_header(
    name: &str,
    command: &str,
    width: usize,
    show_tool_output: bool,
    out: &mut Vec<RenderedLine>,
) {
    let first = command.lines().next().unwrap_or("");
    let lines: Vec<&str> = command.lines().collect();
    let line_count = lines.len();
    let total_chars = command.chars().count();
    let header = if first.is_empty() {
        format!("→ {}", name)
    } else {
        format!("→ {} {}", name, first)
    };
    let clipped = clip_to_width(&header, width) != header;
    push_tool_header(&header, width, out);

    if line_count > 1 {
        let note = format!(
            "  … {} lines, {} chars",
            line_count,
            format_count(total_chars)
        );
        push_tool_note(&note, width, out);
    } else if clipped {
        push_tool_note(&format!("  … {} chars", format_count(total_chars)), width, out);
    }

    if !show_tool_output {
        return;
    }
    let body = if line_count > 1 {
        &lines[1..]
    } else if clipped {
        &lines[..]
    } else {
        return;
    };
    let style = Style::fg(Color::DarkGrey);
    let shown = body.len().min(DIFF_LINES);
    let rendered: Vec<String> = body[..shown].iter().map(|line| line.to_string()).collect();
    render_hard_lines(&rendered, width, "│ ", style, style, out);
    if shown < body.len() {
        push_tool_note(&format!("  … {} more lines", body.len() - shown), width, out);
    }
}

fn parse_write_file(arguments: &str) -> Option<(String, String)> {
    let value: serde_json::Value = serde_json::from_str(arguments).ok()?;
    Some((
        value.get("path")?.as_str()?.to_string(),
        value.get("content")?.as_str()?.to_string(),
    ))
}

fn parse_execute(arguments: &str) -> Option<(String, Vec<String>)> {
    let value: serde_json::Value = serde_json::from_str(arguments).ok()?;
    let program = value.get("program")?.as_str()?.to_string();
    let args = value
        .get("args")?
        .as_array()?
        .iter()
        .filter_map(|arg| arg.as_str().map(str::to_string))
        .collect();
    Some((program, args))
}

fn parse_string_field(arguments: &str, key: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(arguments).ok()?;
    value.get(key)?.as_str().map(str::to_string)
}

fn push_tool_header(text: &str, width: usize, out: &mut Vec<RenderedLine>) {
    out.push(RenderedLine {
        spans: vec![Span::new(
            clip_with_ellipsis(text, width),
            role_style(Role::ToolCall),
        )],
    });
}

fn push_tool_note(text: &str, width: usize, out: &mut Vec<RenderedLine>) {
    out.push(RenderedLine {
        spans: vec![Span::new(
            clip_with_ellipsis(text, width),
            Style::fg(Color::DarkGrey),
        )],
    });
}

fn clip_with_ellipsis(text: &str, width: usize) -> String {
    let clipped = clip_to_width(text, width);
    if clipped == text {
        clipped
    } else {
        format!("{}…", clip_to_width(text, width.saturating_sub(1)))
    }
}

fn format_count(value: usize) -> String {
    if value >= 1_000_000 {
        format!("{:.1}m", value as f64 / 1_000_000.0)
    } else if value >= 1_000 {
        format!("{:.1}k", value as f64 / 1_000.0)
    } else {
        value.to_string()
    }
}

/// Lines drawn from each side of a `str_replace`. Whole-file arguments would
/// otherwise push the rest of the turn off screen.
const DIFF_LINES: usize = 8;

/// Draws `str_replace` as its path plus `-`/`+` lines. Returns false when the
/// arguments are not the expected JSON, so the caller falls back to the raw
/// `→ name(args)` paragraph.
fn render_str_replace(entry: &Entry, width: usize, out: &mut Vec<RenderedLine>) -> bool {
    let Some(tool) = entry.tool.as_ref() else {
        return false;
    };
    let Some((path, removed, added)) = parse_str_replace(&tool.arguments) else {
        return false;
    };

    push_tool_header(&format!("→ str_replace {}", path), width, out);

    // The model sends one old/new pair rather than a contextual diff, so the
    // removed block comes first and the added block after it.
    render_diff_side("- ", Style::fg(Color::Red), &removed, width, out);
    render_diff_side("+ ", Style::fg(Color::Green), &added, width, out);
    true
}

fn parse_str_replace(arguments: &str) -> Option<(String, Vec<String>, Vec<String>)> {
    let value: serde_json::Value = serde_json::from_str(arguments).ok()?;
    let field = |key: &str| value.get(key)?.as_str().map(str::to_string);
    let lines = |text: String| text.lines().map(str::to_string).collect();
    Some((
        field("path")?,
        lines(field("old_str")?),
        lines(field("new_str")?),
    ))
}

fn render_diff_side(
    marker: &str,
    style: Style,
    lines: &[String],
    width: usize,
    out: &mut Vec<RenderedLine>,
) {
    let shown = lines.len().min(DIFF_LINES);
    render_hard_lines(&lines[..shown], width, marker, style, style, out);
    if shown < lines.len() {
        let note = format!("  … {} more lines", lines.len() - shown);
        out.push(RenderedLine {
            spans: vec![Span::new(
                clip_to_width(&note, width),
                Style::fg(Color::DarkGrey),
            )],
        });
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
