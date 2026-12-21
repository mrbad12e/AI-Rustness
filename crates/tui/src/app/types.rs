use super::*;
use crate::markdown::{Span, Style};
use crate::render::wrap::{
    clip_to_width, expand_tabs, push_span_merged, spans_width, split_str_at_width,
};
use crossterm::style::Color;

/// How a transcript entry is styled and prefixed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
    Thinking,
    ToolCall,
    Tool,
    Error,
    Warning,
    Info,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub role: Role,
    pub text: String,
    /// Parsed once per entry; wrapping still happens at draw time.
    pub(crate) blocks: Vec<Block>,
    /// Set while streamed deltas are still being appended.
    pub(crate) streaming: bool,
    /// The tool behind a request or result row.
    pub(crate) tool: Option<Tool>,
    /// User-set collapse state.
    pub(crate) collapsed: bool,
    /// User-set expansion for a shell request or result row.
    pub(crate) expanded: bool,
    /// The compacted context span this entry marks the boundary of.
    pub compacted: Option<CompactedSpan>,
    /// Wrapped lines, reused while width and tool toggle agree.
    pub(crate) layout: Option<EntryLayout>,
    /// The sub-agent that produced this entry, stamped at creation and never
    /// restamped afterwards.
    pub(crate) owner: Option<String>,
}

/// Wrapped output for one entry, cached between frames and keyed by the width
/// and the tool-output toggle.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct EntryLayout {
    pub(crate) width: usize,
    pub(crate) show_tool_output: bool,
    pub(crate) lines: Vec<RenderedLine>,
}

/// One compacted context span: `rows` is all the collapsed placeholder needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactedSpan {
    pub rows: usize,
}

/// What the transcript draws for a tool row.
///
/// Prepared once when the row is created, because the alternative is parsing
/// the argument JSON on every frame. A `write_file` body is ~10 KiB and a
/// `bash` script can be more, so re-parsing them 30 times a second dominated
/// the frame on any transcript that had written a few files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ToolView {
    /// A compact view built from the arguments.
    Typed(TypedView),
    /// The tool has no compact view: `name(args)` for the named tool.
    Plain { name: String },
    /// A tool result. Only `name` is kept; the output is never shown here.
    Result { name: String },
}

/// Display fields extracted from a tool call's arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TypedView {
    StrReplace {
        path: String,
        removed: Vec<String>,
        added: Vec<String>,
    },
    WriteFile {
        path: String,
        lines: usize,
        bytes: usize,
        /// The file body, kept for the Ctrl-O preview; `None` once capped.
        preview: Option<Vec<String>>,
    },
    Bash {
        command: Command,
        status: BashStatus,
    },
    /// A delegation: which agent, and the start of the task it was given.
    Subagent { agent: String, task: Command },
}

/// A shell command shaped for display: the first line plus size counts, with
/// the remaining body kept only when it is short enough to ever be drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Command {
    pub(crate) first: String,
    pub(crate) line_count: usize,
    pub(crate) total_chars: usize,
    /// Lines after the first, capped to what Ctrl-O can draw.
    pub(crate) body: Vec<String>,
}

/// A tool request: the name plus its display view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Tool {
    pub(crate) name: String,
    pub(crate) view: ToolView,
}

/// Lines drawn from each side of a `str_replace`.
pub(crate) const DIFF_LINES: usize = 8;

/// Lines of a shell command or result shown while it is collapsed.
pub(crate) const TOOL_PREVIEW_LINES: usize = 4;

/// Lines of a command body kept for expansion; past this the row reports the
/// remainder instead of pinning an unbounded script in memory.
pub(crate) const TOOL_EXPAND_LINES: usize = 200;

/// Background used for file-edit tool sections.
const EDIT_BACKGROUND: Color = Color::Rgb {
    r: 249,
    g: 226,
    b: 175,
};

