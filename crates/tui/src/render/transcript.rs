use crossterm::style::Color;

use crate::app::{Command, Entry, Role, ToolView, TypedView, TOOL_PREVIEW_LINES};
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
/// swamp the transcript, so it stays hidden until `Ctrl-O` expands it. A
/// `bash`/`execute` exchange is the exception: its request and result each show
/// a short preview with a click-to-expand marker, because the first few lines
/// of a command and its output are usually the whole story. Failures always
/// show, and the full output is still sent to the model and printed by the
/// line CLI. Tool requests are summarized instead of dumping their JSON:
/// `str_replace` becomes a diff, `write_file` a path plus size, and `bash` its
/// first line plus a body preview. Their results, and capped previews of the
/// request bodies under `Ctrl-O`, still expand.
pub fn wrapped_lines(
    entries: &[Entry],
    width: usize,
    show_tool_output: bool,
) -> (Vec<RenderedLine>, Vec<usize>) {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut entry_indices = Vec::new();
    let mut previous: Option<Role> = None;
    let mut previous_owner: Option<String> = None;

    for (entry_index, entry) in entries.iter().enumerate() {
        let role = entry.role;
        if role == Role::Tool && !show_tool_output && entry.tool_preview_name().is_none() {
            continue;
        }
        push_gap(role, &mut lines, &mut entry_indices, entry_index, &previous);
        push_owner_header(
            entry.owner.as_deref(),
            &mut previous_owner,
            &mut lines,
            &mut entry_indices,
            entry_index,
            width,
        );
        if !hidden_thinking(entry, &mut lines, &mut entry_indices, entry_index) {
            if role != Role::ToolCall
                || !render_tool_call(entry, width, show_tool_output, &mut lines)
            {
                if role != Role::Tool
                    || !render_tool_result(entry, width, show_tool_output, &mut lines)
                {
                    let base = role_style(role);
                    render_blocks(&entry.blocks, role, base, width, &mut lines);
                }
            }
        }
        fill_entry_indices(&mut entry_indices, lines.len(), entry_index);
        previous = Some(role);
    }

    trim_trailing_blanks(&mut lines, &mut entry_indices);
    (lines, entry_indices)
}

/// Same as [`wrapped_lines`], but records each entry's wrapped lines on the way
/// so the next frame can reuse them.
///
/// This is the path `render::draw` uses. The borrowing `&[Entry]` version above
/// stays for tests and for callers that cannot mutate.
pub fn cached_wrapped_lines(
    entries: &mut [Entry],
    width: usize,
    show_tool_output: bool,
) -> (Vec<RenderedLine>, Vec<usize>) {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut entry_indices = Vec::new();
    let mut previous: Option<Role> = None;
    let mut previous_owner: Option<String> = None;

    for (entry_index, entry) in entries.iter_mut().enumerate() {
        let role = entry.role;
        if role == Role::Tool && !show_tool_output && entry.tool_preview_name().is_none() {
            continue;
        }
        push_gap(role, &mut lines, &mut entry_indices, entry_index, &previous);
        push_owner_header(
            entry.owner.as_deref(),
            &mut previous_owner,
            &mut lines,
            &mut entry_indices,
            entry_index,
            width,
        );
        if !hidden_thinking(entry, &mut lines, &mut entry_indices, entry_index) {
            if let Some(hit) = entry.layout(width, show_tool_output) {
                lines.extend_from_slice(hit);
            } else {
                let start = lines.len();
                if role != Role::ToolCall
                    || !render_tool_call(entry, width, show_tool_output, &mut lines)
                {
                    if role != Role::Tool
                        || !render_tool_result(entry, width, show_tool_output, &mut lines)
                    {
                        let base = role_style(role);
                        render_blocks(&entry.blocks, role, base, width, &mut lines);
                    }
                }
                let own = lines[start..].to_vec();
                entry.store_layout(width, show_tool_output, own);
            }
        }
        fill_entry_indices(&mut entry_indices, lines.len(), entry_index);
        previous = Some(role);
    }

    trim_trailing_blanks(&mut lines, &mut entry_indices);
    (lines, entry_indices)
}

