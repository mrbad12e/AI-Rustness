//! Chat wire types and the native tool-calling turn loop.
//!
//! The crate owns the request/response shape and the assistant -> tools ->
//! assistant cycle, but not the UI: prompts, slash commands, and history
//! rendering live in the binary crate.
//!
//! Layout:
//! - `complete`: a one-shot, tool-less request for background work (compaction).
//! - `history`: persisted rows <-> API-shaped messages.
//! - `observer`: plain-stdout output.
//! - `stream`: HTTP send plus JSON/SSE decoding.
//! - `turn`: the tool-calling loop.
//! - `wire`: request/response JSON shapes.

mod complete;
mod history;
mod observer;
mod stream;
mod turn;
mod wire;

pub use chat_protocol::{
    ChatMessage, ChatObserver, FunctionCall, SessionOptions, ThinkingKwargs, ToolCall,
};
pub use complete::complete;
pub use history::{history_from_session, history_from_stored, initial_history};
pub use observer::PrintObserver;
pub use turn::run_turn;

#[cfg(test)]
pub(crate) use stream::apply_stream_line;

pub fn system_prompt() -> String {
    String::from(
        "You are a helpful coding assistant with access to tools for reading, writing, \
        and editing files and running commands. Use the tools when they help answer \
        the user's request. For multi-step tasks, keep a plan with the todo_add and \
        todo_list tools, and mark items completed with todo_toggle as you finish them.",
    )
}

#[cfg(test)]
#[path = "../test/chat.rs"]
mod tests;