/// Backgrounds used to show a bash command's lifecycle. The request starts
/// yellow and changes to the result colour once its tool result arrives.
const BASH_RUNNING_BACKGROUND: Color = Color::Rgb {
    r: 249,
    g: 226,
    b: 175,
};
const BASH_SUCCESS_BACKGROUND: Color = Color::Rgb {
    r: 166,
    g: 227,
    b: 161,
};
const BASH_FAILED_BACKGROUND: Color = Color::Rgb {
    r: 243,
    g: 139,
    b: 168,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BashStatus {
    Running,
    Success,
    Failed,
}

fn bash_style(status: BashStatus) -> Style {
    Style {
        fg: Some(Color::DarkGrey),
        bg: Some(match status {
            BashStatus::Running => BASH_RUNNING_BACKGROUND,
            BashStatus::Success => BASH_SUCCESS_BACKGROUND,
            BashStatus::Failed => BASH_FAILED_BACKGROUND,
        }),
        ..Style::default()
    }
}

fn edit_style(foreground: Color) -> Style {
    Style {
        fg: Some(foreground),
        bg: Some(EDIT_BACKGROUND),
        ..Style::default()
    }
}

/// Character budget for the retained command body. A command can be one huge
/// line, so the line cap alone does not bound it.
const TOOL_BODY_MAX_CHARS: usize = 16 * 1024;

/// Files larger than this are summarized without keeping the body for the
/// Ctrl-O preview, so a huge `write_file` cannot pin megabytes in the App.
pub(super) const PREVIEW_MAX_BYTES: usize = 64 * 1024;

/// Builds the display view for a tool call. Runs when the update arrives, never
/// per frame.
pub(super) fn tool_view(name: &str, arguments: &str) -> ToolView {
    let typed = match name {
        "str_replace" => {
            parse_str_replace(arguments).map(|(path, removed, added)| TypedView::StrReplace {
                path,
                removed,
                added,
            })
        }
        "write_file" => parse_write_file(arguments).map(|(path, content)| {
            let lines = content.lines().count();
            let bytes = content.len();
            TypedView::WriteFile {
                path,
                lines,
                bytes,
                preview: (bytes <= PREVIEW_MAX_BYTES)
                    .then(|| content.lines().map(str::to_string).collect()),
            }
        }),
        "bash" => parse_string_field(arguments, "command").map(|command| TypedView::Bash {
            command: Command::new(command),
            status: BashStatus::Running,
        }),
        "subagent" => parse_string_field(arguments, "task").map(|task| TypedView::Subagent {
            agent: parse_string_field(arguments, "agent")
                .filter(|agent| !agent.trim().is_empty())
                .unwrap_or_else(|| "(unspecified)".to_string()),
            task: Command::new(task),
        }),
        _ => None,
    };
    match typed {
        Some(view) => ToolView::Typed(view),
        None => ToolView::Plain {
            name: name.to_string(),
        },
    }
}

impl Command {
    pub(crate) fn new(command: String) -> Self {
        let lines: Vec<&str> = command.lines().collect();
        let line_count = lines.len();
        let total_chars = command.chars().count();
        let mut body = Vec::new();
        let mut chars = 0;
        for line in lines.iter().skip(1) {
            if body.len() >= TOOL_EXPAND_LINES || chars >= TOOL_BODY_MAX_CHARS {
                break;
            }
            chars += line.chars().count() + 1;
            body.push(line.to_string());
        }
        Self {
            first: lines
                .first()
                .map(|line| line.to_string())
                .unwrap_or_default(),
            line_count,
            total_chars,
            body,
        }
    }

    /// The lines Ctrl-O draws: the rest of a multi-line script, or the whole of
    /// a one-liner that was clipped in the header.
    pub(crate) fn body_lines(&self) -> &[String] {
        &self.body
    }
}

/// The generic `name(args)` row for a tool without a compact view. The
/// arguments are clipped before being formatted, never per frame.
pub(super) fn tool_call_summary(name: &str, arguments: &str) -> String {
    const MAX_ARGS_CHARS: usize = 240;
    let clipped: String = arguments.chars().take(MAX_ARGS_CHARS).collect();
    if clipped.len() < arguments.len() {
        format!("{}({clipped}…)", name)
    } else {
        format!("{}({})", name, arguments)
    }
}

pub(super) fn parse_write_file(arguments: &str) -> Option<(String, String)> {
    let value: serde_json::Value = serde_json::from_str(arguments).ok()?;
    Some((
        value.get("path")?.as_str()?.to_string(),
        value.get("content")?.as_str()?.to_string(),
    ))
}

pub(super) fn parse_string_field(arguments: &str, key: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(arguments).ok()?;
    value.get(key)?.as_str().map(str::to_string)
}

pub(super) fn parse_str_replace(arguments: &str) -> Option<(String, Vec<String>, Vec<String>)> {
    let value: serde_json::Value = serde_json::from_str(arguments).ok()?;
    let field = |key: &str| value.get(key)?.as_str().map(str::to_string);
    let lines = |text: String| text.lines().map(str::to_string).collect();
    Some((
        field("path")?,
        lines(field("old_str")?),
        lines(field("new_str")?),
    ))
}

impl Entry {
    pub fn new(role: Role, text: impl Into<String>) -> Self {
        let text = text.into();
        let blocks = match role {
            Role::Assistant => markdown::parse(&text),
            Role::Thinking | Role::Tool => markdown::preformatted(&text),
            _ => markdown::plain(&text),
        };
        Self {
            role,
            text,
            blocks,
            streaming: false,
            tool: None,
            collapsed: false,
            expanded: false,
            compacted: None,
            layout: None,
            owner: None,
        }
    }

    /// Attaches the tool behind this request or result row.
    pub(super) fn with_tool(mut self, name: String, view: ToolView) -> Self {
        self.tool = Some(Tool { name, view });
        self
    }

    /// Updates the lifecycle colour for a bash request once its result arrives.
    pub(super) fn set_bash_status(&mut self, status: BashStatus) {
        if let Some(tool) = &mut self.tool
            && let ToolView::Typed(TypedView::Bash {
                status: current, ..
            }) = &mut tool.view
        {
            *current = status;
            self.invalidate_layout();
        }
    }

    /// Appends streamed text and reparses the Markdown.
    pub(crate) fn append(&mut self, text: &str) {
        self.text.push_str(text);
        if self.role == Role::Assistant {
            self.blocks = markdown::parse(&self.text);
        } else if matches!(self.role, Role::Thinking | Role::Tool) {
            self.blocks = markdown::preformatted(&self.text);
        }
    }

    /// Wrapped lines for this entry at `width`, or `None` when the caller must
    /// render them and call [`Entry::store_layout`].
    pub(crate) fn layout(&self, width: usize, show_tool_output: bool) -> Option<&[RenderedLine]> {
        self.layout
            .as_ref()
            .filter(|cached| cached.width == width && cached.show_tool_output == show_tool_output)
            .map(|cached| cached.lines.as_slice())
    }

    /// Remembers the lines just rendered, so the next frame can reuse them.
    pub(crate) fn store_layout(
        &mut self,
        width: usize,
        show_tool_output: bool,
        lines: Vec<RenderedLine>,
    ) {
        self.layout = Some(EntryLayout {
            width,
            show_tool_output,
            lines,
        });
    }

    /// Drops the cache so the next frame re-wraps (text, collapse, or width changed).
    pub(crate) fn invalidate_layout(&mut self) {
        self.layout = None;
    }

    /// Whether this row is part of a `bash` exchange whose input or output is
    /// worth previewing in place.
    pub(crate) fn tool_preview_name(&self) -> Option<&str> {
        let tool = self.tool.as_ref()?;
        match (&tool.view, self.role) {
            (ToolView::Typed(TypedView::Bash { .. }), Role::ToolCall) => Some(tool.name.as_str()),
            (ToolView::Result { name }, Role::Tool) if name == "bash" => Some(name.as_str()),
            (ToolView::Result { name }, Role::Error) if name == "bash" => Some(name.as_str()),
            _ => None,
        }
    }

    /// Whether a click on this row toggles it.
    pub(crate) fn collapse_toggleable(&self) -> bool {
        self.role == Role::Thinking
            || self.tool_preview_name().is_some()
            || self.compacted.is_some()
    }

    /// The single marker row drawn in place of a collapsed reasoning block.
    pub(crate) fn collapsed_line(&self) -> Option<RenderedLine> {
        if self.role == Role::Thinking && self.collapsed {
            return Some(RenderedLine {
                spans: vec![Span::new(
                    "\u{2502} (thinking collapsed \u{2014} Ctrl-] expand)".to_string(),
                    Style::fg(Color::DarkGrey).merge(Style {
                        italic: true,
                        ..Style::default()
                    }),
                )],
            });
        }
        if self.compacted.is_some() && self.collapsed {
            let rows = self.compacted.as_ref().map_or(0, |span| span.rows);
            return Some(RenderedLine {
                spans: vec![Span::new(
                    format!("\u{2502} ({rows} messages compacted \u{2014} Ctrl-] expand)"),
                    Style::fg(Color::DarkCyan),
                )],
            });
        }
        None
    }

    /// Draws this entry's rows at `width`, or `None` when the caller should
    /// fall back to its blocks.
    pub(crate) fn draw_rows(
        &self,
        width: usize,
        show_tool_output: bool,
        out: &mut Vec<RenderedLine>,
    ) -> Option<()> {
        let frame_style = self.tool_frame_style();
        let content_width = if frame_style.is_some() && width >= 3 {
            width - 2
        } else {
            width
        };
        let start = out.len();
        let result = match self.role {
            Role::ToolCall => self.tool.as_ref()?.view.draw_request(
                content_width,
                show_tool_output,
                self.expanded,
                out,
            ),
            Role::Tool | Role::Error if self.tool_preview_name().is_some() => {
                self.tool.as_ref()?.view.draw_result(
                    content_width,
                    show_tool_output,
                    self.expanded,
                    &self.text,
                    self.role == Role::Error,
                    out,
                )
            }
            _ => None,
        };
        if result.is_some()
            && let Some(style) = frame_style
        {
            frame_tool_rows(out, start, width, style);
        }
        result
    }

    fn tool_frame_style(&self) -> Option<Style> {
        let tool = self.tool.as_ref()?;
        match (&tool.view, self.role) {
            (ToolView::Typed(TypedView::Bash { status, .. }), Role::ToolCall) => {
                Some(bash_style(*status))
            }
            (ToolView::Typed(TypedView::StrReplace { .. }), Role::ToolCall)
            | (ToolView::Typed(TypedView::WriteFile { .. }), Role::ToolCall) => {
                Some(edit_style(Color::DarkGrey))
            }
            (ToolView::Result { name }, Role::Tool) if name == "bash" => {
                Some(bash_style(BashStatus::Success))
            }
            (ToolView::Result { name }, Role::Error) if name == "bash" => {
                Some(bash_style(BashStatus::Failed))
            }
            _ => None,
        }
    }
}

impl ToolView {
    /// The rows for a request, or `None` for a tool with no compact view (the
    /// caller then draws `name(args)` as a plain paragraph).
    fn draw_request(
        &self,
        width: usize,
        show_tool_output: bool,
        expanded: bool,
        out: &mut Vec<RenderedLine>,
    ) -> Option<()> {
        match self {
            ToolView::Typed(TypedView::StrReplace {
                path,
                removed,
                added,
            }) => {
                ToolHeader::new(&format!("→ str_replace {path}")).push_with_style(
                    width,
                    out,
                    edit_header_style(),
                );
                // The model sends one old/new pair rather than a contextual diff,
                // so the removed block comes first and the added block after it.
                DiffSide::with_style("- ", edit_style(Color::Red), removed).draw(width, out);
                DiffSide::with_style("+ ", edit_style(Color::Green), added).draw(width, out);
            }
            ToolView::Typed(TypedView::WriteFile {
                path,
                lines,
                bytes,
                preview,
            }) => {
                // The arguments contain the whole file, so show the path and size
                // instead: a 4 KiB source file would otherwise fill the transcript.
                ToolHeader::new(&format!("→ write_file {path}")).push_with_style(
                    width,
                    out,
                    edit_header_style(),
                );
                ToolNote::new(&format!(
                    "  +{lines} {}, {} bytes",
                    if *lines == 1 { "line" } else { "lines" },
                    format_count(*bytes)
                ))
                .push_with_style(width, out, edit_style(Color::DarkGrey));
                if show_tool_output {
                    if let Some(preview) = preview.as_deref().filter(|preview| !preview.is_empty())
                    {
                        HardLines::with_style(preview, "+ ", edit_style(Color::Green))
                            .draw(width, out);
                    }
                }
            }
            ToolView::Typed(TypedView::Bash { command, status }) => command.draw(
                "bash",
                width,
                show_tool_output,
                expanded,
                bash_style(*status),
                out,
            ),
            ToolView::Typed(TypedView::Subagent { agent, task }) => {
                task.draw_subagent(agent, width, show_tool_output, out)
            }
            _ => return None,
        }
        Some(())
    }

    /// The rows for a result; a `bash` result is previewed in place.
    fn draw_result(
        &self,
        width: usize,
        show_tool_output: bool,
        expanded: bool,
        text: &str,
        is_error: bool,
        out: &mut Vec<RenderedLine>,
    ) -> Option<()> {
        let name = match self {
            ToolView::Result { name } => name,
            _ => return None,
        };
        let prefix = format!("[tool result: {name}]");
        let body = text.strip_prefix(&prefix).unwrap_or(text);
        let body = body.strip_prefix('\n').unwrap_or(body);
        let body = body.strip_suffix('\n').unwrap_or(body);
        let lines: Vec<&str> = if body.is_empty() {
            Vec::new()
        } else {
            body.split('\n').collect()
        };

        let expanded = expanded || show_tool_output;
        let shown = if expanded {
            lines.len()
        } else {
            lines.len().min(TOOL_PREVIEW_LINES)
        };
        if shown == 0 {
            ToolNote::new("  │ (no output)").push_with_style(
                width,
                out,
                bash_style(if is_error {
                    BashStatus::Failed
                } else {
                    BashStatus::Success
                }),
            );
        } else {
            let body: Vec<String> = lines[..shown]
                .iter()
                .map(|line| (*line).to_string())
                .collect();
            HardLines::with_style(
                &body,
                "│ ",
                bash_style(if is_error {
                    BashStatus::Failed
                } else {
                    BashStatus::Success
                }),
            )
            .draw(width, out);
        }

        let hidden = lines.len().saturating_sub(shown);
        if hidden > 0 {
            ToolNote::new(&format!(
                "  {} {hidden} more lines · Ctrl-] expand",
                if is_error { "!" } else { "▸" }
            ))
            .push(width, out);
        } else if expanded && lines.len() > TOOL_PREVIEW_LINES {
            ToolNote::new(&format!(
                "  {} Ctrl-] collapse",
                if is_error { "!" } else { "▾" }
            ))
            .push(width, out);
        }
        Some(())
    }
}

impl Command {
    /// A shell command: its first line, then a preview of the body.
    fn draw(
        &self,
        name: &str,
        width: usize,
        show_tool_output: bool,
        expanded: bool,
        style: Style,
        out: &mut Vec<RenderedLine>,
    ) {
        let header = if self.first.is_empty() {
            format!("→ {name}")
        } else {
            format!("→ {name} {}", self.first)
        };
        let clipped = clip_to_width(&header, width) != header;
        ToolHeader::new(&header).push_with_style(width, out, style);
        let expanded = expanded || show_tool_output;

        if self.line_count == 1 {
            if clipped {
                if expanded {
                    HardLines::with_style(&[self.first.clone()], "│ ", style).draw(width, out);
                    ToolNote::new("  Ctrl-] collapse").push(width, out);
                } else {
                    ToolNote::new(&format!(
                        "  ▸ {} chars · Ctrl-] expand",
                        format_count(self.total_chars)
                    ))
                    .push(width, out);
                }
            }
            return;
        }

        // The stored body is already bounded, so this cannot grow with the size of
        // the script. The header already drew the first line, so the preview keeps
        // `TOOL_PREVIEW_LINES` rows in total.
        let body = self.body_lines();
        let shown = if expanded {
            body.len()
        } else {
            body.len().min(TOOL_PREVIEW_LINES.saturating_sub(1))
        };
        HardLines::with_style(&body[..shown], "│ ", style).draw(width, out);

        let undrawn = self.line_count.saturating_sub(1 + shown);
        if expanded {
            if undrawn > 0 {
                ToolNote::new(&format!("  {undrawn} more lines · Ctrl-] expand")).push(width, out);
            } else {
                ToolNote::new("  Ctrl-] collapse").push(width, out);
            }
        } else if undrawn > 0 {
            ToolNote::new(&format!("  ▸ {undrawn} more lines · Ctrl-] expand")).push(width, out);
        }
    }

    /// `→ subagent <agent>` plus the first line of the task, so a delegation is
    /// distinguishable from a tool the parent ran itself.
    fn draw_subagent(
        &self,
        agent: &str,
        width: usize,
        show_tool_output: bool,
        out: &mut Vec<RenderedLine>,
    ) {
        let header = if self.first.is_empty() {
            format!("→ subagent {agent}")
        } else {
            format!("→ subagent {agent} · {}", self.first)
        };
        ToolHeader::new(&header).push(width, out);
        if self.line_count > 1 {
            ToolNote::new(&format!(
                "  … {} more lines, {} chars",
                self.line_count - 1,
                format_count(self.total_chars)
            ))
            .push(width, out);
            if show_tool_output {
                for line in self.body_lines() {
                    ToolNote::new(&format!("  {line}")).push(width, out);
                }
            }
        }
    }
}

/// A tool request's header row: `→ name …`, clipped with an ellipsis.
pub(crate) struct ToolHeader<'a> {
    text: &'a str,
}

