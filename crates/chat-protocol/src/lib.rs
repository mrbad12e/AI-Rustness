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
}
