//! Transcript and input state for the TUI.
//!
//! The app is intentionally independent of async code: callers feed it key
//! events and [`Update`]s, then draw it. That keeps most behavior unit-testable
//! without a terminal.

use std::collections::HashMap;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use permissions::{Approval, Decision, Rule};
use shells::Shells;
use crate::markdown::{self, Block};
use crate::render::RenderedLine;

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
    Execute {
        program: String,
        args: Vec<String>,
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

/// Files larger than this are summarized without keeping the body for the
/// Ctrl-O preview, so a huge `write_file` cannot pin megabytes in the App.
const PREVIEW_MAX_BYTES: usize = 64 * 1024;

/// Builds the display view for a tool call. Runs when the update arrives, never
/// per frame.
fn tool_view(name: &str, arguments: &str) -> ToolView {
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
        "execute" => parse_execute(arguments).map(|(program, args)| TypedView::Execute {
            program,
            args,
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
        // Only the first `DIFF_LINES` body lines can ever be drawn, so a long
        // script costs that many strings instead of its whole length.
        let body: Vec<String> = lines
            .iter()
            .skip(1)
            .take(DIFF_LINES)
            .map(|line| line.to_string())
            .collect();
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
fn tool_call_summary(name: &str, arguments: &str) -> String {
    const MAX_ARGS_CHARS: usize = 240;
    let clipped: String = arguments.chars().take(MAX_ARGS_CHARS).collect();
    if clipped.len() < arguments.len() {
        format!("{}({clipped}…)", name)
    } else {
        format!("{}({})", name, arguments)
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
            layout: None,
            owner: None,
        }
    }

    /// Attaches the tool behind this request or result row, so the transcript
    /// can draw a tool-specific view instead of a clipped argument dump.
    fn with_tool(mut self, name: String, view: ToolView) -> Self {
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

    fn move_by(&mut self, delta: isize) {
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
    },
}

/// An `ask` permission prompt waiting for a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionPrompt {
    pub tool: String,
    pub summary: String,
    pub grant: String,
}

/// Whether the docked TODO pane is on screen.
///
/// `Auto` is the ambient default: the pane exists exactly while the model has a
/// list. `Shown`/`Hidden` are the user's explicit overrides, so the toggle key
/// can bring it back and `reset` can return to ambient for a new session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TodosPane {
    #[default]
    Auto,
    Shown,
    Hidden,
}

/// Whether the docked sub-agent pane section is on screen.
///
/// Mirrors [`TodosPane`]: `Auto` is ambient while there are delegations,
/// `Shown`/`Hidden` are user overrides, and `reset` returns to `Auto`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SubagentPane {
    #[default]
    Auto,
    Shown,
    Hidden,
}

/// The TODO list as the pane draws it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Todos {
    pub items: Vec<TodoRow>,
    pub total: usize,
    pub active: usize,
    pub completed: usize,
}