impl<'a> ToolHeader<'a> {
    fn new(text: &'a str) -> Self {
        Self { text }
    }

    fn push(&self, width: usize, out: &mut Vec<RenderedLine>) {
        self.push_with_style(
            width,
            out,
            Style::fg(Color::Cyan).merge(Style {
                bold: true,
                ..Style::default()
            }),
        );
    }

    fn push_with_style(&self, width: usize, out: &mut Vec<RenderedLine>, style: Style) {
        ToolRow::new(
            self.text,
            style.merge(Style {
                bold: true,
                ..Style::default()
            }),
        )
        .push(width, out);
    }
}

fn edit_header_style() -> Style {
    Style::fg(Color::Cyan).merge(Style {
        bg: Some(EDIT_BACKGROUND),
        bold: true,
        ..Style::default()
    })
}

/// A dim note under a tool row: a preview, a count, or an expansion marker.
pub(crate) struct ToolNote<'a> {
    text: &'a str,
}

impl<'a> ToolNote<'a> {
    fn new(text: &'a str) -> Self {
        Self { text }
    }

    fn push(&self, width: usize, out: &mut Vec<RenderedLine>) {
        self.push_with_style(width, out, Style::fg(Color::DarkGrey));
    }

    fn push_with_style(&self, width: usize, out: &mut Vec<RenderedLine>, style: Style) {
        ToolRow::new(self.text, style).push(width, out);
    }
}

