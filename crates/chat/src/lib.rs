//! Chat wire types and the native tool-calling turn loop.
//!
//! The crate owns the request/response shape and the assistant -> tools -> assistant
//! cycle, but not the UI: prompts, slash commands, and history rendering live in the
//! binary crate.

use anyhow::Result;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use store::{NewMessage, Session, Store, StoredMessage};
use tools::{ToolSpec, execute_tool, tools};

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

#[derive(Serialize, Clone)]
pub struct ApiTool {
    pub r#type: String,
    pub function: ToolSpec,
}

#[derive(Serialize)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    pub stream: bool,
    pub chat_template_kwargs: ThinkingKwargs,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<ApiTool>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<String>,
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

#[derive(Deserialize, Debug)]
pub struct ChatResponseMessage {
    pub content: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
    pub refusal: Option<String>,
    pub role: String,
    pub reasoning_content: Option<String>,
}

#[derive(Deserialize)]
pub struct ChatChoice {
    pub message: ChatResponseMessage,
}

#[derive(Deserialize)]
pub struct ChatResponse {
    pub choices: Vec<ChatChoice>,
}

/// One `data:` payload from an OpenAI-compatible SSE stream.
#[derive(Deserialize)]
struct StreamChunk {
    #[serde(default)]
    choices: Vec<StreamChoice>,
    #[serde(default)]
    error: Option<Value>,
}

#[derive(Deserialize)]
struct StreamChoice {
    #[serde(default)]
    delta: StreamDelta,
}

#[derive(Deserialize, Default)]
struct StreamDelta {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    tool_calls: Vec<StreamToolCall>,
}

/// Tool calls stream in fragments keyed by `index`; ids, names, and arguments
/// each arrive in one or more deltas.
#[derive(Deserialize, Default)]
struct StreamToolCall {
    #[serde(default)]
    index: usize,
    #[serde(default)]
    id: Option<String>,
    #[serde(default, rename = "type")]
    type_field: Option<String>,
    #[serde(default)]
    function: Option<StreamFunction>,
}

#[derive(Deserialize, Default)]
struct StreamFunction {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

/// Persisted per-session request options. Old rows default missing fields.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SessionOptions {
    #[serde(default)]
    pub thinking: bool,
    #[serde(default)]
    pub stream: bool,
    #[serde(default = "default_tool_choice")]
    pub tool_choice: String,
}

fn default_tool_choice() -> String {
    "auto".to_string()
}