/// One TODO row: the handle `todo_list` prints, its title, and its state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TodoRow {
    pub id: String,
    pub title: String,
    pub completed: bool,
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
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let count = |key: &str| value.get(key).and_then(|n| n.as_u64()).unwrap_or(0) as usize;
        Some(Self {
            total: count("total"),
            active: count("active"),
            completed: count("completed"),
            items,
        })
    }

    /// `2/5`-style progress, or `None` for an empty list.
    pub fn done_of(&self) -> Option<(usize, usize)> {
        if self.total == 0 {
            None
        } else {
            Some((self.completed, self.total))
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
    ToggleThinking,
    /// Open the session picker; the caller supplies `Update::Sessions`.
    OpenSessions,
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
}

/// Keep memory bounded for very long sessions; the scrollback is best-effort.
const MAX_ENTRIES: usize = 2_000;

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

pub struct App {
    title: String,
    entries: Vec<Entry>,
    input: String,
    /// Cursor position as a character index, not a byte offset.
    cursor: usize,
    /// Lines scrolled up from the bottom of the transcript.
    scroll: usize,
    /// Whether new entries should keep the view pinned to the bottom.
    follow: bool,
    busy: bool,
    /// Whether the current turn has started writing its answer. Reset when a
    /// turn begins so "answer started" is precise even when the transcript
    /// does not start with a user entry.
    answer_started: bool,
    thinking: bool,
    stream: bool,
    /// Whether the terminal reports mouse events. Disabled temporarily with
    /// Ctrl-G so native drag-select/copy works.
    mouse_capture: bool,
    /// `None` until the first usage update; the status line then omits the gauge.
    context_usage: Option<ContextUsage>,
    /// Whether successful tool output is drawn under its request row.
    show_tool_output: bool,
    /// Background shells started with `Ctrl-B`; they outlive chat turns.
    shells: Shells,
    /// Set while the shells panel is open.
    shells_panel: Option<ShellPicker>,
    /// The model's TODO list, pushed by the binary after every change.
    todos: Todos,
    /// Whether the docked TODO pane is ambient or explicitly overridden.
    todos_pane: TodosPane,
    /// The interactive agent creation form, when `/agents add` is active.
    agent_form: Option<AgentForm>,
    /// A model tool call waiting on an `ask` permission rule.
    permission: Option<PermissionPrompt>,
    tick: u64,
    picker: Option<Picker>,
    /// Commands available to the input autocomplete, set by the binary.
    commands: Vec<CommandEntry>,
    /// Installed skills offered after `/skill:` in the autocomplete.
    skills: Vec<CommandEntry>,
    /// Agents, files, and directories offered after `@` in the autocomplete.
    mentions: Vec<MentionSuggestion>,
    /// Index of the highlighted `@` suggestion.
    mention_selected: usize,
    /// Set by Esc so the `@` palette stays closed until the input is edited.
    mention_dismissed: bool,
    command_selected: usize,
    /// Set by Esc so the menu stays closed until the input is edited again.
    command_dismissed: bool,
    /// Bumped whenever transcript content changes. The renderer uses this to
    /// distinguish new output from a resize when anchoring a scrolled view.
    revision: u64,
    last_revision: u64,
    last_max_scroll: usize,
    /// The sub-agent whose streamed block is currently being written, if any.
    /// Entries created while this is `Some` are stamped with it as their owner.
    current_owner: Option<String>,
    /// Rows for delegated sub-agents, newest last, capped by
    /// [`MAX_SUBAGENT_ROWS`] (oldest drops first).
    subagents: Vec<SubagentRow>,
    /// Output produced by the child that is currently running, kept out of the
    /// main transcript. The binary reports a child through `SubagentStarted`, so
    /// everything written between that and `SubagentFinished` is the child's.
    child_entries: HashMap<String, Vec<Entry>>,
    /// The child whose output is currently being recorded, if any. `None` means
    /// entries belong to the main session transcript.
    route_child: Option<String>,
    /// The child whose transcript the main panel is showing. `None` is the
    /// session's own transcript; `Esc` or clicking the same row returns to it.
    focused_child: Option<String>,
    /// Clickable pane rows recorded by the renderer for the current frame.
    subagent_hits: Vec<SubagentHit>,
    /// Whether the docked sub-agent pane section is ambient or overridden.
    subagents_pane: SubagentPane,
    /// Maps each visible transcript row (0 = the first row under the title) to
    /// the entry it came from, so mouse clicks can toggle collapse on thinking
    /// entries. Populated by the renderer after the scroll offset is applied.
    pub(crate) row_to_entry: Vec<usize>,
}

impl App {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            entries: Vec::new(),
            input: String::new(),
            cursor: 0,
            scroll: 0,
            follow: true,
            busy: false,
            answer_started: false,
            thinking: true,
            stream: true,
            mouse_capture: true,
            context_usage: None,
            show_tool_output: false,
            shells: Shells::new(),
            shells_panel: None,
            todos: Todos::default(),
            todos_pane: TodosPane::Auto,
            agent_form: None,
            permission: None,
            tick: 0,
            picker: None,
            commands: Vec::new(),
            skills: Vec::new(),
            mentions: Vec::new(),
            mention_selected: 0,
            mention_dismissed: false,
            command_selected: 0,
            command_dismissed: false,
            revision: 0,
            last_revision: 0,
            last_max_scroll: 0,
            row_to_entry: Vec::new(),
            current_owner: None,
            subagents: Vec::new(),
            child_entries: HashMap::new(),
            route_child: None,
            focused_child: None,
            subagent_hits: Vec::new(),
            subagents_pane: SubagentPane::Auto,
        }
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Mutable access so the renderer can memoize each entry's wrapped lines.
    ///
    /// Deliberately narrow: the caller is the draw path, which only ever writes
    /// the layout cache. Anything that changes an entry's text or collapse state
    /// must invalidate it (see `Entry::invalidate_layout`).
    pub fn entries_mut(&mut self) -> &mut [Entry] {
        &mut self.entries
    }

    pub fn input(&self) -> &str {
        &self.input
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn scroll(&self) -> usize {
        self.scroll
    }

    pub fn follow(&self) -> bool {
        self.follow
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn last_revision(&self) -> u64 {
        self.last_revision
    }

    pub fn last_max_scroll(&self) -> usize {
        self.last_max_scroll
    }

    pub fn busy(&self) -> bool {
        self.busy
    }

    /// Whether the current busy turn has started writing its answer (as opposed
    /// to still thinking or calling tools). Used to decide whether a steering
    /// message should cut the answer short.
    pub fn streaming_answer(&self) -> bool {
        self.answer_started
    }

    pub fn thinking(&self) -> bool {
        self.thinking
    }

    pub fn stream(&self) -> bool {
        self.stream
    }

    /// Whether the terminal is currently reporting mouse events to the TUI.
    pub fn mouse_capture(&self) -> bool {
        self.mouse_capture
    }

    /// Records the terminal's mouse-capture state after the caller changes it.
    pub fn set_mouse_capture(&mut self, enabled: bool) {
        self.mouse_capture = enabled;
    }

    pub fn context_usage(&self) -> Option<&ContextUsage> {
        self.context_usage.as_ref()
    }

    /// Whether `Ctrl-O` has expanded tool output.
    pub fn shows_tool_output(&self) -> bool {
        self.show_tool_output
    }

    pub fn shells(&self) -> &Shells {
        &self.shells
    }

    /// How many background shells are still running.
    pub fn running_shells(&self) -> usize {
        self.shells.running()
    }

    /// The model's TODO list as last pushed by the binary.
    pub fn todos(&self) -> &Todos {
        &self.todos
    }

    /// The user's pane override: `Auto`, `Shown`, or `Hidden`.
    pub fn todos_pane(&self) -> TodosPane {
        self.todos_pane
    }

    /// The sub-agent rows, newest last.
    pub fn subagents(&self) -> &[SubagentRow] {
        &self.subagents
    }

    /// The child whose transcript the main panel is showing, if any.
    pub fn focused_child(&self) -> Option<&str> {
        self.focused_child.as_deref()
    }

    /// The row for the focused child, so the title can name its agent.
    pub fn focused_subagent(&self) -> Option<&SubagentRow> {
        let id = self.focused_child.as_deref()?;
        self.subagents.iter().find(|row| row.id == id)
    }

    /// The entries the main panel currently draws: the focused child's
    /// transcript, or the session's own.
    pub fn transcript_entries_mut(&mut self) -> &mut Vec<Entry> {
        match self.focused_child.clone() {
            Some(id) if self.child_entries.contains_key(&id) => {
                self.child_entries.get_mut(&id).expect("checked above")
            }
            _ => &mut self.entries,
        }
    }

    /// The entries recorded for one child, if it produced any.
    pub fn child_entries(&self, id: &str) -> Option<&[Entry]> {
        self.child_entries.get(id).map(|entries| entries.as_slice())
    }

    /// Focuses a child's transcript, or returns to the session transcript when
    /// the same child is focused again.
    pub fn toggle_focus(&mut self, id: &str) {
        if self.focused_child.as_deref() == Some(id) {
            self.focused_child = None;
        } else if self.subagents.iter().any(|row| row.id == id) {
            self.focused_child = Some(id.to_string());
        } else {
            return;
        }
        // Each view keeps no scroll state of its own; opening one starts at the
        // newest output, which is what a reader wanting to watch it expects.
        self.scroll = 0;
        self.follow = true;
        self.revision = self.revision.wrapping_add(1);
    }

    /// Returns the main panel to the session transcript.
    pub fn focus_main(&mut self) {
        if self.focused_child.take().is_some() {
            self.scroll = 0;
            self.follow = true;
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// Replaces the clickable pane regions recorded by the renderer.
    pub(crate) fn set_subagent_hits(&mut self, hits: Vec<SubagentHit>) {
        self.subagent_hits = hits;
    }

    /// The child whose pane row contains `(row, column)`, if any.
    pub(crate) fn subagent_hit_at(&self, row: usize, column: usize) -> Option<&str> {
        self.subagent_hits
            .iter()
            .find(|hit| hit.row == row && column >= hit.x)
            .map(|hit| hit.id.as_str())
    }

    /// Whether any sub-agent row is still running.
    pub fn has_running_subagent(&self) -> bool {
        self.subagents
            .iter()
            .any(|row| matches!(row.status, SubagentStatus::Running))
    }

    /// Whether the docked TODO pane should be drawn.
    ///
    /// This is the ambient state, not the layout: the renderer still hides it
    /// on terminals too narrow for a side-by-side split.
    pub fn todos_panel(&self) -> bool {
        match self.todos_pane {
            TodosPane::Shown => true,
            TodosPane::Hidden => false,
            TodosPane::Auto => self.todos.total > 0,
        }
    }

    /// Replaces the TODO list. An empty list returns the pane to ambient, so it
    /// cannot sit open on nothing after the model clears its plan; a later list
    /// appears again without a keypress.
    pub fn set_todos(&mut self, todos: Todos) {
        if todos.total == 0 {
            self.todos_pane = TodosPane::Auto;
        }
        self.todos = todos;
    }

    /// The user's sub-agent pane override: `Auto`, `Shown`, or `Hidden`.
    pub fn subagents_pane(&self) -> SubagentPane {
        self.subagents_pane
    }

    /// Whether the docked sub-agent section should be drawn.
    ///
    /// This is the ambient state, not the layout: the renderer still hides it
    /// on terminals too narrow for a side-by-side split.
    pub fn subagents_panel(&self) -> bool {
        match self.subagents_pane {
            SubagentPane::Shown => true,
            SubagentPane::Hidden => false,
            SubagentPane::Auto => !self.subagents.is_empty(),
        }
    }

    /// The collapse key (`Ctrl-K`, also `F4` and ``Ctrl-` ``): hide a visible
    /// pane, show a hidden one, and explain the empty case instead of doing
    /// nothing. A silent no-op here was indistinguishable from a dead key.
    fn toggle_todos_pane(&mut self) {
        if self.todos_panel() {
            self.todos_pane = TodosPane::Hidden;
            return;
        }
        if self.todos.total > 0 {
            self.todos_pane = TodosPane::Shown;
        } else {
            self.push(
                Role::Info,
                "No TODOs yet; the model adds them with todo_add.",
            );
        }
    }

    /// Ctrl-N: toggle the sub-agent section. Like the TODO toggle, an empty
    /// list explains itself instead of being a silent no-op, and `reset`
    /// re-arms `Auto` for a new session.
    fn toggle_subagents_pane(&mut self) {
        if self.subagents_panel() {
            self.subagents_pane = SubagentPane::Hidden;
            return;
        }
        if !self.subagents.is_empty() {
            self.subagents_pane = SubagentPane::Shown;
        } else {
            self.push(
                Role::Info,
                "No sub-agents yet; the model delegates with the subagent tool.",
            );
        }
    }

    pub fn shell_picker(&self) -> Option<&ShellPicker> {
        self.shells_panel.as_ref()
    }

    /// The active agent creation form, if any.
    pub fn agent_form(&self) -> Option<&AgentForm> {
        self.agent_form.as_ref()
    }

    /// The active agent creation form, if any (mutable).
    pub fn agent_form_mut(&mut self) -> Option<&mut AgentForm> {
        self.agent_form.as_mut()
    }

    /// Returns `true` when the form is at the Generate step and AI generation
    /// is in flight (waiting for the caller to produce a system prompt).
    pub fn agent_form_needs_generation(&self) -> bool {
        matches!(
            self.agent_form.as_ref(),
            Some(form) if form.step == AgentFormStep::Generate && form.generating
        )
    }

    /// Sets the AI-generated system prompt and advances the form to Review.
    pub fn set_agent_generated_prompt(&mut self, prompt: impl Into<String>) {
        let prompt = prompt.into();
        if self.agent_form.is_none() {
            return;
        }
        // Keep the editable buffer in sync so back-navigating to the Generate
        // step shows the generated text instead of an empty field.
        self.set_input(prompt.clone());
        let Some(form) = self.agent_form.as_mut() else {
            return;
        };
        form.system_prompt = prompt;
        form.generating = false;
        form.step = AgentFormStep::Review;
    }

    /// Takes the completed agent form and returns the `Agent` to save.
    /// Returns `None` unless the form is at the Done step.
    pub fn take_agent_form(&mut self) -> Option<agents::Agent> {
        let form = self.agent_form.as_ref()?;
        if form.step != AgentFormStep::Done {
            return None;
        }
        let mut agent = match agents::Agent::new(&form.name, &form.system_prompt, &form.description) {
            Ok(agent) => agent,
            Err(_) => {
                // The name is validated before the form can advance, so this is
                // unreachable in practice. Drop the form anyway instead of
                // leaving it stuck on Done with nothing left to save.
                self.cancel_agent_form();
                return None;
            }
        };
        agent.model = form.model.clone();
        agent.provider = form.provider.clone();
        agent.permissions = form.permissions.clone();
        self.cancel_agent_form();
        Some(agent)
    }

    /// Returns `true` when an agent form, picker, shells panel, or permission
    /// prompt is open. The docked TODO pane is not an overlay: transcript
    /// clicks and the other overlay-gated behaviours must keep working while the
    /// model has a plan.
    pub fn has_overlay(&self) -> bool {
        self.permission.is_some()
            || self.agent_form.is_some()
            || self.picker.is_some()
            || self.shells_panel.is_some()
    }

    /// The open permission prompt, if a tool is waiting for an answer.
    pub fn permission_prompt(&self) -> Option<&PermissionPrompt> {
        self.permission.as_ref()
    }

    /// Opens a permission prompt. It takes over the screen from other overlays
    /// so the answer cannot be typed into something else by accident.
    pub fn show_permission(&mut self, tool: impl Into<String>, summary: impl Into<String>) {
        self.show_permission_with_grant(tool, summary, "");
    }

    /// Opens a permission prompt and says what the session grant would cover.
    pub fn show_permission_with_grant(
        &mut self,
        tool: impl Into<String>,
        summary: impl Into<String>,
        grant: impl Into<String>,
    ) {
        self.picker = None;
        self.shells_panel = None;
        self.agent_form = None;
        self.command_dismissed = true;
        self.mention_dismissed = true;
        self.permission = Some(PermissionPrompt {
            tool: tool.into(),
            summary: summary.into(),
            grant: grant.into(),
        });
    }

    /// Starts the agent creation form on its own screen.
    pub fn start_agent_form(&mut self) {
        self.shells_panel = None;
        self.picker = None;
        self.clear_input();
        self.agent_form = Some(AgentForm::start());
    }

    /// Cancels the agent creation form and drops any text typed into it.
    pub fn cancel_agent_form(&mut self) {
        self.agent_form = None;
        self.clear_input();
    }

    pub fn picker(&self) -> Option<&Picker> {
        self.picker.as_ref()
    }

    pub fn tick_count(&self) -> u64 {
        self.tick
    }

    /// Supplies the slash commands shown by the input autocomplete.
    pub fn set_commands(&mut self, commands: Vec<CommandEntry>) {
        self.commands = commands;
        self.command_selected = 0;
        self.command_dismissed = false;
    }

    /// Supplies the installed skill names offered while typing `/skill:<name>`.
    pub fn set_skills(&mut self, skills: Vec<CommandEntry>) {
        self.skills = skills;
    }

    /// Supplies the agents, files, and directories offered after `@`.
    pub fn set_mentions(&mut self, mentions: Vec<MentionSuggestion>) {
        self.mentions = mentions;
        self.mention_selected = 0;
        self.mention_dismissed = false;
    }

    /// The current `/prefix` query, if the cursor is in the command name.
    fn command_query(&self) -> Option<&str> {
        let rest = self.input.trim_start().strip_prefix('/')?;
        if rest.chars().any(char::is_whitespace) {
            return None;
        }
        Some(rest)
    }

    /// The partial skill name while the user types `/skill:<name>` or
    /// `/skill <name>`, so installed skills can be picked from the palette
    /// instead of typed from memory.
    fn skill_query(&self) -> Option<&str> {
        let rest = self.input.trim_start().strip_prefix("/skill")?;
        let rest = match rest.strip_prefix(':') {
            Some(after) => after,
            None if rest.is_empty() => return None,
            None => rest.strip_prefix(' ')?,
        };
        if rest.chars().any(char::is_whitespace) {
            return None;
        }
        Some(rest)
    }

    /// Filters the command list for the current input. `None` hides the menu
    /// when the input is not a command, no command matches, or Esc dismissed it.
    /// While a `/skill:` argument is being typed, the list switches to the
    /// installed skill names so the user can pick instead of typing them.
    pub fn command_menu(&self) -> Option<CommandMenu<'_>> {
        if self.command_dismissed || self.picker.is_some() || self.shells_panel.is_some() || self.agent_form.is_some() {
            return None;
        }
        if let Some(query) = self.skill_query() {
            return self.skill_menu(query);
        }
        let query = self.command_query()?.to_ascii_lowercase();
        // Rank exact/prefix matches above looser subsequence matches, keeping
        // the catalog order as the tie-breaker so the list is stable.
        let mut scored: Vec<(i32, usize, &CommandEntry)> = self
            .commands
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                let name = entry.name.strip_prefix('/').unwrap_or(&entry.name);
                fuzzy_score(name, &query).map(|score| (score, index, entry))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        let items: Vec<&CommandEntry> = scored
            .into_iter()
            .map(|(_, _, entry)| entry)
            .collect();
        if items.is_empty() {
            return None;
        }
        let selected = self.command_selected.min(items.len() - 1);
        Some(CommandMenu { items, selected })
    }

    /// The `/skill:` picker rows: installed skill names with their descriptions.
    /// A name starting with the typed text ranks first, then substring matches.
    fn skill_menu(&self, query: &str) -> Option<CommandMenu<'_>> {
        let query = query.to_ascii_lowercase();
        let mut scored: Vec<(i32, usize, &CommandEntry)> = self
            .skills
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                fuzzy_score(&entry.name, &query).map(|score| (score, index, entry))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        let items: Vec<&CommandEntry> = scored
            .into_iter()
            .map(|(_, _, entry)| entry)
            .collect();
        if items.is_empty() {
            return None;
        }
        let selected = self.command_selected.min(items.len() - 1);
        Some(CommandMenu { items, selected })
    }

    /// The `@` palette rows for the token the cursor sits in. `None` hides the
    /// menu when the cursor is not in a mention, nothing matches, an overlay is
    /// open, or Esc dismissed it.
    ///
    /// Unlike the command palette this ignores the whole input and looks only at
    /// the cursor's token, so `explain @src/ma` suggests paths while the prose
    /// around it stays untouched.
    pub fn mention_menu(&self) -> Option<MentionMenu<'_>> {
        if self.mention_dismissed
            || self.picker.is_some()
            || self.shells_panel.is_some()
            || self.agent_form.is_some()
        {
            return None;
        }
        // A slash command is never an `@` mention; keep the two palettes from
        // fighting over the input.
        if self.input.trim_start().starts_with('/') {
            return None;
        }
        let query = mentions::mention_at(&self.input, self.cursor)?;
        let items = mentions::suggest(&query, &self.mentions);
        if items.is_empty() {
            return None;
        }
        let selected = self.mention_selected.min(items.len() - 1);
        Some(MentionMenu {
            items,
            selected,
            start: query.start,
            quoted: query.quoted,
        })
    }

    /// Replaces the token under the cursor with the chosen mention, quoting the
    /// target when it contains a space so the tokenizer finds it again.
    ///
    /// Takes the pieces it needs by value so the caller is free to hold a menu
    /// borrow while calling it.
    fn complete_mention(&mut self, target: &str, start: usize, quoted: bool) {
        // The token runs to the cursor; a quoted token also consumed the opening
        // quote, which `start` points at.
        let end = self.cursor;
        let text = if quoted || target.contains(' ') {
            format!("@\"{}\"", target)
        } else {
            format!("@{}", target)
        };
        self.replace_range(start, end, &text);
        // Completing closes the palette (the next Enter sends the message), the
        // same way a completed command name stops matching itself. Editing the
        // input re-arms it, so a directory target can still be extended.
        self.mention_dismissed = true;
        self.mention_selected = 0;
    }

    /// Replaces characters `start..=end` (character indices) with `text` and
    /// puts the cursor after it.
    fn replace_range(&mut self, start: usize, end: usize, text: &str) {
        let start_byte = self.byte_index(start);
        let end_byte = self.byte_index(end);
        self.input.replace_range(start_byte..end_byte, text);
        self.cursor = start + text.chars().count();
        self.input_changed();
    }

    fn complete_command(&mut self, name: &str, arguments: &str) {
        // Commands that accept arguments get a trailing space so the user can
        // type them without adding it manually. Argument-less commands are
        // completed exactly and submitted with the next Enter.
        let text = if arguments.trim().is_empty() {
            name.to_string()
        } else {
            format!("{name} ")
        };
        self.set_input(text);
        // A completed command keeps its own list open (so `/skill ` immediately
        // shows the installed skills), but a completed command name must not
        // keep matching itself: the query is reset instead of dismissing.
        self.command_selected = 0;
        if !self.input.trim_start().starts_with("/skill") {
            self.command_dismissed = true;
        }
    }

    /// Replaces the partial skill name with the selected one, keeping the
    /// `/skill:` form and closing the palette.
    fn complete_skill(&mut self, name: &str) {
        self.set_input(format!("/skill:{}", name));
        self.command_dismissed = true;
    }

    /// Editing the input re-arms the menus and selects the top match again.
    fn input_changed(&mut self) {
        self.command_selected = 0;
        self.command_dismissed = false;
        self.mention_selected = 0;
        self.mention_dismissed = false;
    }

    pub fn set_busy(&mut self, busy: bool) {
        self.busy = busy;
        // A turn starts and ends outside any child, so a route left over from a
        // child that never reported a finish must not swallow the next turn.
        self.route_child = None;
        // A prompt belongs to the turn; a stale one must not outlive it.
        self.permission = None;
        if busy {
            self.answer_started = false;
            self.close_picker();
            self.scroll_to_bottom();
            // A new turn is the user's own work; showing a finished child's
            // transcript would hide the answer they just asked for.
            self.focused_child = None;
        } else {
            // The turn ended: any sub-agent still running never reported a
            // finish, so mark it interrupted.
            for row in &mut self.subagents {
                if matches!(row.status, SubagentStatus::Running) {
                    row.status = SubagentStatus::Interrupted;
                }
            }
        }
    }

    pub fn set_thinking(&mut self, thinking: bool) {
        self.thinking = thinking;
    }

    pub fn set_stream(&mut self, stream: bool) {
        self.stream = stream;
    }

    /// Toggle collapse state of a thinking entry at the given index in the
    /// transcript currently on screen (the focused child's, or the session's).
    pub fn toggle_collapse(&mut self, index: usize) {
        let entry = match self.focused_child.clone() {
            Some(id) => self
                .child_entries
                .get_mut(&id)
                .and_then(|entries| entries.get_mut(index)),
            None => self.entries.get_mut(index),
        };
        if let Some(entry) = entry
            && entry.role == Role::Thinking
        {
            entry.collapsed = !entry.collapsed;
            // The cached lines describe the previous collapse state.
            entry.invalidate_layout();
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// Clears the transcript for a session switch.
    pub fn reset(&mut self, title: impl Into<String>) {
        self.title = title.into();
        self.entries.clear();
        self.scroll = 0;
        self.follow = true;
        self.picker = None;
        self.shells_panel = None;
        // A new session is ambient again, even if the user hid the pane.
        self.todos_pane = TodosPane::Auto;
        self.todos = Todos::default();
        self.agent_form = None;
        self.permission = None;
        self.context_usage = None;
        self.command_selected = 0;
        self.command_dismissed = false;
        self.mention_selected = 0;
        self.mention_dismissed = false;
        // A session switch must not leave a stale sub-agent owner stamping
        // entries from the new session.
        self.current_owner = None;
        // The sub-agent pane is per-session, like the TODOs, and its routed
        // transcripts must not leak into the next session's view.
        self.subagents.clear();
        self.child_entries.clear();
        self.route_child = None;
        self.focused_child = None;
        self.subagent_hits.clear();
        self.subagents_pane = SubagentPane::Auto;
    }

    /// A sub-agent run started. Replaces any row with the same id, otherwise
    /// appends a `Running` row, dropping the oldest when over the cap.
    fn subagents_started(&mut self, row: SubagentRow) {
        // Everything the child writes from here on belongs to its own transcript
        // until `subagents_finished` clears the route.
        self.route_child = Some(row.id.clone());
        if let Some(existing) = self.subagents.iter_mut().find(|r| r.id == row.id) {
            *existing = row;
            existing.status = SubagentStatus::Running;
            return;
        }
        if self.subagents.len() >= MAX_SUBAGENT_ROWS {
            let dropped = self.subagents.remove(0);
            self.child_entries.remove(&dropped.id);
            if self.focused_child.as_deref() == Some(dropped.id.as_str()) {
                self.focused_child = None;
            }
        }
        self.subagents.push(row);
    }

    /// A structured event for one child. Ignored for an unknown id; updates
    /// `steps`/`last` on the matching row.
    fn subagents_event(&mut self, id: &str, event: SubagentEventView) {
        let Some(row) = self.subagents.iter_mut().find(|r| r.id == id) else {
            return;
        };
        match event {
            SubagentEventView::ToolCall { tool, detail } => {
                row.steps = row.steps.saturating_add(1);
                row.last = format!("{tool}: {detail}");
            }
            SubagentEventView::Message { text } => {
                row.last = text;
            }
            SubagentEventView::Warning { text } => {
                row.last = text;
            }
        }
    }

    /// A child run finished. Sets the row's status and steps, and records the
    /// stop reason so it can be drawn as the row's last line.
    fn subagents_finished(&mut self, id: &str, steps: usize, stopped: Option<String>) {
        // The parent's own output resumes from here.
        if self.route_child.as_deref() == Some(id) {
            self.route_child = None;
        }
        if let Some(row) = self.subagents.iter_mut().find(|r| r.id == id) {
            let reason = stopped.clone();
            row.status = SubagentStatus::Finished { stopped };
            row.steps = steps;
            if let Some(reason) = reason {
                row.last = reason;
            }
        }
    }
    /// Toggles tool output. Bumps `revision` so a scrolled reader keeps the
    /// same lines on screen when the transcript grows under them.
    fn toggle_tool_output(&mut self) {
        self.show_tool_output = !self.show_tool_output;
        // No invalidation needed: cached layouts are keyed by this flag, so each
        // entry simply misses once and re-wraps on the next frame.
        self.revision = self.revision.wrapping_add(1);
    }

    /// `Ctrl-B`: runs the input line in the background, so a long build does
    /// not block the chat, or toggles the shells panel when the input is
    /// empty. The panel opens on the shell just started.
    fn background(&mut self) {
        let command = self.input.trim().to_string();
        if command.is_empty() {
            self.toggle_shells_panel();
            return;
        }

        match self.shells.start(&command) {
            Ok(_) => {
                self.clear_input();
                self.picker = None;
                self.shells_panel = Some(ShellPicker {
                    selected: self.shells.shells().len().saturating_sub(1),
                });
            }
            Err(error) => self.push(Role::Warning, error),
        }
    }

    fn toggle_shells_panel(&mut self) {
        if self.shells_panel.is_some() {
            self.shells_panel = None;
            return;
        }
        self.shells.poll();
        self.picker = None;
        self.shells_panel = Some(ShellPicker {
            selected: self.shells.shells().len().saturating_sub(1),
        });
    }

    fn move_shell(&mut self, delta: isize) {
        let count = self.shells.shells().len();
        if count == 0 {
            return;
        }
        if let Some(picker) = self.shells_panel.as_mut() {
            let selected = picker.selected as isize + delta;
            picker.selected = selected.clamp(0, count as isize - 1) as usize;
        }
    }

    fn select_shell(&mut self, index: usize) {
        if let Some(picker) = self.shells_panel.as_mut() {
            picker.selected = index;
        }
    }

    fn handle_shells_key(&mut self, key: KeyEvent) -> Option<Action> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.shells_panel = None,
            KeyCode::Char('b') if control => self.shells_panel = None,
            KeyCode::Char('d') if control => {
                let id = self.shells_panel.as_ref().and_then(|picker| {
                    self.shells
                        .shells()
                        .get(picker.selected)
                        .map(|shell| shell.id())
                });
                if let Some(id) = id {
                    self.shells.kill(id);
                }
            }
            KeyCode::Up | KeyCode::Char('k') => self.move_shell(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_shell(1),
            KeyCode::PageUp => self.move_shell(-10),
            KeyCode::PageDown => self.move_shell(10),
            KeyCode::Home => self.select_shell(0),
            KeyCode::End => self.select_shell(self.shells.shells().len().saturating_sub(1)),
            _ => {}
        }
        None
    }

    /// Handles key events while the agent creation form is open.
    fn handle_agent_form_key(&mut self, key: KeyEvent) -> Option<Action> {
        let step = self.agent_form.as_ref()?.step;
        match step {
            AgentFormStep::Name
            | AgentFormStep::Description
            | AgentFormStep::Model
            | AgentFormStep::Provider
            | AgentFormStep::Generate => {
                let cancelled = self.handle_form_text_key(key);
                if cancelled {
                    self.cancel_agent_form();
                }
                None
            }
            AgentFormStep::Review => match key.code {
                KeyCode::Esc => {
                    self.cancel_agent_form();
                    None
                }
                KeyCode::Enter => {
                    let form = self.agent_form.as_mut()?;
                    form.step = AgentFormStep::Permissions;
                    form.permission_selected = 0;
                    None
                }
                KeyCode::Left | KeyCode::Char('h') => {
                    // Back-navigation: return to Generate step so the prompt
                    // can be re-edited. Seed the buffer with the current prompt
                    // so it is edited rather than silently blanked.
                    let prompt = self.agent_form.as_ref()?.system_prompt.clone();
                    let form = self.agent_form.as_mut()?;
                    form.step = AgentFormStep::Generate;
                    self.set_input(prompt);
                    None
                }
                _ => None,
            },
            AgentFormStep::Permissions => match key.code {
                KeyCode::Esc => {
                    self.cancel_agent_form();
                    None
                }
                KeyCode::Enter => {
                    let form = self.agent_form.as_mut()?;
                    form.step = AgentFormStep::Done;
                    None
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    let form = self.agent_form.as_mut()?;
                    form.permission_selected = form.permission_selected.saturating_sub(1);
                    None
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    let form = self.agent_form.as_mut()?;
                    let len = form.permissions.len();
                    form.permission_selected = (form.permission_selected + 1).min(len.saturating_sub(1));
                    None
                }
                KeyCode::Char(' ') => {
                    let form = self.agent_form.as_mut()?;
                    if let Some(rule) = form.permissions.get_mut(form.permission_selected) {
                        rule.decision = if rule.is_allow() {
                            Decision::Deny
                        } else {
                            Decision::Allow
                        };
                    }
                    None
                }
                KeyCode::Char('a') | KeyCode::Char('A') => {
                    let form = self.agent_form.as_mut()?;
                    form.allow_all = !form.allow_all;
                    if form.allow_all {
                        // When "allow all" is selected, clear individual rules.
                        form.permissions.clear();
                    } else {
                        // Restore defaults when leaving allow-all.
                        form.permissions = default_permissions();
                    }
                    None
                }
                KeyCode::Left | KeyCode::Char('h') => {
                    // Back-navigation: return to Review.
                    let form = self.agent_form.as_mut()?;
                    form.step = AgentFormStep::Review;
                    None
                }
                _ => None,
            },
            AgentFormStep::Done => match key.code {
                KeyCode::Enter | KeyCode::Esc | KeyCode::Char(_) => {
                    // Signal the caller to save the agent. The caller saves
                    // the agent and clears the form; the Done screen stays
                    // visible until the user presses a key.
                    Some(Action::AgentFormDone)
                }
                _ => None,
            },
        }
    }

    /// Handles text-entry keys (name, description, model, provider, system prompt).
    /// Returns `true` when the form was cancelled (Esc).
    fn handle_form_text_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Esc => return true,
            KeyCode::Enter => {
                // Shift+Enter (or Alt+Enter, which works in terminals without
                // the kitty keyboard protocol) inserts a newline instead of
                // advancing the step, for the multi-line form fields.
                if key
                    .modifiers
                    .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT)
                {
                    let multiline = matches!(
                        self.agent_form.as_ref().map(|form| form.step),
                        Some(AgentFormStep::Description | AgentFormStep::Generate)
                    );
                    if multiline {
                        self.insert_char('\n');
                    }
                    return false;
                }
                let text = self.input.trim().to_string();
                let step = match self.agent_form.as_ref() {
                    Some(form) => form.step,
                    None => return false,
                };
                match step {
                    AgentFormStep::Name => {
                        if text.is_empty() {
                            let form = self.agent_form.as_mut().unwrap();
                            form.error = Some("This field must not be empty.".to_string());
                            return false;
                        }
                        if agents::validate_name(&text).is_err() {
                            let form = self.agent_form.as_mut().unwrap();
                            form.error = Some(
                                "Invalid name. Use ASCII letters, digits, '-', '_' (max 64)."
                                    .to_string(),
                            );
                            return false;
                        }
                        let form = self.agent_form.as_mut().unwrap();
                        form.name = text.clone();
                        form.step = AgentFormStep::Description;
                        form.error = None;
                        self.clear_input();
                    }
                    AgentFormStep::Description => {
                        // Description may be empty (unlike name/system prompt).
                        let form = self.agent_form.as_mut().unwrap();
                        form.description = text.clone();
                        form.step = AgentFormStep::Model;
                        form.error = None;
                        self.clear_input();
                    }
                    AgentFormStep::Model => {
                        let form = self.agent_form.as_mut().unwrap();
                        form.model = if text.is_empty() { None } else { Some(text.clone()) };
                        form.step = AgentFormStep::Provider;
                        form.error = None;
                        self.clear_input();
                    }
                    AgentFormStep::Provider => {
                        let form = self.agent_form.as_mut().unwrap();
                        form.provider = if text.is_empty() { None } else { Some(text.clone()) };
                        form.step = AgentFormStep::Generate;
                        form.generating = true;
                        form.error = None;
                        self.clear_input();
                    }
                    AgentFormStep::Generate => {
                        if text.is_empty() {
                            let form = self.agent_form.as_mut().unwrap();
                            form.error = Some("This field must not be empty.".to_string());
                            return false;
                        }
                        let form = self.agent_form.as_mut().unwrap();
                        form.system_prompt = text.clone();
                        form.step = AgentFormStep::Review;
                        form.error = None;
                        self.clear_input();
                    }
                    _ => {}
                }
                false
            }
            KeyCode::Backspace => {
                self.backspace();
                false
            }
            KeyCode::Delete => {
                self.delete();
                false
            }
            KeyCode::Left => {
                self.move_left();
                false
            }
            KeyCode::Right => {
                self.move_right();
                false
            }
            KeyCode::Home => {
                self.move_home();
                false
            }
            KeyCode::End => {
                self.move_end();
                false
            }
            KeyCode::Char(ch)
                if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.insert_char(ch);
                false
            }
            _ => false,
        }
    }

    pub fn open_sessions(&mut self, items: Vec<SessionChoice>) {
        self.shells_panel = None;
        self.picker = Some(Picker {
            kind: PickerKind::Sessions,
            items,
            selected: 0,
        });
    }

    /// Opens the rewind list with the newest turn selected, since that is the
    /// usual target.
    pub fn open_rewind(&mut self, items: Vec<SessionChoice>) {
        self.shells_panel = None;
        let selected = items.len().saturating_sub(1);
        self.picker = Some(Picker {
            kind: PickerKind::Rewind,
            items,
            selected,
        });
    }

    pub fn close_picker(&mut self) {
        self.picker = None;
    }

    pub fn tick(&mut self) {
        self.tick = self.tick.wrapping_add(1);
        // Reaps finished background shells without needing a chat update.
        self.shells.poll();
    }

    pub fn push(&mut self, role: Role, text: impl Into<String>) {
        self.push_entry(Entry::new(role, text));
    }

    fn push_entry(&mut self, mut entry: Entry) {
        // A running child's output belongs to its own transcript, never to the
        // parent's; the parent already has the `subagent` tool call and result.
        let routed = self.route_child.is_some();
        entry.owner = if routed { None } else { self.current_owner.clone() };
        {
            let entries = self.target_entries();
            entries.push(entry);
            if entries.len() > MAX_ENTRIES {
                let overflow = entries.len() - MAX_ENTRIES;
                entries.drain(..overflow);
            }
        }
        self.revision = self.revision.wrapping_add(1);
        if self.follow {
            self.scroll = 0;
        }
    }

    /// The buffer new entries go to: the running child's transcript, or the
    /// session's own when no delegation is in flight.
    fn target_entries(&mut self) -> &mut Vec<Entry> {
        match self.route_child.clone() {
            Some(id) => self.child_entries.entry(id).or_default(),
            None => &mut self.entries,
        }
    }

    fn append_stream(&mut self, role: Role, text: &str) {
        let appended = {
            let last = self.target_entries().last_mut();
            if let Some(last) = last
                && last.role == role
                && last.streaming
            {
                last.append(text);
                // The entry's text changed, so its wrapped lines are stale.
                last.invalidate_layout();
                true
            } else {
                false
            }
        };
        if appended {
            self.revision = self.revision.wrapping_add(1);
            if self.follow {
                self.scroll = 0;
            }
            return;
        }
        let mut entry = Entry::new(role, text);
        entry.streaming = true;
        self.push_entry(entry);
    }

    fn end_stream(&mut self, role: Role) {
        if let Some(last) = self.target_entries().last_mut()
            && last.role == role
        {
            last.streaming = false;
        }
    }

    /// The agent name of the child currently producing output, if any.
    fn routed_agent(&self) -> Option<&str> {
        let id = self.route_child.as_deref()?;
        self.subagents
            .iter()
            .find(|row| row.id == id)
            .map(|row| row.agent.as_str())
    }

    /// Removes the `subagent:<agent>:` prefix the delegation observer puts on a
    /// child's tool names, so its transcript reads like an ordinary session.
    fn routed_tool_name(&self, name: &str) -> String {
        let Some(agent) = self.routed_agent() else {
            return name.to_string();
        };
        let prefix = if agent.trim().is_empty() {
            "subagent:".to_string()
        } else {
            format!("subagent:{agent}:")
        };
        name.strip_prefix(&prefix).unwrap_or(name).to_string()
    }

    /// Removes the `[subagent:<agent>] ` label from a non-streamed child
    /// message. Streaming deltas never carry it; this is the fallback path.
    fn routed_text(&self, text: &str) -> String {
        let Some(agent) = self.routed_agent() else {
            return text.to_string();
        };
        let prefix = if agent.trim().is_empty() {
            "[subagent] ".to_string()
        } else {
            format!("[subagent:{agent}] ")
        };
        text.strip_prefix(&prefix).unwrap_or(text).to_string()
    }

    pub fn apply(&mut self, update: Update) {
        match update {
            Update::User(text) => self.push(Role::User, text),
            Update::Assistant(text) => {
                self.answer_started = true;
                let text = self.routed_text(&text);
                self.push(Role::Assistant, text);
            }
            Update::AssistantDelta(text) => {
                self.answer_started = true;
                self.append_stream(Role::Assistant, &text);
            }
            Update::AssistantEnd => self.end_stream(Role::Assistant),
            Update::Thinking(text) => {
                let text = self.routed_text(&text);
                self.push(Role::Thinking, text);
            }
            Update::ThinkingDelta(text) => self.append_stream(Role::Thinking, &text),
            Update::ThinkingEnd => self.end_stream(Role::Thinking),
            Update::ToolCall { name, arguments } => {
                // The display view is built here, once, so no frame ever parses
                // this tool's argument JSON again. The raw arguments are only
                // kept (inside the view) when a preview needs them.
                let name = self.routed_tool_name(&name);
                let view = tool_view(&name, &arguments);
                let text = match &view {
                    ToolView::Typed(_) if !arguments.trim().is_empty() => {
                        tool_call_summary(&name, &arguments)
                    }
                    _ if arguments.trim().is_empty() => format!("{}()", name),
                    _ => tool_call_summary(&name, &arguments),
                };
                let entry = Entry::new(Role::ToolCall, text).with_tool(name, view);
                self.push_entry(entry);
            }
            Update::Tool {
                name,
                text,
                is_error,
            } => {
                let name = self.routed_tool_name(&name);
                let text = if text.is_empty() {
                    name.clone()
                } else {
                    text
                };
                let role = if is_error { Role::Error } else { Role::Tool };
                let entry =
                    Entry::new(role, text).with_tool(name.clone(), ToolView::Result { name });
                self.push_entry(entry);
            }
            Update::Error(text) => {
                let text = self.routed_text(&text);
                self.push(Role::Error, text);
            }
            Update::Warning(text) => {
                let text = self.routed_text(&text);
                self.push(Role::Warning, text);
            }
            Update::Info(text) => {
                let text = self.routed_text(&text);
                self.push(Role::Info, text);
            }
            Update::Attribution(text) => {
                self.current_owner = Some(text);
                self.revision = self.revision.wrapping_add(1);
            }
            Update::AttributionEnd => {
                self.current_owner = None;
                // End any open stream so the next delta starts a fresh entry
                // (unstamped, or stamped by a later attribution) instead of
                // extending the block that just closed.
                self.end_stream(Role::Assistant);
                self.end_stream(Role::Thinking);
            }
            Update::ContextUsage(usage) => self.context_usage = Some(usage),
            Update::Sessions(items) => self.open_sessions(items),
            Update::Rewind(items) => self.open_rewind(items),
            Update::CloseSessions => self.close_picker(),
            Update::Busy(busy) => self.set_busy(busy),
            Update::Todos(todos) => self.set_todos(todos),
            Update::Permission {
                tool,
                summary,
                grant,
            } => self.show_permission_with_grant(tool, summary, grant),
            Update::Steered { text } => {
                self.push(Role::User, format!("(steering)\n{}", text));
            }
            Update::SubagentStarted(row) => {
                self.subagents_started(row);
            }
            Update::SubagentEvent { id, event } => {
                self.subagents_event(&id, event);
            }
            Update::SubagentFinished { id, steps, stopped } => {
                self.subagents_finished(&id, steps, stopped);
            }
        }
    }

    /// Replaces the input buffer. Mainly useful for seeding and tests.
    pub fn set_input(&mut self, text: impl Into<String>) {
        self.input = text.into();
        self.cursor = self.input.chars().count();
        self.input_changed();
    }

    pub fn clear_input(&mut self) {
        self.input.clear();
        self.cursor = 0;
        self.input_changed();
    }

    pub fn insert_char(&mut self, ch: char) {
        let index = self.byte_index(self.cursor);
        self.input.insert(index, ch);
        self.cursor += 1;
        self.input_changed();
    }

    pub fn insert_str(&mut self, text: &str) {
        let index = self.byte_index(self.cursor);
        self.input.insert_str(index, text);
        self.cursor += text.chars().count();
        self.input_changed();
    }

    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let start = self.byte_index(self.cursor - 1);
        let end = self.byte_index(self.cursor);
        self.input.replace_range(start..end, "");
        self.cursor -= 1;
        self.input_changed();
    }

    pub fn delete(&mut self) {
        if self.cursor >= self.input.chars().count() {
            return;
        }
        let start = self.byte_index(self.cursor);
        let end = self.byte_index(self.cursor + 1);
        self.input.replace_range(start..end, "");
        self.input_changed();
    }

    pub fn move_left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn move_right(&mut self) {
        let len = self.input.chars().count();
        if self.cursor < len {
            self.cursor += 1;
        }
    }

    pub fn move_home(&mut self) {
        self.cursor = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor = self.input.chars().count();
    }

    pub fn delete_word(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let chars: Vec<char> = self.input.chars().collect();
        let mut start = self.cursor;
        while start > 0 && chars[start - 1].is_whitespace() {
            start -= 1;
        }
        while start > 0 && !chars[start - 1].is_whitespace() {
            start -= 1;
        }
        let start_byte = self.byte_index(start);
        let end_byte = self.byte_index(self.cursor);
        self.input.replace_range(start_byte..end_byte, "");
        self.cursor = start;
        self.input_changed();
    }

    /// Scrolls the transcript view up by `lines`, away from the bottom.
    pub fn scroll_up(&mut self, lines: usize) {
        self.scroll = self.scroll.saturating_add(lines);
        self.follow = self.scroll == 0;
    }

    /// Scrolls back down toward the bottom.
    pub fn scroll_down(&mut self, lines: usize) {
        self.scroll = self.scroll.saturating_sub(lines);
        self.follow = self.scroll == 0;
    }

    pub fn scroll_to_bottom(&mut self) {
        self.scroll = 0;
        self.follow = true;
    }

    /// Requests the very top; `render` clamps this to the real transcript size.
    pub fn scroll_to_top(&mut self) {
        self.scroll = usize::MAX / 2;
        self.follow = false;
    }

    /// Stores the scroll offset after the renderer clamps it to the transcript,
    /// so a following `Down` from the top moves one line instead of staying put.
    pub(crate) fn set_rendered_scroll(&mut self, scroll: usize) {
        self.scroll = scroll;
        self.follow = scroll == 0;
    }

    /// Records what the renderer saw so it can detect transcript growth without
    /// confusing it with a terminal resize.
    pub(crate) fn set_render_state(&mut self, revision: u64, max_scroll: usize) {
        self.last_revision = revision;
        self.last_max_scroll = max_scroll;
    }

    fn handle_picker_key(&mut self, key: KeyEvent) -> Option<Action> {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.close_picker(),
            KeyCode::Up | KeyCode::Char('k') => {
                if let Some(picker) = self.picker.as_mut() {
                    picker.move_by(-1);
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if let Some(picker) = self.picker.as_mut() {
                    picker.move_by(1);
                }
            }
            KeyCode::PageUp => {
                if let Some(picker) = self.picker.as_mut() {
                    picker.move_by(-10);
                }
            }
            KeyCode::PageDown => {
                if let Some(picker) = self.picker.as_mut() {
                    picker.move_by(10);
                }
            }
            KeyCode::Home => {
                if let Some(picker) = self.picker.as_mut() {
                    picker.selected = 0;
                }
            }
            KeyCode::End => {
                if let Some(picker) = self.picker.as_mut() {
                    picker.selected = picker.items.len().saturating_sub(1);
                }
            }
            KeyCode::Enter => {
                let picker = self.picker.as_ref()?;
                let choice = picker.selected()?;
                match picker.kind {
                    PickerKind::Sessions => return Some(Action::PickSession(choice.id.clone())),
                    PickerKind::Rewind => {
                        if let Ok(seq) = choice.id.parse() {
                            return Some(Action::PickRewind(seq));
                        }
                    }
                }
            }
            _ => {}
        }
        None
    }

    /// Whether `event` can change what is on screen.
    ///
    /// Needed because the event loops repaint on any event: pointer *motion*
    /// (`?1003h` tracking) and key releases produce events the UI ignores, so
    /// treating them as changes repaints the whole transcript for nothing.
    pub fn event_changes_screen(&self, event: &Event) -> bool {
        match event {
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::Moved => false,
                // Scrolling and clicks are only meaningful under capture.
                _ => self.mouse_capture,
            },
            Event::Key(key) => key.kind != KeyEventKind::Release,
            // Resize, paste, and focus changes all affect the layout or input.
            _ => true,
        }
    }

    pub fn handle_event(&mut self, event: Event) -> Option<Action> {
        match event {
            Event::Key(key) => self.handle_key(key),
            Event::Mouse(mouse) => self.handle_mouse(mouse),
            Event::Paste(text) => {
                // The input supports multiple lines, so keep line breaks and
                // only normalize Windows/Mac line endings.
                let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
                self.insert_str(&normalized);
                None
            }
            _ => None,
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent) -> Option<Action> {
        // With capture released, the terminal owns drag-select/copy and should
        // not receive TUI scroll or click actions from stale queued events.
        if !self.mouse_capture {
            return None;
        }
        match mouse.kind {
            MouseEventKind::ScrollUp => {
                self.scroll_up(3);
                return None;
            }
            MouseEventKind::ScrollDown => {
                self.scroll_down(3);
                return None;
            }
            MouseEventKind::Down(MouseButton::Left) => {}
            _ => return None,
        }

        // Don't toggle entries behind a picker, the shells panel, the agent
        // form, or either autocomplete palette.
        if self.has_overlay() || self.command_menu().is_some() || self.mention_menu().is_some() {
            return None;
        }

        // A click on the docked sub-agent pane focuses that child's transcript
        // (or returns to the session's when the same row is clicked again).
        let row = mouse.row as usize;
        let column = mouse.column as usize;
        if let Some(id) = self.subagent_hit_at(row, column) {
            let id = id.to_string();
            self.toggle_focus(&id);
            return None;
        }

        // Row 0 is the title; transcript rows start at 1. `row_to_entry` holds
        // only the rows currently visible, so this also works when scrolled.
        if row > 0 && row - 1 < self.row_to_entry.len() {
            let entry_index = self.row_to_entry[row - 1];
            if self
                .entries
                .get(entry_index)
                .is_some_and(|entry| entry.role == Role::Thinking)
            {
                return Some(Action::ToggleCollapse(entry_index));
            }
        }
        None
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Option<Action> {
        if key.kind == KeyEventKind::Release {
            return None;
        }

        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if (key.code == KeyCode::Char('c') && control) || key.code == KeyCode::Char('\u{3}') {
            return Some(Action::Quit);
        }
        // Available even under a picker or form: releasing the mouse is a
        // terminal-level operation, not an edit to the current screen.
        if key.code == KeyCode::Char('g') && control {
            self.mouse_capture = !self.mouse_capture;
            return Some(Action::ToggleMouseCapture);
        }
        if self.permission.is_some() {
            let answer = match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => Approval::Once,
                KeyCode::Char('a') | KeyCode::Char('A') => Approval::Session,
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => Approval::Deny,
                _ => return None,
            };
            self.permission = None;
            return Some(Action::Permission(answer));
        }
        if self.picker.is_some() {
            return self.handle_picker_key(key);
        }
        if self.shells_panel.is_some() {
            return self.handle_shells_key(key);
        }
        if self.agent_form.is_some() {
            return self.handle_agent_form_key(key);
        }

        // Copy what the mention menu needs before mutating the app, since the menu
        // borrows the entry list. The `@` palette is independent of the command
        // menu: the cursor's token decides whether it is open, so typing prose
        // around a mention does not disturb it. Up/Down/Tab/Enter/Esc are only
        // consumed while it is open.
        let mentions_menu = self.mention_menu().map(|menu| {
            (
                menu.items.len(),
                menu.selected,
                menu.start,
                menu.quoted,
                menu.items
                    .get(menu.selected)
                    .map(|entry| entry.target.clone()),
            )
        });
        if let Some((count, selected, start, quoted, chosen)) = mentions_menu {
            match key.code {
                KeyCode::Up => {
                    self.mention_selected = selected.saturating_sub(1);
                    return None;
                }
                KeyCode::Down => {
                    self.mention_selected = (selected + 1).min(count - 1);
                    return None;
                }
                KeyCode::Tab => {
                    if let Some(target) = chosen {
                        self.complete_mention(&target, start, quoted);
                    }
                    return None;
                }
                KeyCode::Esc => {
                    self.mention_dismissed = true;
                    return None;
                }
                // Enter picks the highlighted mention instead of sending a
                // half-typed `@src/ma` to the model. A second Enter, with the
                // palette closed, submits the finished message.
                KeyCode::Enter => {
                    if key
                        .modifiers
                        .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT)
                    {
                        // Shift/Alt+Enter still inserts a newline.
                    } else {
                        if let Some(target) = chosen {
                            self.complete_mention(&target, start, quoted);
                        }
                        return None;
                    }
                }
                _ => {}
            }
        }

        // Copy what the menu needs before mutating the app, since the menu
        // borrows the command list.
        let menu = self.command_menu().map(|menu| {
            (
                menu.items.len(),
                menu.selected,
                menu.items
                    .get(menu.selected)
                    .map(|entry| (entry.name.clone(), entry.arguments.clone())),
            )
        });
        if let Some((count, selected, chosen)) = menu {
            match key.code {
                KeyCode::Up => {
                    self.command_selected = selected.saturating_sub(1);
                    return None;
                }
                KeyCode::Down => {
                    self.command_selected = (selected + 1).min(count - 1);
                    return None;
                }
                KeyCode::Tab => {
                    if let Some((name, arguments)) = chosen {
                        if self.skill_query().is_some() {
                            self.complete_skill(&name);
                        } else {
                            self.complete_command(&name, &arguments);
                        }
                    }
                    return None;
                }
                KeyCode::Esc => {
                    self.command_dismissed = true;
                    return None;
                }
                KeyCode::Enter => {
                    // Enter runs the highlighted command directly. A command
                    // whose hint requires an argument (such as /skill <name>)
                    // is only completed with a trailing space when the user has
                    // not started typing that argument (for example
                    // `/skill:find-...`), so a partial skill name is not
                    // silently replaced by the bare command.
                    if let Some((name, arguments)) = chosen {
                        if self.skill_query().is_some() {
                            self.complete_skill(&name);
                            return None;
                        }
                        let typed = self.input.trim().to_string();
                        // Anything past the command name (such as
                        // `/skill:find-…`) is an argument the user is typing;
                        // Enter submits it instead of replacing it.
                        let argument_started = typed.len() > name.len();
                        if requires_argument(&arguments) && !argument_started {
                            self.complete_command(&name, &arguments);
                            return None;
                        }
                        // A running turn blocks submission, just like the
                        // normal input path.
                        if self.busy {
                            return None;
                        }
                        self.clear_input();
                        let submit = if argument_started { typed } else { name };
                        return Some(Action::Submit(submit));
                    }
                    return None;
                }
                _ => {}
            }
        }

        match key.code {
            // With a child's transcript on screen, Esc goes back to the session
            // first; a second Esc reaches the turn. The sub-agent panel is a
            // navigator, so this is the equivalent of closing it.
            KeyCode::Esc if self.focused_child.is_some() => self.focus_main(),
            // Esc must reach the turn: the docked pane is ambient, not a modal,
            // so it must never swallow the interrupt key.
            KeyCode::Esc if self.busy => return Some(Action::Interrupt),
            KeyCode::Char('t') if control => return Some(Action::ToggleThinking),
            KeyCode::Char('b') if control => self.background(),
            KeyCode::Char('s') if control => {
                if !self.busy {
                    return Some(Action::OpenSessions);
                }
            }
            KeyCode::Char('o') if control => self.toggle_tool_output(),
            // Ctrl-K is kept because the existing muscle memory and docs use
            // it, but Ctrl-K is readline's kill-line in many terminals; F4 and
            // Ctrl-` are the unambiguous alternatives.
            KeyCode::Char('k') if control => self.toggle_todos_pane(),
            KeyCode::F(4) => self.toggle_todos_pane(),
            KeyCode::Char('`') if control => self.toggle_todos_pane(),
            KeyCode::Char('n') if control => self.toggle_subagents_pane(),
            KeyCode::Char('a') if control => self.move_home(),
            KeyCode::Char('e') if control => self.move_end(),
            KeyCode::Char('u') if control => self.clear_input(),
            KeyCode::Char('w') if control => self.delete_word(),
            KeyCode::Enter => {
                if key
                    .modifiers
                    .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT)
                {
                    // Shift+Enter inserts a newline for multi-line messages.
                    // Alt+Enter is the fallback for terminals that do not
                    // report modified Enter keys. This stays editable while a
                    // turn is busy, matching the other editing keys.
                    self.insert_char('\n');
                    return None;
                }
                if self.busy {
                    // A turn is already running: hand the text to it instead of
                    // ignoring Enter, so the user can redirect the model without
                    // waiting for it to finish.
                    let text = self.input.trim().to_string();
                    if text.is_empty() {
                        return None;
                    }
                    self.clear_input();
                    return Some(Action::Steer(text));
                }
                let text = self.input.trim().to_string();
                if text.is_empty() {
                    return None;
                }
                self.clear_input();
                return Some(Action::Submit(text));
            }
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete => self.delete(),
            KeyCode::Left => self.move_left(),
            KeyCode::Right => self.move_right(),
            KeyCode::Home if control => self.scroll_to_top(),
            KeyCode::End if control => self.scroll_to_bottom(),
            KeyCode::Home => self.move_home(),
            KeyCode::End => self.move_end(),
            KeyCode::Up if key.modifiers.contains(KeyModifiers::SHIFT) => self.scroll_up(5),
            KeyCode::Down if key.modifiers.contains(KeyModifiers::SHIFT) => self.scroll_down(5),
            KeyCode::Up => self.scroll_up(1),
            KeyCode::Down => self.scroll_down(1),
            KeyCode::PageUp => self.scroll_up(10),
            KeyCode::PageDown => self.scroll_down(10),
            KeyCode::Tab => self.insert_str("    "),
            KeyCode::Char(ch)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.insert_char(ch);
            }
            _ => {}
        }
        None
    }

    fn byte_index(&self, char_index: usize) -> usize {
        self.input
            .char_indices()
            .nth(char_index)
            .map(|(index, _)| index)
            .unwrap_or(self.input.len())
    }
}

