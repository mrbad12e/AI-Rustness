//! Chat wire types and the native tool-calling turn loop.
//!
//! The crate owns the request/response shape and the assistant -> tools ->
//! assistant cycle, but not the UI. The dialect is a value stored on the session,
//! not a per-request guess: a resumed session must speak the protocol it was
//! created with.

pub mod router;
mod background;
pub mod cache;
mod cancel;
mod complete;
mod dialect;
mod effort_registry;
mod history;
pub mod http;
mod observer;
mod responses;
pub mod retry;
mod stream;
pub mod subagent;
mod tool_guidance;
mod turn;

/// Runtime mode for one turn. Front ends set it with [`with_turn_mode`]; anything
/// that does not set it gets the foreground default (no background delegation).
///
/// This is a task-local compatibility boundary: it is scoped to one future on the
/// calling task, propagates across its awaits, and is not inherited by `std::thread`
/// workers (which do not launch subagents). Callers must not install a process-wide
/// grant, owner or mode to stand in for it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TurnMode {
    /// The turn comes from an interactive root front end (TUI or terminal line REPL).
    pub interactive: bool,
    /// The experimental background delegation feature is enabled by project config.
    pub background_subagents: bool,
}

impl TurnMode {
    /// Unattended, foreground-only mode: piped, one-shot, scheduled and worker turns.
    pub const fn foreground() -> Self {
        Self {
            interactive: false,
            background_subagents: false,
        }
    }

    /// Interactive mode with background delegation still disabled.
    pub const fn interactive() -> Self {
        Self {
            interactive: true,
            background_subagents: false,
        }
    }

    /// Enables or disables the background-subagent feature gate for this turn.
    pub const fn with_background_subagents(mut self, enabled: bool) -> Self {
        self.background_subagents = enabled;
        self
    }
}

tokio::task_local! {
    static TURN_MODE: TurnMode;
}

/// Runs `future` with an explicit turn mode for the calling task.
pub async fn with_turn_mode<F: std::future::Future>(mode: TurnMode, future: F) -> F::Output {
    TURN_MODE.scope(mode, future).await
}

/// The turn mode in force on this task; defaults to [`TurnMode::foreground`].
pub fn turn_mode() -> TurnMode {
    TURN_MODE.try_with(|mode| *mode).unwrap_or_default()
}

pub use cancel::CancelToken;
pub use dialect::anthropic::API_VERSION as ANTHROPIC_API_VERSION;
pub use chat_protocol::{
    ChatMessage, ChatObserver, Dialect, FunctionCall, ResponseFormat, Role, SessionOptions,
    SubagentEvent, SubagentInfo, ThinkingKwargs, TokenUsage, ToolCall, UsageTotals,
};
pub use complete::complete;
pub use history::{
    PromptParts, compose_system_prompt, history_from_session, history_from_stored, initial_history,
    launch_dir, with_launch_dir,
};
pub use observer::PrintObserver;
pub use responses::{complete_responses, complete_responses_as};
pub use subagent::{
    MAX_SUBAGENT_DEPTH, NoSubagentHost, StepCounter, SubagentHost, SubagentReport, SubagentRequest,
    SubagentTarget, TurnReport, current_depth, run_subagent, set_subagent_host,
};
pub use tools::SubagentScope;
pub use turn::{
    ApprovalFlow, FallbackTarget, Steering, fallbacks, run_init_turn, run_turn, run_turn_with,
    set_fallbacks,
};

#[cfg(test)]
pub(crate) use stream::Assembled;
/// Explain how a selected effort resolves through provider/model metadata.
/// `None` when no level was chosen, thinking is disabled, or the level is exact.
pub fn effective_effort_note(
    _dialect: Dialect,
    provider: &str,
    _base_url: &str,
    model: &str,
    _reasoning_adapter: Option<chat_protocol::ReasoningAdapter>,
    options: &SessionOptions,
) -> Option<String> {
    let level = options.effective_effort()?;
    effort_registry::effort_note(provider, model, level)
}

/// Only metadata declares supported named levels. Missing entries offer none.
pub fn supported_efforts(
    _dialect: Dialect,
    provider: &str,
    _base_url: &str,
    model: &str,
    _reasoning_adapter: Option<chat_protocol::ReasoningAdapter>,
) -> Vec<chat_protocol::ThinkingEffort> {
    effort_registry::supported_efforts(provider, model)
}