impl Default for SessionOptions {
    fn default() -> Self {
        Self {
            thinking: false,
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

pub fn system_prompt() -> String {
    String::from(
        "You are a helpful coding assistant with access to tools for reading, writing, \
        and editing files and running commands. Use the tools when they help answer \
        the user's request.",
    )
}

/// Builds the initial history for a brand-new session. The matching system message
/// is already persisted by `Store::create_session` at `seq = 0`.
pub fn initial_history(session: &Session) -> Vec<ChatMessage> {
    vec![ChatMessage {
        role: "system".to_string(),
        content: Some(session.system_prompt.clone()),
        tool_call_id: None,
        tool_calls: None,
    }]
}

/// Converts persisted rows back into the wire-shaped history and returns the next
/// free `seq`. `reasoning_content` is intentionally dropped: it is display-only and
/// some providers reject it when sent back.
pub fn history_from_stored(messages: &[StoredMessage]) -> Result<(Vec<ChatMessage>, i64)> {
    let mut history = Vec::with_capacity(messages.len());
    for message in messages {
        let tool_calls = match &message.tool_calls_json {
            Some(json) => Some(serde_json::from_str::<Vec<ToolCall>>(json)?),
            None => None,
        };
        history.push(ChatMessage {
            role: message.role.clone(),
            content: message.content.clone(),
            tool_call_id: message.tool_call_id.clone(),
            tool_calls,
        });
    }
    let next_seq = messages
        .iter()
        .map(|message| message.seq)
        .max()
        .unwrap_or(-1)
        + 1;
    Ok((history, next_seq))
}

/// Receives human-visible output while a turn runs.
///
/// The REPL uses [`PrintObserver`] for plain stdout; the TUI forwards these
/// calls into its transcript instead. Methods are no-ops by default so a
/// caller only has to implement what it cares about.
pub trait ChatObserver {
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
}

/// Preserves the CLI's existing output format and prints streamed text live.
#[derive(Default)]
pub struct PrintObserver {
    thinking_open: bool,
    assistant_open: bool,
}

impl PrintObserver {
    fn flush_stdout() {
        use std::io::Write;
        let _ = std::io::stdout().flush();
    }
}

impl ChatObserver for PrintObserver {
    fn thinking(&mut self, text: &str) {
        println!("\n[thinking]\n{}\n[/thinking]", text);
    }

    fn thinking_delta(&mut self, text: &str) {
        if !self.thinking_open {
            print!("\n[thinking]\n");
            self.thinking_open = true;
        }
        print!("{}", text);
        Self::flush_stdout();
    }

    fn thinking_end(&mut self) {
        if self.thinking_open {
            println!("\n[/thinking]");
            self.thinking_open = false;
        }
    }

    fn assistant(&mut self, text: &str) {
        println!("Assistant: {}", text);
    }

    fn assistant_delta(&mut self, text: &str) {
        if !self.assistant_open {
            print!("Assistant: ");
            self.assistant_open = true;
        }
        print!("{}", text);
        Self::flush_stdout();
    }

    fn assistant_end(&mut self) {
        if self.assistant_open {
            println!();
            self.assistant_open = false;
        }
    }

    fn tool_call(&mut self, name: &str, arguments: &str) {
        println!("\n-> {}({})", name, arguments);
    }

    fn tool_result(&mut self, _name: &str, text: &str, _is_error: bool) {
        println!("{}", text);
    }

    fn error(&mut self, text: &str) {
        eprintln!("{}", text);
    }

    fn warning(&mut self, text: &str) {
        eprintln!("warning: {}", text);
    }
}

/// Which blocks were already delivered through streaming deltas.
#[derive(Debug, Clone, Copy, Default)]
struct StreamedOutput {
    assistant: bool,
    reasoning: bool,
}

/// Sends one chat request and returns the assembled message plus which blocks
/// were already delivered through streaming deltas.
async fn send_request(
    chat_req: reqwest::RequestBuilder,
    stream: bool,
    thinking: bool,
    observer: &mut dyn ChatObserver,
) -> Result<(ChatResponseMessage, StreamedOutput), String> {
    let mut response = chat_req
        .send()
        .await
        .map_err(|error| format!("Failed to send chat request: {}", error))?;

    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(format!("HTTP error {}: {}", status, body));
    }

    let event_stream = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("text/event-stream"));

    if stream && event_stream {
        return read_stream(&mut response, thinking, observer).await;
    }

    // Servers that ignore `stream: true` still return ordinary JSON; parsing
    // the body keeps those providers working.
    let body = response
        .text()
        .await
        .map_err(|error| format!("Failed to read chat response: {}", error))?;
    let parsed = serde_json::from_str::<ChatResponse>(&body).map_err(|error| {
        format!(
            "Failed to parse JSON response: {}\nRaw body: {}",
            error, body
        )
    })?;
    let message = parsed
        .choices
        .into_iter()
        .next()
        .map(|choice| choice.message)
        .ok_or_else(|| "response has no choice".to_string())?;
    Ok((message, StreamedOutput::default()))
}

/// Reads an OpenAI-compatible SSE stream, forwarding deltas as they arrive and
/// accumulating the complete message for persistence/replay.
async fn read_stream(
    response: &mut reqwest::Response,
    thinking: bool,
    observer: &mut dyn ChatObserver,
) -> Result<(ChatResponseMessage, StreamedOutput), String> {
    let mut buffer: Vec<u8> = Vec::new();
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut tool_calls: Vec<ToolCall> = Vec::new();
    let mut streamed = false;
    let mut saw_reasoning = false;

    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("Failed while reading stream: {}", error))?
    {
        buffer.extend_from_slice(&chunk);
        while let Some(position) = buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = buffer.drain(..=position).collect();
            let line = String::from_utf8_lossy(&line);
            apply_stream_line(
                line.trim_end_matches(['\r', '\n']),
                thinking,
                &mut content,
                &mut reasoning,
                &mut tool_calls,
                &mut streamed,
                &mut saw_reasoning,
                observer,
            )?;
        }
    }

    // A compliant server terminates every event with a newline, but a final
    // unterminated line should still be processed.
    if !buffer.is_empty() {
        let line = String::from_utf8_lossy(&buffer);
        apply_stream_line(
            line.trim_end_matches(['\r', '\n']),
            thinking,
            &mut content,
            &mut reasoning,
            &mut tool_calls,
            &mut streamed,
            &mut saw_reasoning,
            observer,
        )?;
    }

    if saw_reasoning {
        observer.thinking_end();
    }
    if streamed {
        observer.assistant_end();
    }

    let mut final_calls = Vec::with_capacity(tool_calls.len());
    for (index, mut call) in tool_calls.into_iter().enumerate() {
        if call.id.is_empty() {
            call.id = format!("call_{}", index);
        }
        if call.type_field.is_empty() {
            call.type_field = "function".to_string();
        }
        final_calls.push(call);
    }

    Ok((
        ChatResponseMessage {
            content: (!content.is_empty()).then_some(content),
            tool_calls: final_calls,
            refusal: None,
            role: "assistant".to_string(),
            reasoning_content: (!reasoning.is_empty()).then_some(reasoning),
        },
        StreamedOutput {
            assistant: streamed,
            reasoning: saw_reasoning,
        },
    ))
}

