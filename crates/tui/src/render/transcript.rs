use crossterm::style::Color;

use crate::app::{Entry, HardLines, Role};
use crate::markdown::{self, Block, Span, Style};

use super::table::Table;
use super::wrap::{clip_to_width, spans_width, wrap_spans};
use super::RenderedLine;

/// Wraps transcript entries to `width` display cells.
///
/// Returns the wrapped lines plus, for each line, the index of the entry it came
/// from, so the terminal can map a mouse click back to an entry and toggle its
/// collapse state.
///
/// Successful tool output (file contents, directory listings, grep hits) would
/// swamp the transcript, so it stays hidden until `Ctrl-O` expands it. A
/// `bash`/`execute` exchange is the exception: its request and result each show a
/// short preview, because the first few lines of a command and its output are
/// usually the whole story.
pub fn wrapped_lines(
    entries: &[Entry],
    width: usize,
    show_tool_output: bool,
) -> (Vec<RenderedLine>, Vec<usize>) {
    let mut frame = Frame::new(width, show_tool_output);
    for (entry_index, entry) in entries.iter().enumerate() {
        frame.push_entry(entry, entry_index);
    }
    frame.finish()
}

/// Same as [`wrapped_lines`], but records each entry's wrapped lines on the way
/// so the next frame can reuse them. This is the path `render::draw` uses; the
/// borrowing version above stays for tests and callers that cannot mutate.
pub fn cached_wrapped_lines(
    entries: &mut [Entry],
    width: usize,
    show_tool_output: bool,
) -> (Vec<RenderedLine>, Vec<usize>) {
    let mut frame = Frame::new(width, show_tool_output);
    for (entry_index, entry) in entries.iter_mut().enumerate() {
        frame.push_entry_mut(entry, entry_index);
    }
    frame.finish()
}

/// One frame of transcript: the lines drawn so far, and the entry each line came
/// from. Both vectors grow together, which is what makes a click resolvable.
struct Frame {
    width: usize,
    show_tool_output: bool,
    lines: Vec<RenderedLine>,
    entry_indices: Vec<usize>,
    /// The entry currently being drawn, which is what a row pushed by it maps to.
    entry_index: usize,
    previous_role: Option<Role>,
    previous_owner: Option<String>,
}

impl Frame {
    fn new(width: usize, show_tool_output: bool) -> Self {
        Self {
            width: width.max(1),
            show_tool_output,
            lines: Vec::new(),
            entry_indices: Vec::new(),
            entry_index: 0,
            previous_role: None,
            previous_owner: None,
        }
    }

    fn push_entry(&mut self, entry: &Entry, entry_index: usize) {
        if !self.draws(entry) {
            return;
        }
        self.entry_index = entry_index;
        self.push_gap(entry.role);
        self.push_owner_header(entry.owner.as_deref());

        if let Some(line) = entry.collapsed_line() {
            self.push_line(line);
        } else if entry
            .draw_rows(self.width, self.show_tool_output, &mut self.lines)
            .is_none()
        {
            self.render_blocks(entry);
        }

        self.fill_to(self.lines.len());
        self.previous_role = Some(entry.role);
    }

    fn push_entry_mut(&mut self, entry: &mut Entry, entry_index: usize) {
        if !self.draws(entry) {
            return;
        }
        self.entry_index = entry_index;
        self.push_gap(entry.role);
        self.push_owner_header(entry.owner.as_deref());

        if let Some(line) = entry.collapsed_line() {
            self.push_line(line);
        } else if let Some(hit) = entry.layout(self.width, self.show_tool_output) {
            let lines = hit.to_vec();
            self.lines.extend_from_slice(&lines);
            self.fill_to(self.lines.len());
        } else {
            let start = self.lines.len();
            if entry
                .draw_rows(self.width, self.show_tool_output, &mut self.lines)
                .is_none()
            {
                self.render_blocks(entry);
            }
            let own = self.lines[start..].to_vec();
            entry.store_layout(self.width, self.show_tool_output, own);
            self.fill_to(self.lines.len());
        }
        self.previous_role = Some(entry.role);
    }

