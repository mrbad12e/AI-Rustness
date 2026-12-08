use super::*;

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
    /// Parsed once per entry. Wrapping still happens at draw time, so resizing
    /// reflows without reparsing the Markdown.
    pub(crate) blocks: Vec<Block>,
    /// Set while streamed deltas are still being appended. Lets `apply` extend
    /// the current entry instead of starting a new one.
    pub(crate) streaming: bool,
    /// The tool behind a request or result row. Kept so the transcript can
    /// render tool-specific views instead of a clipped JSON argument dump.
    pub(crate) tool: Option<Tool>,
    /// User-set collapse state for thinking entries.
    pub(crate) collapsed: bool,
    /// User-set expansion for a `bash`/`execute` request or result row. The
    /// default keeps a short preview visible; clicking the row swaps between
    /// that preview and the full body.
    pub(crate) expanded: bool,
    /// A compacted context span this entry marks the boundary of. When `Some`,
    /// the entry is a collapsible/expandable row: collapsed it shows a single
    /// placeholder marker, expanded it renders its `blocks` (summary plus the
    /// raw folded rows).
    pub compacted: Option<CompactedSpan>,
    /// Wrapped lines, reused while the entry, width, and tool toggle agree.
    /// `None` means the entry needs (re)wrapping at the current width.
    pub(crate) layout: Option<EntryLayout>,
    /// The sub-agent whose streamed block produced this entry (`None` = the
    /// session's own output). Stamped at creation from `App::current_owner`;
    /// never changed afterwards, so a later attribution cannot restamp history.
    pub(crate) owner: Option<String>,
}

/// Wrapped output for one entry, cached between frames.
///
/// Entries are immutable once a turn finishes, so re-wrapping them on every
/// repaint was pure waste: a long transcript spent tens of milliseconds per
/// frame computing the same lines. The cache is keyed by the width and the
/// tool-output toggle, both of which select a different render path.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct EntryLayout {
    pub(crate) width: usize,
    pub(crate) show_tool_output: bool,
    pub(crate) lines: Vec<RenderedLine>,
}

/// One collapsed/expandable compacted context span in the transcript.
///
/// `rows` is how many messages were folded into the span, which is all the
/// collapsed placeholder needs. The expanded view is `Entry.text`, already
/// preformatted by the binary that built the entry.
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
    },
    /// A delegation: which agent, and the start of the task it was given.
    Subagent {
        agent: String,
        task: Command,
    },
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

/// Lines drawn from each side of a `str_replace`. Whole-file arguments would
/// otherwise push the rest of the turn off screen.
pub(crate) const DIFF_LINES: usize = 8;

/// Lines of a `bash`/`execute` command or result shown while it is collapsed.
/// A long command is the common case, and four lines are enough to tell what
/// it is doing without turning every tool call into a wall of shell.
pub(crate) const TOOL_PREVIEW_LINES: usize = 4;