pub(crate) struct ToolRow<'a> {
    text: &'a str,
    style: Style,
}

impl<'a> ToolRow<'a> {
    fn new(text: &'a str, style: Style) -> Self {
        Self { text, style }
    }

    fn push(&self, width: usize, out: &mut Vec<RenderedLine>) {
        self.push_with_style(width, out, self.style);
    }

    fn push_with_style(&self, width: usize, out: &mut Vec<RenderedLine>, style: Style) {
        out.push(RenderedLine {
            spans: vec![Span::new(clip_with_ellipsis(self.text, width), style)],
        });
        if style.bg.is_some() {
            let line = out.last_mut().expect("just pushed tool row");
            fill_background(&mut line.spans, width, style);
        }
    }
}

/// One side of a `str_replace` diff, capped to [`DIFF_LINES`] rows.
pub(crate) struct DiffSide<'a> {
    marker: &'a str,
    style: Style,
    lines: &'a [String],
}

impl<'a> DiffSide<'a> {
    fn with_style(marker: &'a str, style: Style, lines: &'a [String]) -> Self {
        Self {
            marker,
            style,
            lines,
        }
    }

    fn draw(&self, width: usize, out: &mut Vec<RenderedLine>) {
        let shown = self.lines.len().min(DIFF_LINES);
        HardLines::with_style(&self.lines[..shown], self.marker, self.style).draw(width, out);
        if shown < self.lines.len() {
            ToolNote::new(&format!("  … {} more lines", self.lines.len() - shown))
                .push_with_style(width, out, self.style);
        }
    }
}

