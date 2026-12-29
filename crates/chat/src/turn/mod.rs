//! The tool loop, the permission gate, and the delegation hook.
//!
//! - [`run_turn`] is what the REPL, the TUI, and schedules call.
//! - [`run_turn_with`] is the same loop with an explicit tool set and a
//!   non-recursive approver; a sub-agent calls this one.
//! - `run_turn_inner` is the shared body. It is not generic: the `subagent` branch
//!   calls back into `run_turn_with`, so every recursing frame is a boxed future.
//!
//! Cancellation ([`CancelToken`]) is checked at tool boundaries. A cancelled turn
//! writes a normal `[tool error: <tool>] cancelled before this tool ran` result for
//! every call it does not run, so the transcript stays replayable. A tool already
//! started runs to completion.

use std::sync::{Arc, Mutex};

use anyhow::Result;
use chat_protocol::{ChatMessage, ChatObserver, SessionOptions};
use permissions::{
    AccessGrant, Action, Approval, ApprovalRequest, Approver, Policy, Rule, Verdict,
};
use reqwest::Client;
use serde_json::Value;
use store::{NewMessage, Session, Store};
use tools::tools;

use crate::cancel::CancelToken;
use crate::retry::Failure;
use crate::subagent::{StepCounter, TurnReport};

pub(crate) mod admin;
mod inner;
mod policy;
mod state;

use inner::*;
pub(crate) use policy::*;
pub use state::*;

/// A resolved fallback target to switch to when the primary provider fails after
/// exhausting its retries. Built by the caller from the config's `[[fallback]]`
/// entries, so the turn loop need not know the credential format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FallbackTarget {
    /// Provider name, for display and for persisting the switch on the session.
    pub provider: String,
    /// The provider's base URL (e.g. `https://api.openai.com/v1`).
    pub base_url: String,
    /// The model to request on this provider.
    pub model: String,
    /// The API key for this provider.
    pub api_key: String,
    /// The wire format this provider speaks.
    ///
    /// Carried rather than inferred: a fallback may be a different *vendor*, so the
    /// request must be rebuilt in the other protocol. Switching dialect and
    /// endpoint together is what makes an OpenAI-compatible -> Gemini fallback work.
    pub dialect: chat_protocol::Dialect,
}

/// Process-wide fallback chain, set once at startup by the binary. A sub-agent
/// inherits it, but the child's own provider is not in the chain.
static FALLBACKS: std::sync::OnceLock<Vec<FallbackTarget>> = std::sync::OnceLock::new();

/// Installs the fallback chain for this process. The first call wins.
pub fn set_fallbacks(fallbacks: Vec<FallbackTarget>) {
    let _ = FALLBACKS.set(fallbacks);
}

/// Returns the installed fallback chain, or an empty slice if none was set.
pub fn fallbacks() -> &'static [FallbackTarget] {
    FALLBACKS.get().map_or(&[], |v| v.as_slice())
}

/// Runs one user turn: sends the current history, executes any tool calls, and
/// appends every assistant/tool message to both `history` and the store.
///
/// The caller appends the user message first. `steering` is drained at every tool
/// boundary, so a message typed mid-turn is read on the next request; when the
/// model has already answered, one more request answers it rather than dropping it.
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
        // A project's config can switch a tool off outright, so it is filtered here
        // rather than denied per call: a removed tool is never requested.
        .filter(|name| !tools::is_tool_disabled(name))
        .collect();
    // MCP aliases join the offered set at the turn boundary. A sub-agent never
    // reaches here: its list comes from `subagent_tools_scoped`, built-ins only.
    if let Some(hub) = mcp::hub() {
        // Lazy discovery, off the turn: connecting a bad server can take the whole
        // connect timeout, so the first turn offers built-ins only.
        hub.ensure_discovered();
        for warning in hub.take_warnings() {
            observer.info(&warning);
        }
        for spec in hub.tools() {
            let name = spec.name.to_string();
            // The disabled check applies to `mcp__` aliases too: switching off a
            // server's tool must not be undone by the name arriving from the hub.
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
        false,
        None,
    )
    .await
}

/// Runs `/init` with a harness-issued explorer call before the first parent
/// model request. All tool calls still go through the normal policy and history.
#[allow(clippy::too_many_arguments)]
pub async fn run_init_turn(
    client: &Client,
    session: &mut Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    observer: &mut dyn ChatObserver,
    approver: &mut dyn Approver,
    cancel: &CancelToken,
) -> Result<TurnReport> {
    let available: Vec<String> = [
        "subagent",
        "write_file",
        "read_file",
        "read_lines",
        "list_dir",
        "find_files",
        "grep",
    ]
    .into_iter()
    .filter(|name| !tools::is_tool_disabled(name))
    .map(str::to_owned)
    .collect();
    for name in ["subagent", "write_file"] {
        anyhow::ensure!(
            available.iter().any(|tool| tool == name),
            "/init requires {name}, but it is disabled"
        );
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
        approver,
        &Steering::default(),
        cancel,
        &available,
        None,
        true,
        None,
    )
    .await
}

/// One run of the tool loop with an explicit tool set and a non-recursive
/// approver type. This is the entry point a sub-agent uses: its own tool list, no
/// steering, and an approver that cannot pose a question to a UI that is not there.
///
/// Boxed because the `subagent` branch calls back into it. `counter` counts the
/// tool calls this run executes; `None` means the count is not wanted.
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
    fallbacks: Option<&'a [FallbackTarget]>,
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
        false,
        fallbacks,
    ))
    .await
}
