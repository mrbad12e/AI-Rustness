//! Transcript and input state for the TUI.
//!
//! The app is intentionally independent of async code: callers feed it key
//! events and [`Update`]s, then draw it. That keeps most behavior unit-testable
//! without a terminal.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::markdown::{self, Block};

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub role: Role,
    pub text: String,
    /// Parsed once per entry. Wrapping still happens at draw time, so resizing
    /// reflows without reparsing the Markdown.
    pub(crate) blocks: Vec<Block>,
    /// Set while streamed deltas are still being appended. Lets `apply` extend
    /// the current entry instead of starting a new one.
    pub(crate) streaming: bool,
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
        }
    }

    /// Appends streamed text and reparses the Markdown for the current width.
    pub(crate) fn append(&mut self, text: &str) {
        self.text.push_str(text);
        if self.role == Role::Assistant {
            self.blocks = markdown::parse(&self.text);
        } else if self.role == Role::Thinking {
            self.blocks = markdown::plain(&self.text);
        }
    }
}

/// One row in the session picker. `detail` is preformatted by the binary so the
/// UI crate does not need to know about the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionChoice {
    pub id: String,
    pub title: String,
    pub detail: String,
}

#[derive(Debug, Clone, Default)]
pub struct Picker {
    pub items: Vec<SessionChoice>,
    pub selected: usize,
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
    /// Replaces the session picker contents.
    Sessions(Vec<SessionChoice>),
    CloseSessions,
    Busy(bool),
}

/// What the caller should do after a key event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// The user pressed Enter on non-empty input. The input has been cleared.
    Submit(String),
    Quit,
    ToggleThinking,
    /// Open the session picker; the caller supplies `Update::Sessions`.
    OpenSessions,
    /// The user chose a session in the picker.
    PickSession(String),
}

