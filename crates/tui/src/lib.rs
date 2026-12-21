//! Small crossterm-based terminal UI layer.
//!
//! This crate is deliberately UI-only: it owns terminal setup/restore, key
//! handling, wrapping, and drawing, but it does not know about chat, HTTP, or
//! SQLite. The binary translates `chat` events into [`Update`]s and feeds them
//! into [`App`].
//!
//! Layout:
//! - `app`: transcript/input state and key handling.
//! - `render`: pure drawing code, also usable against an in-memory buffer.
//! - `terminal`: alternate-screen/raw-mode guard.
//! - `event`: a background crossterm event reader.

mod app;
mod event;
pub(crate) use tui_markdown as markdown;
mod render;
mod terminal;

pub use app::{
    Action, AdminPrompt, AdminStage, AgentForm, AgentFormStep, App, CommandEntry, CommandMenu,
    ContextLevel, ContextUsage, DecisionPrompt, DecisionRow, Decisions, Entry, ManagedJobRow,
    MentionMenu, MentionSuggestion, PermissionPrompt, Picker, PickerKind, Role, SessionChoice,
    SubagentEventView, SubagentRow, SubagentStatus, TodoRow, Todos, Update,
};
pub use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
pub use event::EventReader;
pub use markdown::{Span, Style};
pub use render::{Cursor, RenderedLine, cached_wrapped_lines, draw, wrapped_lines};
pub use terminal::Terminal;

#[cfg(test)]
#[path = "../test/tui/mod.rs"]
mod tests;