    /// Successful tool output is hidden until `Ctrl-O`, unless it is a shell
    /// exchange worth previewing.
    fn draws(&self, entry: &Entry) -> bool {
        !(entry.role == Role::Tool && !self.show_tool_output && entry.tool_preview_name().is_none())
    }

    /// Separates two entries that should not run together.
    fn push_gap(&mut self, role: Role) {
        let gap = !self.lines.is_empty()
            && (role == Role::User
                || (role == Role::Assistant
                    && matches!(
                        self.previous_role,
                        Some(Role::Tool | Role::ToolCall | Role::Thinking)
                    ))
                || (role == Role::ToolCall && self.previous_role == Some(Role::Assistant)));
        if gap {
            self.push_line(RenderedLine::blank());
        }
    }

    /// One header row at the start of a run of consecutive entries that share an
    /// owner, so the reader sees where a sub-agent's output begins. It depends on
    /// the neighbouring entry, so it stays outside the per-entry wrap cache.
    fn push_owner_header(&mut self, owner: Option<&str>) {
        let Some(owner) = owner else {
            return;
        };
        if self.previous_owner.as_deref() == Some(owner) {
            return;
        }
        let header = format!("\u{2506} {owner}");
        self.push_line(
            RenderedLine {
                spans: vec![Span::new(
                    clip_to_width(&header, self.width),
                    Style::fg(Color::DarkGrey).merge(Style {
                        italic: true,
                        ..Style::default()
                    }),
                )],
            },
        );
        self.previous_owner = Some(owner.to_string());
    }

    fn push_line(&mut self, line: RenderedLine) {
        self.lines.push(line);
        self.entry_indices.push(self.entry_index);
    }

    /// Keeps `entry_indices` aligned with `lines`.
    fn fill_to(&mut self, line_count: usize) {
        while self.entry_indices.len() < line_count {
            self.entry_indices.push(self.entry_index);
        }
    }

    fn render_blocks(&mut self, entry: &Entry) {
        let base = role_style(entry.role);
        let mut previous: Option<&Block> = None;
        for block in &entry.blocks {
            if previous.is_some()
                && needs_gap(previous.expect("checked above"), block)
                && !self.lines.last().is_some_and(|line| line.spans.is_empty())
            {
                self.lines.push(RenderedLine::blank());
            }
            render_block(block, entry.role, base, self.width, &mut self.lines);
            previous = Some(block);
        }
    }

    fn finish(mut self) -> (Vec<RenderedLine>, Vec<usize>) {
        while self.lines.last().is_some_and(|line| line.spans.is_empty()) {
            self.lines.pop();
            self.entry_indices.pop();
        }
        (self.lines, self.entry_indices)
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

fn render_block(block: &Block, role: Role, base: Style, width: usize, out: &mut Vec<RenderedLine>) {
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
            HardLines::new(lines, "│ ", Color::DarkGrey).draw(width, out);
        }
        Block::Code { lines, .. } => {
            HardLines::new(lines, "│ ", Color::Green).draw(width, out);
        }
        Block::Quote(spans) => {
            let style = base.merge(Style {
                fg: Some(Color::DarkGrey),
                italic: true,
                ..Style::default()
            });
            let first = limit_prefix("│ ", style, width);
            wrap_spans(spans, width, &first, &first, style, out);
        }
        Block::ListItem {
            marker,
            depth,
            spans,
        } => {
            let indent = " ".repeat((depth * 2).min(width.saturating_sub(2)));
            let prefix = format!("{indent}{marker}");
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
        } => Table::new(aligns, header, rows, base).draw(width, out),
        Block::Rule => {
            let style = base.merge(Style::fg(Color::DarkGrey));
            out.push(RenderedLine {
                spans: vec![Span::new("─".repeat(width), style)],
            });
        }
    }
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