/// Keep memory bounded for very long sessions; the scrollback is best-effort.
const MAX_ENTRIES: usize = 2_000;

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
    thinking: bool,
    stream: bool,
    tick: u64,
    picker: Option<Picker>,
    /// Bumped whenever transcript content changes. The renderer uses this to
    /// distinguish new output from a resize when anchoring a scrolled view.
    revision: u64,
    last_revision: u64,
    last_max_scroll: usize,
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
            thinking: false,
            stream: true,
            tick: 0,
            picker: None,
            revision: 0,
            last_revision: 0,
            last_max_scroll: 0,
        }
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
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

    pub fn thinking(&self) -> bool {
        self.thinking
    }

    pub fn stream(&self) -> bool {
        self.stream
    }

    pub fn picker(&self) -> Option<&Picker> {
        self.picker.as_ref()
    }

    pub fn tick_count(&self) -> u64 {
        self.tick
    }

    pub fn set_busy(&mut self, busy: bool) {
        self.busy = busy;
        if busy {
            self.close_picker();
            self.scroll_to_bottom();
        }
    }

    pub fn set_thinking(&mut self, thinking: bool) {
        self.thinking = thinking;
    }

    pub fn set_stream(&mut self, stream: bool) {
        self.stream = stream;
    }

    /// Clears the transcript for a session switch.
    pub fn reset(&mut self, title: impl Into<String>) {
        self.title = title.into();
        self.entries.clear();
        self.scroll = 0;
        self.follow = true;
        self.picker = None;
    }

    pub fn open_sessions(&mut self, items: Vec<SessionChoice>) {
        self.picker = Some(Picker { items, selected: 0 });
    }

    pub fn close_picker(&mut self) {
        self.picker = None;
    }

    pub fn tick(&mut self) {
        self.tick = self.tick.wrapping_add(1);
    }

    pub fn push(&mut self, role: Role, text: impl Into<String>) {
        self.push_entry(Entry::new(role, text));
    }

    fn push_entry(&mut self, entry: Entry) {
        self.entries.push(entry);
        self.revision = self.revision.wrapping_add(1);
        if self.entries.len() > MAX_ENTRIES {
            let overflow = self.entries.len() - MAX_ENTRIES;
            self.entries.drain(..overflow);
        }
        if self.follow {
            self.scroll = 0;
        }
    }

    fn append_stream(&mut self, role: Role, text: &str) {
        if let Some(last) = self.entries.last_mut()
            && last.role == role
            && last.streaming
        {
            last.append(text);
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
        if let Some(last) = self.entries.last_mut()
            && last.role == role
        {
            last.streaming = false;
        }
    }

    pub fn apply(&mut self, update: Update) {
        match update {
            Update::User(text) => self.push(Role::User, text),
            Update::Assistant(text) => self.push(Role::Assistant, text),
            Update::AssistantDelta(text) => self.append_stream(Role::Assistant, &text),
            Update::AssistantEnd => self.end_stream(Role::Assistant),
            Update::Thinking(text) => self.push(Role::Thinking, text),
            Update::ThinkingDelta(text) => self.append_stream(Role::Thinking, &text),
            Update::ThinkingEnd => self.end_stream(Role::Thinking),
            Update::ToolCall { name, arguments } => {
                let text = if arguments.trim().is_empty() {
                    format!("{}()", name)
                } else {
                    format!("{}({})", name, arguments)
                };
                self.push(Role::ToolCall, text);
            }
            Update::Tool {
                name,
                text,
                is_error,
            } => {
                let text = if text.is_empty() { name } else { text };
                let role = if is_error { Role::Error } else { Role::Tool };
                self.push(role, text);
            }
            Update::Error(text) => self.push(Role::Error, text),
            Update::Warning(text) => self.push(Role::Warning, text),
            Update::Info(text) => self.push(Role::Info, text),
            Update::Sessions(items) => self.open_sessions(items),
            Update::CloseSessions => self.close_picker(),
            Update::Busy(busy) => self.set_busy(busy),
        }
    }

    /// Replaces the input buffer. Mainly useful for seeding and tests.
    pub fn set_input(&mut self, text: impl Into<String>) {
        self.input = text.into();
        self.cursor = self.input.chars().count();
    }

    pub fn clear_input(&mut self) {
        self.input.clear();
        self.cursor = 0;
    }

    pub fn insert_char(&mut self, ch: char) {
        let index = self.byte_index(self.cursor);
        self.input.insert(index, ch);
        self.cursor += 1;
    }

    pub fn insert_str(&mut self, text: &str) {
        let index = self.byte_index(self.cursor);
        self.input.insert_str(index, text);
        self.cursor += text.chars().count();
    }

    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let start = self.byte_index(self.cursor - 1);
        let end = self.byte_index(self.cursor);
        self.input.replace_range(start..end, "");
        self.cursor -= 1;
    }

    pub fn delete(&mut self) {
        if self.cursor >= self.input.chars().count() {
            return;
        }
        let start = self.byte_index(self.cursor);
        let end = self.byte_index(self.cursor + 1);
        self.input.replace_range(start..end, "");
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
                return self
                    .picker
                    .as_ref()
                    .and_then(Picker::selected)
                    .map(|choice| Action::PickSession(choice.id.clone()));
            }
            _ => {}
        }
        None
    }

    pub fn handle_event(&mut self, event: Event) -> Option<Action> {
        match event {
            Event::Key(key) => self.handle_key(key),
            Event::Paste(text) => {
                let sanitized: String = text
                    .chars()
                    .map(|ch| if ch == '\n' || ch == '\r' { ' ' } else { ch })
                    .collect();
                self.insert_str(&sanitized);
                None
            }
            _ => None,
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Option<Action> {
        if key.kind == KeyEventKind::Release {
            return None;
        }

        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if (key.code == KeyCode::Char('c') && control) || key.code == KeyCode::Char('\u{3}') {
            return Some(Action::Quit);
        }
        if self.picker.is_some() {
            return self.handle_picker_key(key);
        }

        match key.code {
            KeyCode::Char('t') if control => return Some(Action::ToggleThinking),
            KeyCode::Char('s') if control => {
                if !self.busy {
                    return Some(Action::OpenSessions);
                }
            }
            KeyCode::Char('a') if control => self.move_home(),
            KeyCode::Char('e') if control => self.move_end(),
            KeyCode::Char('u') if control => self.clear_input(),
            KeyCode::Char('w') if control => self.delete_word(),
            KeyCode::Enter => {
                if self.busy {
                    return None;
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
