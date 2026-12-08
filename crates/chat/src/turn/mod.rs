//! The tool loop, the permission gate, and the delegation hook.
//!
//! The loop is split in three so a sub-agent can reuse it:
//!
//! - [`run_turn`] is what the REPL, the TUI, and schedules call. It derives the
//!   full tool list and adapts `&mut dyn Approver` to [`ApprovalFlow`].
//! - [`run_turn_with`] is the same loop with an explicit tool set, a
//!   non-recursive approver type, and no steering. A sub-agent calls this one.
//! - `run_turn_inner` is the shared body. It is not generic: the `subagent`
//!   branch calls back into `run_turn_with`, so every frame that recurses has to
//!   be a boxed future rather than a type parameter that would grow with it.
//!
//! ## Cancellation
//!
//! [`CancelToken`] is shared between a UI event loop and a running turn. The
//! turn checks it at tool boundaries — before each model request and before
//! each tool call — instead of being dropped mid-flight. A cancelled turn
//! writes a normal `[tool error: <tool>] cancelled before this tool ran`
//! result for every tool call it does not run, so the transcript stays
//! replayable and the model can react if the session is resumed. A tool that
//! has already started runs to completion: a `bash` command is bounded by its
//! own timeout, and this token never interrupts it.

use std::sync::{Arc, Mutex};

use anyhow::Result;
use chat_protocol::{ChatMessage, ChatObserver, SessionOptions, ThinkingKwargs};
use permissions::{
    combine, AccessGrant, Action, Approval, ApprovalRequest, Approver, Policy, Rule, Verdict,
};
use reqwest::Client;
use serde_json::Value;
use store::{NewMessage, Session, Store};
use tools::{execute_tool, tools};

use crate::cancel::CancelToken;
use crate::stream::send_request;
use crate::subagent::{StepCounter, TurnReport};
use crate::wire::{ApiTool, ChatRequest};

mod inner;
mod policy;
mod state;

pub use state::*;
pub(crate) use policy::*;
use inner::*;

/// Runs one user turn: sends the current history, executes any tool calls, and
/// appends every assistant/tool message to both `history` and the store.
///
/// The caller is responsible for appending the user message first. The function
/// reports thinking blocks, tool output, and the final assistant text through
/// `observer`; the REPL layer owns prompts and slash commands.
///
/// `steering` is drained at every tool boundary: a message typed mid-turn is
/// appended as a user message so the model reads it on the next request instead
/// of the user having to interrupt and retype it. When the model has already
/// produced its answer, the turn sends one more request so the steering message
/// is answered rather than dropped.
///
/// `cancel` is shared with the UI event loop. When it is set, the turn stops at
/// the next tool boundary: it writes a normal
/// `[tool error: <tool>] cancelled before this tool ran` result for every tool
/// call it does not run, and returns [`TurnReport`] with `cancelled: true`.
/// A tool that has already started runs to completion — this token never
/// interrupts an in-flight command.
#[allow(clippy::too_many_arguments)]
pub async fn run_turn(
    client: &Client,
    session: &mut Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    observer: &mut dyn ChatObserver,
    approver: &mut dyn Approver,
    steering: &Steering,
    cancel: &CancelToken,
) -> Result<TurnReport> {
    let mut available: Vec<String> = tools()
        .iter()
        .map(|spec| spec.name.to_string())
        // A project's config can switch a tool off outright. Filtered here rather
        // than denied per call: a removed tool is never requested, a denied one
        // costs a request and reads as an error in the transcript.
        .filter(|name| !tools::is_tool_disabled(name))
        .collect();
    // MCP aliases join the offered set at the turn boundary. A sub-agent never
    // reaches here: `run_turn_with` is its entry point and its list comes from
    // `subagent_tools_scoped`, which yields `&'static str` built-in names only.
    if let Some(hub) = mcp::hub() {
        // Lazy discovery, off the turn: connecting a bad server can take the
        // whole connect timeout, so the *first* turn offers built-ins only and
        // the servers' tools appear from the next turn on (the documented
        // lazy-connect behaviour). A failed pass is retried by a later turn.
        hub.ensure_discovered();
        for warning in hub.take_warnings() {
            observer.info(&warning);
        }
        for spec in hub.tools() {
            let name = spec.name.to_string();
            // The disabled check applies to `mcp__` aliases too: a project that
            // switched off a server's tool should not get it back just because the
            // name arrived from the hub rather than from the static list.
            if !available.contains(&name) && !tools::is_tool_disabled(&name) {
                available.push(name);
            }
        }
    }
    run_turn_inner(
        client,
        session,
        api_key,
        options,
        history,
        next_seq,
        store,
        observer,
        &mut *approver,
        steering,
        cancel,
        &available,
        // An interactive turn is bounded by the user's patience and Esc, not by a
        // tool-call budget.
        None,
    )
    .await
}

/// One run of the tool loop with an explicit tool set and a non-recursive
/// approver type.
///
/// This is the entry point a sub-agent uses: it gets its own tool list, no
/// steering (nobody types at a delegated run), and an approver that cannot pose
/// a question to a UI that is not there. Boxed because the `subagent` branch
/// calls back into it, and a plain recursive `async fn` has no size.
///
/// `counter` counts the tool calls this run executes. `None` means the count is
/// not wanted, which is what an interactive turn passes; the count comes back in
/// [`TurnReport::steps`].
///
/// A sub-agent inherits its parent's [`CancelToken`]: when the user stops the
/// turn, the delegation stops at its next tool boundary too, and it does not
/// finish its own tool loop after the user gave up.
#[allow(clippy::too_many_arguments)]
pub async fn run_turn_with<'a>(
    client: &'a Client,
    session: &'a mut Session,
    api_key: &'a str,
    options: &'a SessionOptions,
    history: &'a mut Vec<ChatMessage>,
    next_seq: &'a mut i64,
    store: &'a mut Store,
    observer: &'a mut dyn ChatObserver,
    approval: ApprovalFlow<'a>,
    tool_names: &'a [String],
    cancel: &'a CancelToken,
    counter: Option<StepCounter>,
) -> Result<TurnReport> {
    Box::pin(run_turn_inner(
        client,
        session,
        api_key,
        options,
        history,
        next_seq,
        store,
        observer,
        approval,
        &Steering::default(),
        cancel,
        tool_names,
        counter,
    ))
    .await
}