/// Lines of a command body kept for expansion. Past this the row reports the
/// remainder instead of pinning an unbounded script in memory.
pub(crate) const TOOL_EXPAND_LINES: usize = 200;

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
        "str_replace" => parse_str_replace(arguments).map(|(path, removed, added)| {
            TypedView::StrReplace {
                path,
                removed,
                added,
            }
        }),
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
        }),
        // A delegation is drawn as one line: the agent it went to and the first line
        // of the task. The task is usually a paragraph, and the report that follows
        // is where the useful text is.
        "subagent" => parse_string_field(arguments, "task").map(|task| TypedView::Subagent {
            agent: parse_string_field(arguments, "agent")
                .filter(|agent| !agent.trim().is_empty())
                .unwrap_or_else(|| "general".to_string()),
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
        // Keep only what expansion can draw, and bound a single enormous line
        // as well, so a long script costs a bounded number of bytes instead of
        // its whole length.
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
            first: lines.first().map(|line| line.to_string()).unwrap_or_default(),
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

/// The generic `name(args)` row for a tool without a compact view.
///
/// The arguments are clipped *before* being formatted: a 20 KiB `bash` body
/// under a name with no typed view used to be rebuilt and re-clipped every
/// frame, which was the single most expensive thing the renderer did.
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
            Role::Tool => markdown::preformatted(&text),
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

    /// Attaches the tool behind this request or result row, so the transcript
    /// can draw a tool-specific view instead of a clipped argument dump.
    pub(super) fn with_tool(mut self, name: String, view: ToolView) -> Self {
        self.tool = Some(Tool { name, view });
        self
    }

    /// Appends streamed text and reparses the Markdown for the current width.
    ///
    /// Re-parsing the grown answer per delta is quadratic in its length, but the
    /// constants are small: a 48 KiB answer streamed in 136 deltas costs ~16 ms
    /// in total in a debug build (~0.1 ms per delta), so throttling the parse
    /// would buy nothing and would show raw Markdown in the meantime.
    pub(crate) fn append(&mut self, text: &str) {
        self.text.push_str(text);
        if self.role == Role::Assistant {
            self.blocks = markdown::parse(&self.text);
        } else if self.role == Role::Thinking {
            self.blocks = markdown::plain(&self.text);
        }
    }

    /// Wrapped lines for this entry at `width`.
    ///
    /// `None` means the caller must render it and then call [`Entry::store_layout`].
    /// The cache is a plain `&self` read so it can serve the common path without
    /// turning every caller into a `&mut` borrow.
    pub(crate) fn layout(&self, width: usize, show_tool_output: bool) -> Option<&[RenderedLine]> {
        self.layout
            .as_ref()
            .filter(|cached| cached.width == width && cached.show_tool_output == show_tool_output)
            .map(|cached| cached.lines.as_slice())
    }

    /// Remembers the lines just rendered, so the next frame can reuse them.
    ///
    /// Collapse state is not part of the key: a collapsed thinking entry is
    /// cached as its single marker line, and toggling collapse clears the cache.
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
            (ToolView::Typed(TypedView::Bash { .. }), Role::ToolCall) => {
                Some(tool.name.as_str())
            }
            // A failed command is an error row: those always show in full, so
            // they are not a collapsible preview.
            (ToolView::Result { name }, Role::Tool) if name == "bash" => Some(name.as_str()),
            _ => None,
        }
    }

    /// Whether a click on this row toggles it. Thinking blocks, shell
    /// previews, and compacted context spans are the only collapsible
    /// transcript rows.
    pub(crate) fn collapse_toggleable(&self) -> bool {
        self.role == Role::Thinking
            || self.tool_preview_name().is_some()
            || self.compacted.is_some()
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
/// message `seq` in `id` so the UI crate stays store-agnostic.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PickerKind {
    #[default]
    Sessions,
    Rewind,
}

#[derive(Debug, Clone, Default)]
pub struct Picker {
    pub kind: PickerKind,
    pub items: Vec<SessionChoice>,
    pub selected: usize,
}

/// Selection state for the background shells panel. The shells themselves
/// live in [`App::shells`], which outlives chat turns.
#[derive(Debug, Clone, Default)]
pub struct ShellPicker {
    pub selected: usize,
}

/// State for the interactive agent creation form (`/agents add` in the TUI).
///
/// Flow: name → description → preferred model → preferred provider →
/// AI-generated system prompt → review → permissions → save. Each step is a
/// separate screen with its own help line.
#[derive(Debug, Clone, Default)]
pub struct AgentForm {
    pub step: AgentFormStep,
    /// The agent name entered at step 1 (validated before proceeding).
    pub name: String,
    /// The agent description entered at step 2 (may be empty).
    pub description: String,
    /// Preferred model (None = keep session default).
    pub model: Option<String>,
    /// Preferred provider (None = keep session default).
    pub provider: Option<String>,
    /// The AI-generated system prompt at step 5 (user may edit before saving).
    pub system_prompt: String,
    /// Whether AI generation of the system prompt is in flight.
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
    /// instead of stacking a second, equally tall copy under the first, which
    /// buried the transcript after a few tries. The block is one entry so it can
    /// be replaced whole.
    InfoBlock(String),
    /// A one-time attribution header for a streamed sub-agent block (e.g.
    /// `[subagent:explorer]`), so the label cannot be mistaken for the parent's
    /// own output or repeated before every streaming delta. Stamps subsequent
    /// entries with this owner until [`Update::AttributionEnd`].
    Attribution(String),
    /// Closes the streamed block opened by [`Update::Attribution`]; entries
    /// created after this belong to the parent session again.
    AttributionEnd,
    /// Replaces the context-window usage shown in the status line.
    ContextUsage(ContextUsage),
    /// Replaces the session picker contents.
    Sessions(Vec<SessionChoice>),
    /// Replaces the rewind picker contents (`id` is the message `seq`).
    Rewind(Vec<SessionChoice>),
    CloseSessions,
    Busy(bool),
    /// Replaces the TODO panel contents. The payload is the JSON snapshot the
    /// `todo` crate produces, kept as a string so the UI needs no `todo` or
    /// serde model dependency; malformed JSON leaves the panel unchanged.
    Todos(Todos),
    /// A steering message actually reached the model; rendered where it landed
    /// in the transcript.
    Steered { text: String },
    /// A sub-agent run started; inserts or replaces a `Running` row.
    SubagentStarted(SubagentRow),
    /// A single structured event from a running child.
    SubagentEvent { id: String, event: SubagentEventView },
    /// A child run finished; sets the row's status and steps.
    SubagentFinished { id: String, steps: usize, stopped: Option<String> },
    /// A tool call is waiting for permission. The caller answers with
    /// [`Action::Permission`].
    Permission {
        tool: String,
        summary: String,
        /// What "allow for this session" grants, which can differ from
        /// `summary` (a shell ask is per program, not per line). Empty when
        /// there is nothing extra to show.
        grant: String,
        /// Set when allowing would hand over arbitrary code execution (an
        /// interpreter, a compiler driver, or a process launcher), because the
        /// policy reads a command string and never the child it starts.
        warning: String,
    },
    /// The model's full decision list, pushed after each change. Carries the
    /// JSON snapshot as opaque text so the UI crate needs no `decision` dep.
    Decisions(Decisions),
    /// The decision the turn is blocked on: rendered as a modal until it is
    /// answered. The caller answers with [`Action::Decide`] or [`Action::DecideFree`].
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

/// The TODO list as the pane draws it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Todos {
    pub items: Vec<TodoRow>,
    pub total: usize,
    pub active: usize,
    pub completed: usize,
    /// The session the UI is presenting. Its group is drawn first and the
    /// status line reports its progress; other owners are separate groups.
    pub main_owner: Option<String>,
}