#[allow(clippy::too_many_arguments)]
fn apply_stream_line(
    line: &str,
    thinking: bool,
    content: &mut String,
    reasoning: &mut String,
    tool_calls: &mut Vec<ToolCall>,
    streamed: &mut bool,
    saw_reasoning: &mut bool,
    observer: &mut dyn ChatObserver,
) -> Result<(), String> {
    if line.is_empty() || line.starts_with(':') {
        return Ok(());
    }
    let Some(data) = line.strip_prefix("data:") else {
        return Ok(());
    };
    let data = data.trim();
    if data.is_empty() || data == "[DONE]" {
        return Ok(());
    }

    let chunk: StreamChunk = serde_json::from_str(data).map_err(|error| {
        let preview: String = data.chars().take(200).collect();
        format!("Failed to parse stream chunk: {}\n{}", error, preview)
    })?;
    if let Some(error) = chunk.error {
        return Err(format!("Stream returned an error: {}", error));
    }

    for choice in chunk.choices {
        let delta = choice.delta;
        if let Some(reasoning_delta) = delta.reasoning_content.filter(|text| !text.is_empty()) {
            reasoning.push_str(&reasoning_delta);
            if thinking {
                *saw_reasoning = true;
                observer.thinking_delta(&reasoning_delta);
            }
        }
        if let Some(content_delta) = delta.content.filter(|text| !text.is_empty()) {
            content.push_str(&content_delta);
            *streamed = true;
            observer.assistant_delta(&content_delta);
        }
        for call in delta.tool_calls {
            while tool_calls.len() <= call.index {
                tool_calls.push(ToolCall {
                    id: String::new(),
                    type_field: "function".to_string(),
                    function: FunctionCall {
                        name: String::new(),
                        arguments: String::new(),
                    },
                });
            }
            let entry = &mut tool_calls[call.index];
            if let Some(id) = call.id.filter(|id| !id.is_empty()) {
                entry.id = id;
            }
            if let Some(kind) = call.type_field.filter(|kind| !kind.is_empty()) {
                entry.type_field = kind;
            }
            if let Some(function) = call.function {
                if let Some(name) = function.name {
                    entry.function.name.push_str(&name);
                }
                if let Some(arguments) = function.arguments {
                    entry.function.arguments.push_str(&arguments);
                }
            }
        }
    }

    Ok(())
}