/// Whether a command hint describes a required argument (as opposed to the
/// optional `[on|off]` or `[<name>|add]` forms).
fn requires_argument(arguments: &str) -> bool {
    arguments.trim_start().starts_with('<')
}

/// Scores a case-insensitive subsequence match, or `None` when the needle does
/// not fit. Exact and prefix matches dominate; consecutive characters and an
/// early first match improve the rest.
fn fuzzy_score(haystack: &str, needle: &str) -> Option<i32> {
    if needle.is_empty() {
        return Some(0);
    }
    let hay: Vec<char> = haystack.to_ascii_lowercase().chars().collect();
    let needle: Vec<char> = needle.to_ascii_lowercase().chars().collect();
    let mut positions = Vec::with_capacity(needle.len());
    let mut from = 0;
    for ch in &needle {
        let pos = from + hay.get(from..)?.iter().position(|c| c == ch)?;
        positions.push(pos);
        from = pos + 1;
    }

    let mut score = 0;
    let mut previous = None;
    for (index, pos) in positions.iter().enumerate() {
        score += if *pos == index { 8 } else { 2 };
        if let Some(previous) = previous {
            if *pos == previous + 1 {
                score += 6;
            } else {
                score -= (*pos - previous - 1) as i32;
            }
        }
        previous = Some(*pos);
    }
    if hay.starts_with(&needle) {
        score += 40;
    }
    if hay == needle {
        score += 100;
    }
    score -= positions.first().copied().unwrap_or(0) as i32;
    Some(score)
}

/// Default permission rules offered during agent creation. The user toggles
/// each rule between allow and deny; rules left at their default are saved as
/// presented. An empty list means deny-by-default.
fn default_permissions() -> Vec<Rule> {
    vec![
        Rule::allow_read("src/**"),
        Rule::allow_read("*.md"),
        Rule::allow_read("*.toml"),
        Rule::allow_write("src/**"),
        Rule::allow_command("cargo test"),
        Rule::allow_command("cargo build"),
        Rule::allow_read("todo:todos"),
        Rule::allow_write("todo:todos"),
    ]
}
