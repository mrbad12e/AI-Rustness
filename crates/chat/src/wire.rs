//! HTTP request and response shapes for the chat API.

use chat_protocol::ThinkingKwargs;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tools::ToolSpec;

#[derive(Serialize, Clone)]
pub(crate) struct ApiTool {
    pub r#type: String,
    pub function: ToolSpec,
}

#[derive(Serialize)]
pub(crate) struct ChatRequest {
    pub model: String,
    pub messages: Vec<chat_protocol::ChatMessage>,
    pub stream: bool,
    pub chat_template_kwargs: ThinkingKwargs,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<ApiTool>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<String>,
}

#[derive(Deserialize, Debug)]
pub(crate) struct ChatResponseMessage {
    pub content: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<chat_protocol::ToolCall>,
    #[allow(dead_code)]
    pub refusal: Option<String>,
    pub role: String,
    pub reasoning_content: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct ChatChoice {
    pub message: ChatResponseMessage,
}

#[derive(Deserialize)]
pub(crate) struct ChatResponse {
    pub choices: Vec<ChatChoice>,
}

/// One `data:` payload from an OpenAI-compatible SSE stream.
#[derive(Deserialize)]
pub(crate) struct StreamChunk {
    #[serde(default)]
    pub choices: Vec<StreamChoice>,
    #[serde(default)]
    pub error: Option<Value>,
}

#[derive(Deserialize)]
pub(crate) struct StreamChoice {
    #[serde(default)]
    pub delta: StreamDelta,
}

#[derive(Deserialize, Default)]
pub(crate) struct StreamDelta {
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub reasoning_content: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<StreamToolCall>,
}

/// Tool calls stream in fragments keyed by `index`; ids, names, and arguments
/// each arrive in one or more deltas.
#[derive(Deserialize, Default)]
pub(crate) struct StreamToolCall {
    #[serde(default)]
    pub index: usize,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default, rename = "type")]
    pub type_field: Option<String>,
    #[serde(default)]
    pub function: Option<StreamFunction>,
}

#[derive(Deserialize, Default)]
pub(crate) struct StreamFunction {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub arguments: Option<String>,
}