/// Emits one header row at the start of a run of consecutive entries that share
/// a non-`None` owner, so the reader sees where a sub-agent's output begins and
/// where the parent's resumes.
///
/// `previous_owner` is the run state the caller carries across entries. The
/// header deliberately sits outside [`crate::app::EntryLayout`]: it depends on
/// the neighbouring entry, not on this one's text, so folding it into an
/// entry's cached lines would invalidate the wrap cache whenever the run
/// changed. Like [`push_gap`], it maps to the entry it introduces so a click on
/// the header still resolves to a real entry.
fn push_owner_header(
    owner: Option<&str>,
    previous_owner: &mut Option<String>,
    lines: &mut Vec<RenderedLine>,
    entry_indices: &mut Vec<usize>,
    entry_index: usize,
    width: usize,
) {
    let Some(owner) = owner else {
        return;
    };
    if previous_owner.as_deref() == Some(owner) {
        return;
    }
    let style = Style::fg(Color::DarkGrey).merge(Style {
        italic: true,
        ..Style::default()
    });
    let header = format!("\u{2506} {owner}");
    lines.push(RenderedLine {
        spans: vec![Span::new(clip_to_width(&header, width), style)],
    });
    entry_indices.push(entry_index);
    *previous_owner = Some(owner.to_string());
}

/// Separates two entries that should not run together.
fn push_gap(
    role: Role,
    lines: &mut Vec<RenderedLine>,
    entry_indices: &mut Vec<usize>,
    entry_index: usize,
    previous: &Option<Role>,
) {
    let gap = !lines.is_empty()
        && (role == Role::User
            || (role == Role::Assistant
                && matches!(previous, Some(Role::Tool | Role::ToolCall | Role::Thinking)))
            || (role == Role::ToolCall && *previous == Some(Role::Assistant)));
    if gap {
        lines.push(RenderedLine::blank());
        entry_indices.push(entry_index);
    }
}

/// Emits the single marker row for a collapsed reasoning block.
///
/// Returns whether it did, so the caller can skip the entry's own rendering.
fn hidden_thinking(
    entry: &Entry,
    lines: &mut Vec<RenderedLine>,
    entry_indices: &mut Vec<usize>,
    entry_index: usize,
) -> bool {
    if entry.role == Role::Thinking && entry.collapsed {
        lines.push(collapsed_thinking_line());
        entry_indices.push(entry_index);
        return true;
    }
    if entry.compacted.is_some() && entry.collapsed {
        lines.push(collapsed_compacted_line(entry));
        entry_indices.push(entry_index);
        return true;
    }
    false
}

/// Keeps `entry_indices` aligned with `lines` after an entry was rendered.
fn fill_entry_indices(entry_indices: &mut Vec<usize>, line_count: usize, entry_index: usize) {
    while entry_indices.len() < line_count {
        entry_indices.push(entry_index);
    }
}