/// Rows that keep their line breaks: code, quotes and command bodies.
pub(crate) struct HardLines<'a> {
    lines: &'a [String],
    marker: &'a str,
    style: Style,
}

impl<'a> HardLines<'a> {
    pub(crate) fn new(lines: &'a [String], marker: &'a str, color: Color) -> Self {
        Self::with_style(lines, marker, Style::fg(color))
    }

    pub(crate) fn with_style(lines: &'a [String], marker: &'a str, style: Style) -> Self {
        Self {
            lines,
            marker,
            style,
        }
    }

    pub(crate) fn draw(&self, width: usize, out: &mut Vec<RenderedLine>) {
        let prefix = vec![Span::new(
            clip_to_width(self.marker, width.saturating_sub(1).max(1)),
            self.style,
        )];
        let prefix_width = spans_width(&prefix);
        let available = width.saturating_sub(prefix_width).max(1);

        for line in self.lines {
            let expanded = expand_tabs(line);
            if expanded.is_empty() {
                let mut spans = prefix.clone();
                fill_background(&mut spans, width, self.style);
                out.push(RenderedLine { spans });
                continue;
            }
            let mut rest = expanded;
            loop {
                let (head, tail) = split_str_at_width(&rest, available);
                let mut spans = prefix.clone();
                if !head.is_empty() {
                    push_span_merged(&mut spans, Span::new(head, self.style));
                }
                fill_background(&mut spans, width, self.style);
                out.push(RenderedLine { spans });
                if tail.is_empty() {
                    break;
                }
                rest = tail;
            }
        }
    }
}

fn frame_tool_rows(out: &mut Vec<RenderedLine>, start: usize, width: usize, style: Style) {
    let inner_width = width.saturating_sub(2);
    for line in &mut out[start..] {
        let used = spans_width(&line.spans);
        if used < inner_width {
            push_span_merged(
                &mut line.spans,
                Span::new(" ".repeat(inner_width - used), style),
            );
        }
        let mut spans = Vec::with_capacity(line.spans.len() + 2);
        spans.push(Span::new("│", style));
        spans.extend(std::mem::take(&mut line.spans));
        spans.push(Span::new("│", style));
        line.spans = spans;
    }
    let horizontal = "─".repeat(inner_width);
    out.insert(
        start,
        RenderedLine {
            spans: vec![
                Span::new("┌", style),
                Span::new(horizontal.clone(), style),
                Span::new("┐", style),
            ],
        },
    );
    out.push(RenderedLine {
        spans: vec![
            Span::new("└", style),
            Span::new(horizontal, style),
            Span::new("┘", style),
        ],
    });
}

fn fill_background(spans: &mut Vec<Span>, width: usize, style: Style) {
    if style.bg.is_some() {
        let used = spans_width(spans);
        if used < width {
            push_span_merged(spans, Span::new(" ".repeat(width - used), style));
        }
    }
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

/// How full the model's context window is, driving the status-line color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ContextLevel {
    Normal,
    Warning,
    Critical,
}

/// Context-window usage shown in the status line. The text is preformatted by
/// the binary so the UI crate does not need token-counting logic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextUsage {
    pub text: String,
    pub level: ContextLevel,
}

/// One row in the session or rewind picker. `detail` is preformatted by the
/// binary so the UI crate does not need to know about the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionChoice {
    pub id: String,
    pub title: String,
    pub detail: String,
}

/// One command offered by the input autocomplete. Names include the leading
/// slash; descriptions come from the `commands` crate via the binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandEntry {
    pub name: String,
    /// Inline usage hint such as `[on|off]`; empty for zero-argument commands.
    pub arguments: String,
    pub description: String,
}

/// The filtered command list shown above the input while the user types `/...`.
pub struct CommandMenu<'a> {
    pub items: Vec<&'a CommandEntry>,
    pub selected: usize,
}

/// One mention offered by the `@` autocomplete: an agent, a file, or a
/// directory. Kept separate from [`CommandEntry`] because a mention is inserted
/// after an `@` rather than run as a command.
pub use mentions::MentionEntry as MentionSuggestion;

/// The filtered mention list shown above the input while the user types `@...`.
pub struct MentionMenu<'a> {
    pub items: Vec<&'a MentionSuggestion>,
    pub selected: usize,
    /// Character index of the `@` being completed, so the token can be replaced.
    pub start: usize,
    /// Whether the token was opened with a quote, so completion can keep it.
    pub quoted: bool,
}

/// Which list the picker is showing. Rewind reuses `SessionChoice` with the
/// message `seq` in `id` so the UI crate stays store-agnostic; models put the
/// model name in `id`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PickerKind {
    #[default]
    Sessions,
    Rewind,
    Models,
    /// Saved providers offered by `/provider`.
    Providers,
    /// Storage scope picker for `/skill add`.
    SkillScope,
    /// Models fetched as the next step of `/provider`.
    ProviderModels,
    Effort,
}

#[derive(Debug, Clone, Default)]
pub struct Picker {
    pub kind: PickerKind,
    pub items: Vec<SessionChoice>,
    pub selected: usize,
}

/// A model-managed background process shown in the same panel as user shells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedJobRow {
    pub id: String,
    pub command: String,
    pub status: String,
    pub log: String,
}

/// Selection state for the background shells panel.
#[derive(Debug, Clone, Default)]
pub struct ShellPicker {
    pub selected: usize,
}

