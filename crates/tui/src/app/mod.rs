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

mod access;
mod input;
mod keys;
mod panels;
mod stream;
mod types;
mod util;

pub use types::*;
use util::*;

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
    /// The model's decision list, pushed by the binary after every change.
    decisions: Decisions,
    /// The interactive agent creation form, when `/agents add` is active.
    agent_form: Option<AgentForm>,
    /// A model tool call waiting on an `ask` permission rule.
    permission: Option<PermissionPrompt>,
    /// The decision the turn is blocked on, while `decision_ask` waits.
    decision_prompt: Option<DecisionPrompt>,
    /// Cursor into the modal's numbered options; reset to 0 when a prompt opens.
    decision_cursor: usize,
    /// Ticked option indices for a `multiple_ask` prompt, kept sorted so the
    /// answer reads in option order however the user clicked.
    decision_ticks: std::collections::BTreeSet<usize>,
    tick: u64,
    picker: Option<Picker>,
    /// Commands available to the input autocomplete, set by the binary.
    commands: Vec<CommandEntry>,
    /// Verbs each command accepts (`/mcp` → `search`, `inspect`, …), so the
    /// palette can complete past the command name. Keyed by the command name.
    subcommands: Vec<(String, Vec<CommandEntry>)>,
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
    /// Collapse/scroll state of the docked TODO section.
    todos_section: PanelSectionState,
    /// Collapse/scroll state of the docked sub-agent section.
    subagents_section: PanelSectionState,
    /// Collapse/scroll state of the docked decisions section.
    decisions_section: PanelSectionState,
    /// Row geometry of the docked column, recorded by the renderer each frame.
    panel_layout: PanelLayout,
    /// Maps each visible transcript row (0 = the first row under the title) to
    /// the entry it came from, so mouse clicks can toggle collapse on thinking
    /// entries. Populated by the renderer after the scroll offset is applied.
    pub(crate) row_to_entry: Vec<usize>,
    /// Text of the last [`Update::InfoBlock`] pushed, so the next block from the
    /// same source can replace it instead of stacking another copy.
    last_info_block: Option<String>,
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
            agent_form: None,
            permission: None,
            decision_prompt: None,
            decision_cursor: 0,
            decision_ticks: std::collections::BTreeSet::new(),
            tick: 0,
            picker: None,
            commands: Vec::new(),
            subcommands: Vec::new(),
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
            todos_section: PanelSectionState::default(),
            subagents_section: PanelSectionState::default(),
            decisions_section: PanelSectionState::default(),
            panel_layout: PanelLayout::default(),
            todos: Todos::default(),
            decisions: Decisions::default(),
            last_info_block: None,
        }
    }

}
