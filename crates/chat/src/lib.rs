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
//! - `responses`: one-shot Responses API request (used by compaction).
//! - `stream`: HTTP send plus JSON/SSE decoding.
//! - `turn`: the tool-calling loop.
//! - `wire`: request/response JSON shapes.

mod complete;
mod history;
mod observer;
mod responses;
mod stream;
mod turn;
mod wire;

pub use chat_protocol::{
    ChatMessage, ChatObserver, FunctionCall, SessionOptions, ThinkingKwargs, ToolCall,
};
pub use complete::complete;
pub use history::{
    PromptParts, compose_system_prompt, history_from_session, history_from_stored, initial_history,
    launch_dir, with_launch_dir,
};
pub use observer::PrintObserver;
pub use responses::complete_responses;
pub use turn::{Steering, run_turn};

#[cfg(test)]
pub(crate) use stream::apply_stream_line;

pub fn system_prompt() -> String {
    String::from(
        "You are a helpful coding assistant with access to tools for reading, writing, \
        and editing files and running commands.\n\n\
        When starting work in a project, read AGENTS.md at the repository root first if \
        it exists, and follow its instructions.\n\n\
        PRIORITY: use the built-in tools instead of bash for file work. Use read_file, \
        read_lines, list_dir, find_files, and grep to inspect code, and str_replace or \
        write_file to change it. Use bash or execute only for commands that a dedicated \
        tool cannot express (building, testing, git, package managers, pipelines). Never \
        use cat, sed, awk, or python just to read or edit a file when a built-in tool can \
        do it. Put scratch files in /tmp, not in the repository.\n\n\
        The file tools (read_file, read_lines, write_file, str_replace, list_dir, \
        find_files, grep) take paths relative to the launch directory and resolve them \
        there. Your bash calls do not share state: a `cd`, an exported variable, or a \
        modified PATH disappears with that call, so `cd sub && cat x` is never a shortcut \
        for reading a file. Pass a repo-root-relative path such as \
        crates/todo/src/lib.rs to the tools and to `cargo` alike.\n\n\
        The command sandbox can only write inside the launch directory and /tmp. When a \
        task needs another directory (copying a build result to a sibling project, for \
        example), call request_access with that directory and the access it needs instead \
        of reporting the task impossible; the user approves it, and the file tools then \
        accept the same directory.\n\n\
        Do not over-think. When the fix looks obvious, write the code first and refine \
        it afterwards instead of planning at length up front.\n\n\
        For multi-step tasks, keep a plan with the todo_add and todo_list tools, and mark \
        items completed with todo_toggle as you finish them.",
    )
}

#[cfg(test)]
#[path = "../test/chat.rs"]
mod tests;