/// State for the interactive agent creation form (`/agents add` in the TUI).
#[derive(Debug, Clone, Default)]
pub struct AgentForm {
    pub step: AgentFormStep,
    pub name: String,
    pub description: String,
    /// `None` keeps the session default.
    pub model: Option<String>,
    pub provider: Option<String>,
    pub system_prompt: String,
    pub generating: bool,
    /// Permission rules selected at step 6.
    pub permissions: Vec<Rule>,
    /// Index of the highlighted permission row in step 6.
    pub permission_selected: usize,
    /// Error message shown at the top of the current step.
    pub error: Option<String>,
    /// Whether "allow all" is selected at the permissions step.
    pub allow_all: bool,
}

/// Which screen of the agent creation form is currently shown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AgentFormStep {
    /// Enter the agent's name.
    #[default]
    Name,
    /// Enter a brief description.
    Description,
    /// Enter a preferred model (blank = none).
    Model,
    /// Enter a preferred provider (blank = none).
    Provider,
    /// AI generates a system prompt from name + description; user reviews/edits.
    Generate,
    /// Review all fields before choosing permissions.
    Review,
    /// Choose which permissions to grant.
    Permissions,
    /// Form complete; the caller saves the agent.
    Done,
}

impl AgentForm {
    /// Starts a new form at the name step.
    pub fn start() -> Self {
        Self {
            step: AgentFormStep::Name,
            permissions: default_permissions(),
            ..Default::default()
        }
    }

    /// Returns the help line shown at the bottom of the current step.
    pub fn help(&self) -> String {
        match self.step {
            AgentFormStep::Name => {
                "Agent name (letters, digits, '-', '_', max 64 chars). Enter next, Esc cancel."
                    .to_string()
            }
            AgentFormStep::Description => {
                "Brief description (blank ok). Enter next, Shift-Enter newline, Esc cancel."
                    .to_string()
            }
            AgentFormStep::Model => {
                "Preferred model (blank = keep session default). Enter next, Esc cancel."
                    .to_string()
            }
            AgentFormStep::Provider => {
                "Preferred provider (blank = keep session default). Enter next, Esc cancel."
                    .to_string()
            }
            AgentFormStep::Generate => {
                "Edit the AI-generated prompt. Enter next, Shift-Enter newline, Esc cancel."
                    .to_string()
            }
            AgentFormStep::Review => {
                "Review everything. Enter choose permissions, ←/h back, Esc cancel.".to_string()
            }
            AgentFormStep::Permissions => {
                "↑/↓ move, Space toggle allow/deny, A toggle allow-all, Enter save, ←/h back, Esc cancel."
                    .to_string()
            }
            AgentFormStep::Done => "Ready to save. Press a key to create the agent and return.".to_string(),
        }
    }

    /// The step's name, shown in the form's title bar.
    pub fn step_label(&self) -> &'static str {
        self.step.label()
    }

    /// The step's position in the seven-step flow, for the header line.
    pub fn step_number(&self) -> usize {
        self.step.number()
    }
}

impl AgentFormStep {
    pub fn label(self) -> &'static str {
        match self {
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

    pub fn number(self) -> usize {
        match self {
            AgentFormStep::Name => 1,
            AgentFormStep::Description => 2,
            AgentFormStep::Model => 3,
            AgentFormStep::Provider => 4,
            AgentFormStep::Generate => 5,
            AgentFormStep::Review => 6,
            AgentFormStep::Permissions | AgentFormStep::Done => 7,
        }
    }
}

impl Picker {
    pub fn selected(&self) -> Option<&SessionChoice> {
        self.items.get(self.selected)
    }

    pub(super) fn move_by(&mut self, delta: isize) {
        if self.items.is_empty() {
            return;
        }
        let last = self.items.len() - 1;
        self.selected = (self.selected as isize + delta).clamp(0, last as isize) as usize;
    }
}

/// An update from the chat/command layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    User(String),
    Assistant(String),
    /// A streamed assistant fragment; appended to the current assistant entry.
    AssistantDelta(String),
    /// Marks the streamed assistant entry as complete.
    AssistantEnd,
    Thinking(String),
    /// A streamed reasoning fragment; appended to the current thinking entry.
    ThinkingDelta(String),
    /// Marks the streamed reasoning entry as complete.
    ThinkingEnd,
    /// A tool request, shown before execution.
    ToolCall {
        name: String,
        arguments: String,
    },
    Tool {
        name: String,
        text: String,
        is_error: bool,
    },
    Error(String),
    Warning(String),
    Info(String),
    /// An info block that supersedes the previous block from the same source.
    ///
    /// Used for command output that is meant to be *read now* rather than kept
    /// in the conversation: repeating `/mcp search` updates the report in place
    /// An info block that replaces the previous one while it is still last.
    InfoBlock(String),
    /// Stamps subsequent entries with this owner until [`Update::AttributionEnd`].
    Attribution(String),
    AttributionEnd,
    /// Replaces the context-window usage shown in the status line.
    ContextUsage(ContextUsage),
    /// Replaces the session picker contents.
    Sessions(Vec<SessionChoice>),
    /// Replaces the rewind picker contents (`id` is the message `seq`).
    Rewind(Vec<SessionChoice>),
    /// Replaces the model picker contents (`id` is the model name).
    Models(Vec<SessionChoice>),
    /// Replaces the effort picker contents (`id` is the canonical effort level).
    Effort {
        items: Vec<SessionChoice>,
        selected: usize,
    },
    CloseSessions,
    Busy(bool),
    BackgroundJobs(Vec<ManagedJobRow>),
    Todos(Todos),
    /// A steering message reached the model; rendered where it landed.
    Steered {
        text: String,
    },
    SubagentStarted(SubagentRow),
    SubagentEvent {
        id: String,
        event: SubagentEventView,
    },
    SubagentFinished {
        id: String,
        steps: usize,
        stopped: Option<String>,
    },
    /// A tool call is waiting for permission; answered with [`Action::Permission`].
    Permission {
        tool: String,
        summary: String,
        /// What "allow for this session" grants, which can differ from `summary`.
        grant: String,
        /// Set when allowing would hand over arbitrary code execution.
        warning: String,
    },
    Decisions(Decisions),
    /// An administrative request is waiting for a key; answered with
    /// [`Action::Admin`].
    AdminRequest {
        /// The operation, already spelled as a human phrase (`install system package`).
        operation: String,
        target: String,
        reason: String,
        /// Whether `r` runs it now (a `privileged` command) instead of saying
        /// "I will do it myself".
        runs: bool,
    },
    /// The decision the turn is blocked on, answered with [`Action::Decide`] or
    /// [`Action::DecideFree`].
    DecisionPrompt(DecisionPrompt),
}

