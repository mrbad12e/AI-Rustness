//! Wire-level chat types shared by the chat client, commands, and UI layers.
//!
//! This crate deliberately has no HTTP, async runtime, storage, or tool
//! dependencies, so consumers that only format history or persist options can
//! avoid compiling the whole chat client.

use serde::{Deserialize, Serialize};

#[derive(Serialize)]
pub struct ThinkingKwargs {
    pub thinking: bool,
}

#[derive(Serialize, Clone, Debug)]
pub struct ChatMessage {
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub type_field: String,
    pub function: FunctionCall,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct FunctionCall {
    pub name: String,
    pub arguments: String,
}

/// Persisted per-session request options. Old rows default missing fields.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SessionOptions {
    #[serde(default = "default_thinking")]
    pub thinking: bool,
    #[serde(default)]
    pub stream: bool,
    #[serde(default = "default_tool_choice")]
    pub tool_choice: String,
}

fn default_tool_choice() -> String {
    "auto".to_string()
}

/// Extended thinking is the default mode; `--no-thinking` or Ctrl-T turns it off.
fn default_thinking() -> bool {
    true
}

impl Default for SessionOptions {
    fn default() -> Self {
        Self {
            thinking: default_thinking(),
            stream: true,
            tool_choice: default_tool_choice(),
        }
    }
}

impl SessionOptions {
    /// Parses stored options, falling back to defaults for old or malformed rows.
    pub fn from_json(json: &str) -> Self {
        serde_json::from_str(json).unwrap_or_default()
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("session options are always serializable")
    }
}

/// Receives human-visible output while a turn runs.
///
/// The REPL uses `PrintObserver` for plain stdout; the TUI forwards these
/// calls into its transcript instead. Methods are no-ops by default so a
/// caller only has to implement what it cares about.
pub trait ChatObserver: Send {
    /// A complete reasoning block (non-streaming responses).
    fn thinking(&mut self, _text: &str) {}
    /// Reasoning text received while a response streams.
    fn thinking_delta(&mut self, _text: &str) {}
    /// Ends the streamed reasoning block, if one was opened.
    fn thinking_end(&mut self) {}
    /// A complete assistant message (non-streaming responses).
    fn assistant(&mut self, _text: &str) {}
    /// Assistant text received while a response streams.
    fn assistant_delta(&mut self, _text: &str) {}
    /// Ends the streamed assistant block, if one was opened.
    fn assistant_end(&mut self) {}
    /// A tool request, emitted before the tool runs.
    fn tool_call(&mut self, _name: &str, _arguments: &str) {}
    fn tool_result(&mut self, _name: &str, _text: &str, _is_error: bool) {}
    fn error(&mut self, _text: &str) {}
    fn warning(&mut self, _text: &str) {}
    /// A neutral status note (e.g. the result of `/compact`).
    fn info(&mut self, _text: &str) {}

    /// A message the user typed while the model was already working. It was
    /// inserted into the running turn, so the UI can show it where the model
    /// actually read it instead of at the bottom of the transcript.
    fn steering(&mut self, _text: &str) {}

    /// Announces that the assistant/thinking streamed output that follows comes
    /// from the given attribution (for example `[subagent:explorer]`).
    ///
    /// Called once at the start of a streamed block, never once per delta, so
    /// the label cannot be mistaken for the parent session's own output and is
    /// not repeated before every token. Default does nothing, so existing
    /// implementors keep compiling unchanged.
    fn attribution(&mut self, _who: &str) {}

    /// Ends the attributed streamed block opened by [`ChatObserver::attribution`].
    ///
    /// Anything the observer reports after this belongs to the parent session
    /// again. Default does nothing, so existing implementors keep compiling.
    fn attribution_end(&mut self) {}

    /// Notifies the observer that a sub-agent run has started.
    ///
    /// The observer owns exactly one [`SubagentInfo`] per run — that is what
    /// makes it *child-scoped*: every event and finish that follows belongs to
    /// this child until [`ChatObserver::subagent_finished` closes it out.
    fn subagent_started(&mut self, _child: &SubagentInfo) {}

    /// A single structured event from a running child, mirroring what the
    /// parent's observer would otherwise only see as labelled text.
    fn subagent_event(&mut self, _event: &SubagentEvent) {}

    /// Notifies the observer that the child run has ended, exactly once.
    ///
    /// This is the only "done" signal: it carries the run's step count and the
    /// reason it stopped early, so a UI that tracks the child closes the row
    /// here rather than reconstructing the end from a stream of events.
    fn subagent_finished(&mut self, _child: &SubagentInfo, _steps: usize, _stopped: Option<&str>) {}
}

/// Identity of one delegated child session.
///
/// An observer owns exactly one of these per run, which is what makes it
/// child-scoped: a child-scoped observer never mixes events from two different
/// delegations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentInfo {
    pub id: String,
    pub agent: String,
    pub provider: String,
    pub model: String,
    pub task: String,
}

/// A structured event from a running sub-agent, for the observer channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubagentEvent {
    ToolCall { tool: String, detail: String },
    Message { text: String },
    Warning { text: String },
}