/// Runs one user turn: sends the current history, executes any tool calls, and
/// appends every assistant/tool message to both `history` and the store.
///
/// The caller is responsible for appending the user message first. The function
/// reports thinking blocks, tool output, and the final assistant text through
/// `observer`; the REPL layer owns prompts and slash commands.
#[allow(clippy::too_many_arguments)]
pub async fn run_turn(
    client: &Client,
    session: &Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    observer: &mut dyn ChatObserver,
) -> Result<()> {
    let clean_base = session.base_url.trim_end_matches('/');
    let chat_url = format!("{}/chat/completions", clean_base);

    let api_tools: Vec<ApiTool> = tools()
        .iter()
        .map(|t| ApiTool {
            r#type: "function".to_string(),
            function: t.clone(),
        })
        .collect();

    'tool_round: loop {
        let payload = ChatRequest {
            model: session.model.clone(),
            messages: history.clone(),
            stream: options.stream,
            chat_template_kwargs: ThinkingKwargs {
                thinking: options.thinking,
            },
            tools: Some(api_tools.clone()),
            tool_choice: Some(options.tool_choice.clone()),
        };

        let mut chat_req = client.post(&chat_url).json(&payload);
        if !api_key.is_empty() {
            chat_req = chat_req.bearer_auth(api_key);
        }

        let (msg, streamed) =
            match send_request(chat_req, options.stream, options.thinking, observer).await {
                Ok(result) => result,
                Err(error) => {
                    observer.error(&error);
                    break 'tool_round;
                }
            };

        // Streaming already forwarded reasoning deltas; only non-streamed reasoning
        // needs the complete block reported here.
        if !streamed.reasoning
            && options.thinking
            && let Some(reasoning) = msg
                .reasoning_content
                .as_deref()
                .map(str::trim)
                .filter(|reasoning| !reasoning.is_empty())
        {
            observer.thinking(reasoning);
        }

        // Persist the assistant message exactly as it will be replayed.
        let tool_calls_json = if msg.tool_calls.is_empty() {
            None
        } else {
            Some(serde_json::to_string(&msg.tool_calls)?)
        };
        history.push(ChatMessage {
            role: msg.role,
            content: msg.content.clone(),
            tool_call_id: None,
            tool_calls: if msg.tool_calls.is_empty() {
                None
            } else {
                Some(msg.tool_calls.clone())
            },
        });
        store.append_message(
            &session.id,
            *next_seq,
            &NewMessage::assistant(
                msg.content.as_deref(),
                tool_calls_json.as_deref(),
                msg.reasoning_content.as_deref(),
            ),
        )?;
        *next_seq += 1;

        // Streamed content was already printed/appended as it arrived. For a
        // non-streamed response, show any content even when tool calls follow.
        if !streamed.assistant {
            match msg.content.as_deref().filter(|content| !content.is_empty()) {
                Some(content) => observer.assistant(content),
                None if msg.tool_calls.is_empty() => observer.assistant("(no content)"),
                None => {}
            }
        }

        if msg.tool_calls.is_empty() {
            break 'tool_round;
        }

        // Execute each tool call and feed results back
        for call in msg.tool_calls {
            observer.tool_call(&call.function.name, &call.function.arguments);
            let args: Value = serde_json::from_str(&call.function.arguments).unwrap_or(Value::Null);
            let tool_name = call.function.name.clone();
            // Run blocking tool work off the async worker so the UI can paint
            // the request while a slow command runs.
            let result =
                match tokio::task::spawn_blocking(move || execute_tool(&tool_name, &args)).await {
                    Ok(result) => result,
                    Err(error) => Err(format!("tool task failed: {}", error)),
                };
            let is_error = result.is_err();
            let result_str = match result {
                Ok(text) => format!("[tool result: {}]\n{}", call.function.name, text),
                Err(e) => format!("[tool error: {}]\n{}", call.function.name, e),
            };
            observer.tool_result(&call.function.name, &result_str, is_error);

            store.append_message(
                &session.id,
                *next_seq,
                &NewMessage::tool(&call.id, &call.function.name, &result_str, is_error),
            )?;
            *next_seq += 1;

            history.push(ChatMessage {
                role: "tool".to_string(),
                content: Some(result_str),
                tool_call_id: Some(call.id),
                tool_calls: None,
            });
        }
        // Loop again so the model sees the tool results
    }

    Ok(())
}

#[cfg(test)]
#[path = "../test/chat.rs"]
mod tests;