/// An `ask` permission prompt waiting for a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionPrompt {
    pub tool: String,
    pub summary: String,
    pub grant: String,
    pub warning: String,
}

/// A `request_admin` prompt waiting for a key.
///
/// Deliberately not a [`PermissionPrompt`] with other words: the answers are
/// different (there is no `allow for this session`, because an administrative
/// approval covers one request and grants nothing), and the band says so. The
/// two phases are the point — the user first agrees to act, then reports what
/// happened — so the key set changes with [`AdminStage`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminPrompt {
    /// The operation as a phrase, e.g. `install system package`.
    pub operation: String,
    /// The package or service name, validated before it reached here.
    pub target: String,
    /// The model's reason, with control characters removed.
    pub reason: String,
    pub stage: AdminStage,
    /// Whether the harness runs this request itself, so `r` means "run it now".
    pub runs: bool,
}

/// Which phase a [`AdminPrompt`] is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminStage {
    /// `[r] review and perform it` / `[n] deny`.
    Reviewing,
    /// The user accepted; `[c]` / `[f]` / Esc reports the outcome.
    Waiting,
}

impl AdminPrompt {
    /// Whether the user has not yet agreed to act.
    pub fn reviewing(&self) -> bool {
        self.stage == AdminStage::Reviewing
    }

    /// Whether the harness executes this request after `r`.
    ///
    /// A privileged request has no second phase: the user approves that exact
    /// command line and it runs. Asking them afterwards whether they performed it
    /// would invite a report about something they never did.
    pub fn runs(&self) -> bool {
        self.runs
    }

    /// Moves to the second phase, after `r`. A no-op when already waiting, and
    /// for a request the harness runs (there is no second phase to move to).
    pub fn begin_waiting(&mut self) {
        if self.runs {
            return;
        }
        self.stage = AdminStage::Waiting;
    }

    /// Strips control characters from model-supplied text.
    ///
    /// The text is about to be drawn into a terminal that interprets escape
    /// sequences, and it was written by a model: a `\x1b[2J` in a "reason" would
    /// clear the screen the user is reading the request on. Newlines and tabs
    /// survive, because they only affect layout inside the band.
    pub fn sanitize(text: &str) -> String {
        text.chars()
            .filter(|c| *c == '\n' || *c == '\t' || !c.is_control())
            .collect()
    }
}

/// The TODO list as the pane draws it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Todos {
    pub items: Vec<TodoRow>,
    pub total: usize,
    pub active: usize,
    pub completed: usize,
    /// The session the UI is presenting; its group is drawn first.
    pub main_owner: Option<String>,
}

/// The decision list as the panel draws it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Decisions {
    pub items: Vec<DecisionRow>,
    pub pending: usize,
    pub answered: usize,
    pub main_owner: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionRow {
    pub id: String,
    pub question: String,
    pub options: Vec<String>,
    pub context: String,
    pub answer: Option<usize>,
    pub answer_text: Option<String>,
    pub owner: String,
    pub owner_label: String,
}

/// The decision the turn is blocked on, rendered as a modal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionPrompt {
    pub id: String,
    pub question: String,
    pub options: Vec<String>,
    pub context: String,
    /// True for `multiple_ask`: options are checkboxes and Enter submits the
    /// ticked set. Typing clears the ticks, since the tool takes one or the other.
    pub multiple: bool,
}

