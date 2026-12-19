//! Chat wire types and the native tool-calling turn loop.
//!
//! The crate owns the request/response shape and the assistant -> tools ->
//! assistant cycle, but not the UI: prompts, slash commands, and history
//! rendering live in the binary crate.
//!
//! Layout:
//! - `cache`: the opt-in request cache for one-shot completions.
//! - `complete`: a one-shot, tool-less request for background work (compaction).
//! - `dialect`: one module per provider wire format (`openai`, `anthropic`,
//!   `gemini`) behind one `Wire` seam, so the retry loop and the tool loop are
//!   shared and only the shapes differ.
//! - `history`: persisted rows <-> API-shaped messages.
//! - `http`: the one `reqwest::Client` constructor, so every provider request
//!   carries the same `User-Agent` (see `http` for why that header decides a
//!   gateway's answer).
//! - `observer`: plain-stdout output.
//! - `responses`: one-shot Responses API request (used by compaction).
//! - `retry`: the one retry policy every provider request shares, including the
//!   `Failure` classification (429 / 5xx / timeout / connection / context-length /
//!   auth) that also carries the advice shown to the user.
//! - `stream`: HTTP send plus SSE framing and the shared stream assembly.
//! - `turn`: the tool-calling loop.
//!
//! The dialect is a value (`chat_protocol::Dialect`) stored on the session, not a
//! guess made per request: a resumed session must speak the protocol it was created
//! with, and a fallback to another vendor switches it deliberately.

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

pub use cancel::CancelToken;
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
/// What `effort` becomes on this endpoint, for a status line.
///
/// The user picks from one vocabulary (`none..max`), but a provider accepts a
/// subset: DeepSeek has no `xhigh`, an NVIDIA template has no `max`. This is the
/// one place that answers "what will actually be sent?", so the `/thinking`
/// reply can say `xhigh (sent as high: accepts low/high/max)` instead of echoing
/// a level the request will never carry.
///
/// `None` when no level was chosen, or thinking is disabled.
pub fn effective_effort_note(
    dialect: Dialect,
    provider: &str,
    base_url: &str,
    model: &str,
    reasoning_adapter: Option<chat_protocol::ReasoningAdapter>,
    options: &SessionOptions,
) -> Option<String> {
    let level = options.effective_effort()?;
    let note = effort_registry::effort_note(
        provider,
        model,
        level,
        dialect::effort_support(dialect, base_url, model, reasoning_adapter),
    );
    note
}

/// The levels an endpoint/model is configured to support, falling back to the
/// protocol adapter's current capability guess when there is no registry entry.
pub fn supported_efforts(
    dialect: Dialect,
    provider: &str,
    base_url: &str,
    model: &str,
    reasoning_adapter: Option<chat_protocol::ReasoningAdapter>,
) -> Vec<chat_protocol::ThinkingEffort> {
    let fallback = dialect::effort_support(dialect, base_url, model, reasoning_adapter);
    effort_registry::supported_efforts(provider, model, fallback)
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
        task needs another directory (copying a build result to a sibling project, for \
        example), call request_access with that directory and the access it needs instead \
        of reporting the task impossible; the user approves it, and the file tools then \
        accept the same directory.\n\n\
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
        upstream documentation, release notes, issue threads, and external research; the shell \
        is network-isolated, so `curl` in `bash` will not work.",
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