/// One decision as the panel renders it: the question, its numbered options,
/// and the answer when one was given. Kept as plain strings so the UI crate
/// stays free of a `decision` or `serde` model dependency; the snapshot is
/// opaque JSON.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Decisions {
    pub items: Vec<DecisionRow>,
    pub pending: usize,
    pub answered: usize,
    /// The session the UI is presenting. The pane draws that list first and the
    /// status line reports its progress; other owners (sub-agent runs) are
    /// shown as separate groups.
    pub main_owner: Option<String>,
}

/// One row of the decisions pane: a numbered list with a cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionRow {
    pub id: String,
    pub question: String,
    pub options: Vec<String>,
    pub context: String,
    pub answer: Option<usize>,
    /// Free-text answer supplied outside the numbered options, if any.
    pub answer_text: Option<String>,
    pub owner: String,
    pub owner_label: String,
}

/// The decision the turn is blocked on: rendered as a modal while the model
/// waits for `decision_ask`'s answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionPrompt {
    pub id: String,
    pub question: String,
    pub options: Vec<String>,
    pub context: String,
    /// True for `multiple_ask`: options render as checkboxes, Space toggles the
    /// row under the cursor, and Enter submits the ticked set. Typing clears the
    /// ticks (the exclusive rule), because the tool takes either the set or the
    /// text, never both.
    pub multiple: bool,
}

impl Decisions {
    /// Parse the JSON snapshot the `decision` crate emits.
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

    /// `2/5`-style progress over every owner, or `None` for an empty list.
    pub fn done_of(&self) -> Option<(usize, usize)> {
        if self.total == 0 {
            None
        } else {
            Some((self.completed, self.total))
        }
    }

    /// Progress for the presented session only. Falls back to the whole list
    /// when no main owner is known (older snapshots, tests), and returns `None`
    /// when the main session has no items of its own — a running child must not
    /// put its plan in the leader's gauge.
    pub fn main_done_of(&self) -> Option<(usize, usize)> {
        let Some(main) = &self.main_owner else {
            return self.done_of();
        };
        let items: Vec<&TodoRow> = self.items.iter().filter(|item| &item.owner == main).collect();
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
    Quit,
    /// Interrupt an in-progress model turn (ESC while busy).
    Interrupt,
    /// Toggle collapse of a thinking entry at the given index.
    ToggleCollapse(usize),
    /// The user chose a session in the picker.
    PickSession(String),
    /// The user chose a message to rewind to, identified by its `seq`.
    PickRewind(i64),
    /// The agent creation form reached Done and the user pressed a key to
    /// confirm saving. The caller saves the agent and clears the form.
    AgentFormDone,
    /// Release (or re-acquire) mouse capture so the terminal's own drag-select
    /// and copy shortcuts work instead of being consumed by the TUI.
    ToggleMouseCapture,
    /// Answer an open permission prompt.
    Permission(Approval),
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

