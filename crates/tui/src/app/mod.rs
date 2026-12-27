//! Transcript and input state for the TUI.
//!
//! The app is intentionally independent of async code: callers feed it key
//! events and [`Update`]s, then draw it. That keeps most behavior unit-testable
//! without a terminal.

use std::collections::HashMap;

use crate::markdown::{self, Block};
use crate::render::RenderedLine;
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use permissions::{Approval, Decision, Rule};
use shells::{Shells, State};

mod access;
mod agent_form_state;
mod input;
mod keys;
mod panels;
mod selection;
mod stream;
mod transcript_view;
mod types;
mod util;

pub use agent_form_state::{AgentForm, AgentFormStep};
pub(crate) use selection::highlight_line;
use transcript_view::TranscriptView;
pub use types::*;
use util::*;

pub struct App {
    title: String,
    entries: Vec<Entry>,
    input: String,
    /// Cursor position as a character index, not a byte offset.
    cursor: usize,
    /// How the transcript view is placed: which lines it shows, and whether new
    /// output should keep dragging it down.
    pub(crate) view: TranscriptView,
    busy: bool,
    pending_new: bool,
    /// Whether the current turn has started writing its answer.
    answer_started: bool,
    thinking: bool,
    /// Selected effort label, including endpoint mapping when it differs.
    effort_status: Option<String>,
    stream: bool,
    /// User's thinking-section preference for the current turn. New reasoning
    /// blocks created after a steer should preserve the choice made on an earlier
    /// streamed block instead of unexpectedly reopening.
    collapse_thinking: bool,
    /// Whether the TUI listens for mouse events.
    mouse_capture: bool,
    /// Last drawn transcript, used for hit testing and frozen during a drag.
    pub(crate) transcript_snapshot: selection::TranscriptSnapshot,
    pub(crate) transcript_drag: Option<selection::TranscriptDrag>,
    /// The entry index of each snapshot row, kept so a drag can preserve click
    /// accounting while the screen is frozen.
    pub(crate) snapshot_row_to_entry: Vec<usize>,
    /// `None` until the first usage update; the status line then omits the gauge.
    context_usage: Option<ContextUsage>,
    /// Whether successful tool output is drawn under its request row.
    show_tool_output: bool,
    /// User background shells; model-managed jobs live alongside them below.
    shells: Shells,
    /// Model-managed background jobs refreshed from tools.
    managed_jobs: Vec<ManagedJobRow>,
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
    /// A `request_admin` call waiting on the user.
    admin: Option<AdminPrompt>,
    /// The decision the turn is blocked on, while `decision_ask` waits.
    decision_prompt: Option<DecisionPrompt>,
    /// Cursor into the modal's numbered options; reset to 0 when a prompt opens.
    decision_cursor: usize,
    /// Ticked option indices for a `multiple_ask` prompt, kept sorted.
    decision_ticks: std::collections::BTreeSet<usize>,
    tick: u64,
    picker: Option<Picker>,
    /// The composer is collecting a model id for `/provider`.
    provider_model_input: bool,
    /// Commands available to the input autocomplete, set by the binary.
    commands: Vec<CommandEntry>,
    /// Verbs each command accepts, so the palette can complete past the name.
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
    /// Entries created while this is `Some` are stamped with the child.
    current_owner: Option<String>,
    /// Delegated sub-agents, newest last, capped by [`MAX_SUBAGENT_ROWS`].
    subagents: Vec<SubagentRow>,
    /// A running child's output, kept out of the main transcript.
    child_entries: HashMap<String, Vec<Entry>>,
    /// The child whose output is being recorded, if any.
    route_child: Option<String>,
    /// The child whose transcript the main panel is showing.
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
    /// Maps each visible transcript row to the entry it came from, so a click can
    /// toggle collapse. Populated by the renderer after the scroll offset.
    pub(crate) row_to_entry: Vec<usize>,
    /// Text of the last [`Update::InfoBlock`] pushed, so the next one from the
    /// same source replaces it instead of stacking.
    last_info_block: Option<String>,
}

impl App {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            entries: Vec::new(),
            input: String::new(),
            cursor: 0,
            view: TranscriptView::new(),
            busy: false,
            pending_new: false,
            answer_started: false,
            thinking: true,
            effort_status: None,
            stream: true,
            collapse_thinking: false,
            mouse_capture: true,
            transcript_snapshot: selection::TranscriptSnapshot::default(),
            transcript_drag: None,
            snapshot_row_to_entry: Vec::new(),
            context_usage: None,
            show_tool_output: false,
            shells: Shells::new(),
            managed_jobs: Vec::new(),
            shells_panel: None,
            agent_form: None,
            permission: None,
            admin: None,
            decision_prompt: None,
            decision_cursor: 0,
            decision_ticks: std::collections::BTreeSet::new(),
            tick: 0,
            picker: None,
            provider_model_input: false,
            commands: Vec::new(),
            subcommands: Vec::new(),
            skills: Vec::new(),
            mentions: Vec::new(),
            mention_selected: 0,
            mention_dismissed: false,
            command_selected: 0,
            command_dismissed: false,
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