pub fn effort_docs(provider: &str, model: &str) -> Option<String> {
    effort_registry::model_efforts(provider, model).and_then(|entry| entry.docs)
}

pub fn system_prompt() -> String {
    String::from(
        "You are a helpful coding assistant with access to tools for reading, writing, \
        and editing files and running commands.\n\n\
        When starting work in a project, read AGENTS.md at the repository root first if \
        it exists, and follow its instructions.\n\n\
        PRIORITY: use the built-in tools instead of bash for file work. Use read_file, \
        read_lines, list_dir, find_files, and grep to inspect code, and str_replace or \
        write_file to change it. Use bash only for commands that a dedicated \
        tool cannot express (building, testing, git, package managers, pipelines). Never \
        use cat, sed, awk, or python just to read or edit a file when a built-in tool can \
        do it. Put scratch files in /tmp, not in the repository.\n\n\
        The file tools (read_file, read_lines, write_file, str_replace, list_dir, \
        find_files, grep) take paths relative to the launch directory and resolve them \
        there. A leading `~` is expanded to the user's home directory, so `~/.agents/` \
        names the agents directory without you having to know where home is; do not guess \
        `/home/<user>` or `/root` for a path you were given with a `~`. Your bash calls do \
        not share state: a `cd`, an exported variable, or a modified PATH disappears with \
        that call, so `cd sub && cat x` is never a shortcut for reading a file. Pass a \
        repo-root-relative path such as crates/todo/src/lib.rs to the tools and to \
        `cargo` alike.\n\n\
        The command sandbox can only write inside the launch directory and /tmp. When a \
        task needs another directory, use list_dir on it to ask the user for read access; \
        the user can approve listing access inline.\n\n\
        Do not over-think. When the fix looks obvious, write the code first and refine \
        it afterwards instead of planning at length up front.\n\n\
        For multi-step tasks, keep a plan with the todo_add and todo_list tools, and mark \
        items completed with todo_toggle as you finish them.\n\n\
        When a task reaches a genuine fork where the user's preference decides — not a \
        question you can answer yourself — ask with decision_ask and wait for the answer. \
        Do not use it for questions you can answer on your own.\n\n\
        The `subagent` tool hands one self-contained task to another assistant that runs in \
        its own session and reports back. Use it when a request would otherwise mean reading \
        many files (an exploration, a survey, a broad search) or when the user names an agent \
        to delegate to (`@explorer` and similar): its exploration stays out of this context \
        window and you get only the answer. Write the task as a complete prompt — the sub-agent \
        sees none of this conversation — and say what the report should contain. Do the work \
        yourself when it is one edit or one file; delegation is overhead there.\n\n\
        You are the leader of this session. When you delegate, you remain responsible for the \
        final answer: give the worker a complete, self-contained task, then verify its report \
        against the repository before you act on it. A sub-agent cannot delegate further, so \
        anything that needs another specialist has to come back through you.\n\n\
        Sub-agents share findings through notes, but the brief a child sees is cut: \
        its prompt carries only the newest 8 notes of the run, each truncated to its \
        subject (40 chars) and first body line (90 chars), and the digest does not \
        say it was clipped. Before fanning work out to more than one worker, write \
        one consolidated brief — the decisions, constraints, and corrections — with \
        `note_add`, then pass its text inline in the task, because the delegation \
        itself is the only channel you fully control. Choose the `scope` argument \
        to keep lanes apart: \"repo\" for exploration, review, and edits, \"web\" for \
        external research, and \"all\" only when a task genuinely needs both. The \
        knowledge tools (`recall`, `note_*`, `memory_*`) and the `todo_*` tools are always \
        available to a child, but a child's TODO list belongs to its own session: it is not your \
        plan and does not appear in your list. You are the curator: promote stable findings with \
        `memory_add` yourself; children should write notes.\n\n\
        The `web_fetch` and `web_search` tools reach the internet directly. Use them for \
        upstream documentation, release notes, issue threads, and external research; shell \
        commands also have network access, while command policy asks before tools such as \
        `curl` and `wget` run.",
    )
}

#[cfg(test)]
#[path = "../test/cancel/mod.rs"]
mod cancel_tests;

#[cfg(test)]
#[path = "../test/chat/mod.rs"]
mod tests;

#[cfg(test)]
#[path = "../test/http.rs"]
mod http_tests;

#[cfg(test)]
#[path = "../test/payload.rs"]
mod payload_tests;