impl Decisions {
    /// Parses the JSON snapshot the `decision` crate emits, or `None` for
    /// anything unparseable.
    pub fn from_json(raw: &str) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_str(raw).ok()?;
        let items = value
            .get("items")?
            .as_array()?
            .iter()
            .map(|item| {
                Some(DecisionRow {
                    id: item.get("id")?.as_str()?.to_string(),
                    question: item.get("question")?.as_str()?.to_string(),
                    options: item
                        .get("options")?
                        .as_array()?
                        .iter()
                        .map(|option| option.as_str().map(str::to_string))
                        .collect::<Option<Vec<_>>>()?,
                    context: item.get("context")?.as_str()?.to_string(),
                    answer: item
                        .get("answer")
                        .and_then(|a| a.as_u64())
                        .map(|n| n as usize),
                    answer_text: item
                        .get("answer_text")
                        .and_then(|t| t.as_str())
                        .map(str::to_string),
                    owner: item
                        .get("owner")
                        .and_then(|owner| owner.as_str())
                        .unwrap_or_default()
                        .to_string(),
                    owner_label: item
                        .get("owner_label")
                        .and_then(|label| label.as_str())
                        .unwrap_or_default()
                        .to_string(),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let count = |key: &str| value.get(key).and_then(|n| n.as_u64()).unwrap_or(0) as usize;
        Some(Self {
            pending: count("pending"),
            answered: count("answered"),
            main_owner: value
                .get("main_owner")
                .and_then(|owner| owner.as_str())
                .map(str::to_string),
            items,
        })
    }
}

/// One TODO row: the handle `todo_list` prints, its title, and its state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TodoRow {
    pub id: String,
    pub title: String,
    pub completed: bool,
    /// Session id that owns the item; the pane groups on this.
    pub owner: String,
    /// Display name for the owner (`leader`, `explorer`, ...).
    pub owner_label: String,
}

impl Todos {
    /// Parse the JSON snapshot the `todo` crate emits.
    ///
    /// Returns `None` for anything unparseable so a version skew shows a stale
    /// panel instead of a panic or an empty list that looks like real data.
    pub fn from_json(raw: &str) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_str(raw).ok()?;
        let items = value
            .get("items")?
            .as_array()?
            .iter()
            .map(|item| {
                Some(TodoRow {
                    id: item.get("id")?.as_str()?.to_string(),
                    title: item.get("title")?.as_str()?.to_string(),
                    completed: item.get("completed")?.as_bool()?,
                    // Pre-owner snapshots (and hand-written test fixtures) have
                    // no owner; treat them as one unlabelled group.
                    owner: item
                        .get("owner")
                        .and_then(|owner| owner.as_str())
                        .unwrap_or_default()
                        .to_string(),
                    owner_label: item
                        .get("owner_label")
                        .and_then(|label| label.as_str())
                        .unwrap_or_default()
                        .to_string(),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let count = |key: &str| value.get(key).and_then(|n| n.as_u64()).unwrap_or(0) as usize;
        Some(Self {
            total: count("total"),
            active: count("active"),
            completed: count("completed"),
            main_owner: value
                .get("main_owner")
                .and_then(|owner| owner.as_str())
                .map(str::to_string),
            items,
        })
    }

    /// Progress over every owner, or `None` for an empty list.
    pub fn done_of(&self) -> Option<(usize, usize)> {
        if self.total == 0 {
            None
        } else {
            Some((self.completed, self.total))
        }
    }

    /// Progress for the presented session only, so a running child's plan never
    /// lands in the leader's gauge.
    pub fn main_done_of(&self) -> Option<(usize, usize)> {
        let Some(main) = &self.main_owner else {
            return self.done_of();
        };
        let items: Vec<&TodoRow> = self
            .items
            .iter()
            .filter(|item| &item.owner == main)
            .collect();
        if items.is_empty() {
            None
        } else {
            Some((
                items.iter().filter(|item| item.completed).count(),
                items.len(),
            ))
        }
    }
}

/// What the caller should do after a key event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// The user pressed Enter on non-empty input. The input has been cleared.
    Submit(String),
    /// The user pressed Enter while a turn was running. The input has been
    /// cleared and the text should be handed to the running turn.
    Steer(String),
    /// Copy a completed transcript selection to the terminal clipboard.
    Copy(String),
    Quit,
    /// Interrupt an in-progress model turn (ESC while busy).
    Interrupt,
    /// `Ctrl-B` while a `bash` call is in flight: move that command to the
    /// background instead of waiting for it.
    ///
    /// Distinct from [`Action::Interrupt`] because the gesture is the opposite of
    /// a stop — the work keeps running and the turn carries on, so the caller must
    /// not touch the cancel token.
    Background,
    /// Stop the selected managed background job.
    KillManagedJob(String),
    /// Toggle collapse of a thinking entry at the given index.
    ToggleCollapse(usize),
    /// The user chose a session in the picker.
    PickSession(String),
    /// The user chose a message to rewind to, identified by its `seq`.
    PickRewind(i64),
    /// The user chose a provider in the `/provider` picker.
    PickProvider(String),
    /// The user chose a model in the `/provider` model picker.
    PickProviderModel(String),
    /// The user dismissed a provider selection popup with Escape.
    CancelProvider,
    /// The user chose a model in the `/models` picker (`id` is the model name).
    PickModel(String),
    /// The user chose a level in the `/effort` picker.
    PickEffort(String),
    /// The user chose a skill storage scope.
    PickSkillScope(String),

    /// The agent creation form reached Done and the user pressed a key to
    /// confirm saving. The caller saves the agent and clears the form.
    AgentFormDone,
    /// Answer an open permission prompt.
    Permission(Approval),
    /// Answer an open administrative request with the key the user pressed.
    Admin(permissions::AdminReply),
    /// Answer the open decision modal with the 0-based option index.
    Decide(usize),
    /// Answer the open decision modal with free text typed on the input line.
    DecideFree(String),
    /// Answer a `multiple_ask` modal with the 0-based option indices ticked.
    DecideMulti(Vec<usize>),
}

/// Keep memory bounded for very long sessions; the scrollback is best-effort.
pub(super) const MAX_ENTRIES: usize = 2_000;

/// Hard cap on the number of sub-agent rows shown; the oldest row drops first.
pub(crate) const MAX_SUBAGENT_ROWS: usize = 16;

/// The structured view of one sub-agent event (non-finished cases only),
/// mirroring the chat-side `SubagentEvent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubagentEventView {
    ToolCall { tool: String, detail: String },
    Message { text: String },
    Warning { text: String },
}

/// Lifecycle state of one sub-agent row.
///
/// `Interrupted` means the parent turn ended before the child reported a
/// finish — for example the user pressed Esc while the delegation was running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubagentStatus {
    Running,
    Finished { stopped: Option<String> },
    Interrupted,
}

/// A clickable region of the docked sub-agent pane, recorded by the renderer
/// each frame so a click can focus that child's transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SubagentHit {
    pub row: usize,
    pub x: usize,
    pub id: String,
}

/// Which section of the docked right column a row belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelSection {
    Todos,
    Subagents,
    Decisions,
}

/// The rows one section of the docked column occupied in the last frame.
/// `top` is the section's title row, which also toggles collapse on a click.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PanelSectionLayout {
    pub(crate) section: PanelSection,
    pub(crate) top: usize,
    pub(crate) bottom: usize,
}

/// Geometry of the docked right column for the current frame, recorded by the
/// renderer so mouse input knows when it is over the pane, which section it is
/// over, and whether it landed on a section's collapse header.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PanelLayout {
    /// Left edge of the pane's content, so a click on the separator stays a
    /// transcript click.
    pub(crate) x: usize,
    pub(crate) sections: Vec<PanelSectionLayout>,
}

/// User state for one docked section: collapsed to just its title, and how far
/// its rows are scrolled from the top.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PanelSectionState {
    pub(crate) collapsed: bool,
    pub(crate) scroll: usize,
    /// The furthest scroll the last frame could actually use, recorded by the
    /// renderer. A section whose rows wrap is longer than its item count, so a
    /// guess at the limit would make the bottom of the list unreachable; zero
    /// means the section has not been drawn yet.
    pub(crate) max_scroll: usize,
}

/// One row in the sub-agent pane, newest last.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentRow {
    pub id: String,
    pub agent: String,
    pub provider: String,
    pub model: String,
    pub task: String,
    pub status: SubagentStatus,
    pub steps: usize,
    pub last: String,
}