fn trim_trailing_blanks(lines: &mut Vec<RenderedLine>, entry_indices: &mut Vec<usize>) {
    while lines.last().is_some_and(|line| line.spans.is_empty()) {
        lines.pop();
        entry_indices.pop();
    }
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

/// The single row drawn in place of a collapsed reasoning block.
fn collapsed_thinking_line() -> RenderedLine {
    RenderedLine {
        spans: vec![Span::new(
            "\u{2502} (thinking collapsed \u{2014} click to expand)".to_string(),
            role_style(Role::Thinking),
        )],
    }
}

/// The single row drawn in place of a collapsed compacted context span. The
/// entry carries the folded-row count in `CompactedSpan::rows`.
fn collapsed_compacted_line(entry: &Entry) -> RenderedLine {
    let rows = entry.compacted.as_ref().map_or(0, |span| span.rows);
    RenderedLine {
        spans: vec![Span::new(
            format!(
                "\u{2502} ({rows} messages compacted \u{2014} click to expand)"
            ),
            role_style(Role::Info),
        )],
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

/// Draws a tool request from its pre-built [`ToolView`].
///
/// The view was prepared when the update arrived, so nothing here parses JSON:
/// re-parsing a `write_file` body or a `bash` script on every frame was the
/// most expensive part of a repaint.
///
/// Returns `false` when the drawing should fall back to the generic paragraph.
fn render_tool_call(
    entry: &Entry,
    width: usize,
    show_tool_output: bool,
    out: &mut Vec<RenderedLine>,
) -> bool {
    let Some(tool) = entry.tool.as_ref() else {
        return false;
    };
    let ToolView::Typed(view) = &tool.view else {
        return false;
    };
    match view {
        TypedView::StrReplace {
            path,
            removed,
            added,
        } => {
            render_str_replace(path, removed, added, width, out);
            true
        }
        TypedView::WriteFile {
            path,
            lines,
            bytes,
            preview,
        } => {
            render_write_file(path, *lines, *bytes, preview.as_deref(), width, show_tool_output, out);
            true
        }
        TypedView::Bash { command } => {
            render_command_header("bash", command, width, show_tool_output, entry.expanded, out);
            true
        }
        TypedView::Subagent { agent, task } => {
            render_subagent(agent, task, width, show_tool_output, out);
            true
        }
    }
}

/// `→ subagent <agent>` plus the first line of the task, so a delegation is
/// distinguishable from a tool the parent ran itself. Ctrl-O reveals the rest of a
/// multi-line task, like a `bash` body.
fn render_subagent(
    agent: &str,
    task: &Command,
    width: usize,
    show_tool_output: bool,
    out: &mut Vec<RenderedLine>,
) {
    let header = if task.first.is_empty() {
        format!("→ subagent {}", agent)
    } else {
        format!("→ subagent {} · {}", agent, task.first)
    };
    push_tool_header(&header, width, out);
    if task.line_count > 1 {
        push_tool_note(
            &format!(
                "  … {} more lines, {} chars",
                task.line_count - 1,
                format_count(task.total_chars)
            ),
            width,
            out,
        );
        if show_tool_output {
            for line in task.body_lines() {
                push_tool_note(&format!("  {line}"), width, out);
            }
        }
    }
}

/// `write_file` arguments contain the whole file. Show the path and size, not
/// the content: a 4 KiB source file would otherwise fill the transcript. Ctrl-O
/// expands a capped preview under the same toggle as tool results.
fn render_write_file(
    path: &str,
    lines: usize,
    bytes: usize,
    preview: Option<&[String]>,
    width: usize,
    show_tool_output: bool,
    out: &mut Vec<RenderedLine>,
) {
    push_tool_header(&format!("→ write_file {}", path), width, out);
    let note = format!(
        "  +{} {}, {} bytes",
        lines,
        if lines == 1 { "line" } else { "lines" },
        format_count(bytes)
    );
    push_tool_note(&note, width, out);
    if let Some(preview) = preview.filter(|preview| show_tool_output && !preview.is_empty()) {
        render_diff_side("+ ", Style::fg(Color::Green), preview, width, out);
    }
}

/// A shell command is summarized by its first line, then by a short preview of
/// the body. Multi-line scripts (heredocs, `for` loops) show their first
/// [`TOOL_PREVIEW_LINES`] lines in place; clicking the row (or Ctrl-O) reveals
/// the rest. A long one-liner is clipped in the header and expands below it.
fn render_command_header(
    name: &str,
    command: &Command,
    width: usize,
    show_tool_output: bool,
    expanded: bool,
    out: &mut Vec<RenderedLine>,
) {
    let header = if command.first.is_empty() {
        format!("→ {}", name)
    } else {
        format!("→ {} {}", name, command.first)
    };
    let clipped = clip_to_width(&header, width) != header;
    push_tool_header(&header, width, out);

    // Ctrl-O is the global expansion key; a click toggles this row only.
    let expanded = expanded || show_tool_output;
    let style = Style::fg(Color::DarkGrey);

    if command.line_count == 1 {
        if !clipped {
            return;
        }
        if expanded {
            render_hard_lines(
                std::slice::from_ref(&command.first),
                width,
                "│ ",
                style,
                style,
                out,
            );
            push_tool_note("  ▾ click to collapse", width, out);
        } else {
            push_tool_note(
                &format!(
                    "  ▸ {} chars · click to expand",
                    format_count(command.total_chars)
                ),
                width,
                out,
            );
        }
        return;
    }

    // The stored body is already bounded, so this cannot grow with the size of
    // the script. The header already drew the first line, so the preview keeps
    // `TOOL_PREVIEW_LINES` rows in total.
    let body = command.body_lines();
    let shown = if expanded {
        body.len()
    } else {
        body.len().min(TOOL_PREVIEW_LINES.saturating_sub(1))
    };
    render_hard_lines(&body[..shown], width, "│ ", style, style, out);

    let undrawn = command.line_count.saturating_sub(1 + shown);
    if expanded {
        if undrawn > 0 {
            push_tool_note(
                &format!("  ▾ click to collapse · {undrawn} lines not stored"),
                width,
                out,
            );
        } else {
            push_tool_note("  ▾ click to collapse", width, out);
        }
    } else if undrawn > 0 {
        push_tool_note(
            &format!("  ▸ {undrawn} more lines · click to expand"),
            width,
            out,
        );
    }
}

/// Draws a `bash`/`execute` result as a short preview instead of hiding it
/// behind Ctrl-O.
///
/// Successful tool output is normally off screen until Ctrl-O expands it. A
/// shell command is the exception: seeing its first few output lines is how a
/// reader tells a quiet success from a wall of build noise, and the row is
/// clickable to reveal the rest. Other tools keep the old behaviour.
fn render_tool_result(
    entry: &Entry,
    width: usize,
    show_tool_output: bool,
    out: &mut Vec<RenderedLine>,
) -> bool {
    let Some(name) = entry.tool_preview_name() else {
        return false;
    };
    let prefix = format!("[tool result: {name}]");
    let body = entry.text.strip_prefix(&prefix).unwrap_or(&entry.text);
    let body = body.strip_prefix('\n').unwrap_or(body);
    let body = body.strip_suffix('\n').unwrap_or(body);
    let lines: Vec<&str> = if body.is_empty() {
        Vec::new()
    } else {
        body.split('\n').collect()
    };

    let expanded = entry.expanded || show_tool_output;
    let shown = if expanded {
        lines.len()
    } else {
        lines.len().min(TOOL_PREVIEW_LINES)
    };
    let style = Style::fg(Color::DarkGrey);
    if shown == 0 {
        push_tool_note("  │ (no output)", width, out);
    } else {
        let body: Vec<String> = lines[..shown].iter().map(|line| (*line).to_string()).collect();
        render_hard_lines(&body, width, "│ ", style, style, out);
    }

    let hidden = lines.len().saturating_sub(shown);
    if hidden > 0 {
        push_tool_note(
            &format!("  ▸ {hidden} more lines · click to expand"),
            width,
            out,
        );
    } else if expanded && lines.len() > TOOL_PREVIEW_LINES {
        push_tool_note("  ▾ click to collapse", width, out);
    }
    true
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

/// Draws `str_replace` as its path plus `-`/`+` lines, from the pre-parsed view.
fn render_str_replace(
    path: &str,
    removed: &[String],
    added: &[String],
    width: usize,
    out: &mut Vec<RenderedLine>,
) {
    push_tool_header(&format!("→ str_replace {}", path), width, out);

    // The model sends one old/new pair rather than a contextual diff, so the
    // removed block comes first and the added block after it.
    render_diff_side("- ", Style::fg(Color::Red), removed, width, out);
    render_diff_side("+ ", Style::fg(Color::Green), added, width, out);
}

fn render_diff_side(
    marker: &str,
    style: Style,
    lines: &[String],
    width: usize,
    out: &mut Vec<RenderedLine>,
) {
    let shown = lines.len().min(crate::app::DIFF_LINES);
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
