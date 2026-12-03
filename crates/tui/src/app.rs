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
}

impl Entry {
    pub fn new(role: Role, text: impl Into<String>) -> Self {
        let text = text.into();
        let blocks = match role {
            Role::Assistant => markdown::parse(&text),
            Role::Tool => markdown::preformatted(&text),
            _ => markdown::plain(&text),
        };
        Self { role, text, blocks }
    }
}

/// An update from the chat/command layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    User(String),
    Assistant(String),
    Thinking(String),
    Tool {
        name: String,
        text: String,
        is_error: bool,
    },
    Error(String),
    Warning(String),
    Info(String),
    Busy(bool),
}

/// What the caller should do after a key event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// The user pressed Enter on non-empty input. The input has been cleared.
    Submit(String),
    Quit,
    ToggleThinking,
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
    tick: u64,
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
            tick: 0,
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

    pub fn busy(&self) -> bool {
        self.busy
    }

    pub fn thinking(&self) -> bool {
        self.thinking
    }

    pub fn tick_count(&self) -> u64 {
        self.tick
    }

    pub fn set_busy(&mut self, busy: bool) {
        self.busy = busy;
        if busy {
            self.scroll_to_bottom();
        }
    }

    pub fn set_thinking(&mut self, thinking: bool) {
        self.thinking = thinking;
    }

    pub fn tick(&mut self) {
        self.tick = self.tick.wrapping_add(1);
    }

    pub fn push(&mut self, role: Role, text: impl Into<String>) {
        self.entries.push(Entry::new(role, text));
        if self.entries.len() > MAX_ENTRIES {
            let overflow = self.entries.len() - MAX_ENTRIES;
            self.entries.drain(..overflow);
        }
        if self.follow {
            self.scroll = 0;
        }
    }

    pub fn apply(&mut self, update: Update) {
        match update {
            Update::User(text) => self.push(Role::User, text),
            Update::Assistant(text) => self.push(Role::Assistant, text),
            Update::Thinking(text) => self.push(Role::Thinking, text),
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
        match key.code {
            KeyCode::Char('c') if control => return Some(Action::Quit),
            KeyCode::Char('\u{3}') => return Some(Action::Quit),
            KeyCode::Char('t') if control => return Some(Action::ToggleThinking),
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
            KeyCode::Home => self.move_home(),
            KeyCode::End => self.move_end(),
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
