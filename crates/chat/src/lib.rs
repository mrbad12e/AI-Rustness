//! Chat wire types and the native tool-calling turn loop.
//!
//! The crate owns the request/response shape and the assistant -> tools -> assistant
//! cycle, but not the UI: prompts, slash commands, and history rendering live in the
//! binary crate.

use anyhow::Result;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use store::{NewMessage, Session, StoredMessage, Store};
use tools::{execute_tool, tools, ToolSpec};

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
			stream: false,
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
    let next_seq = messages.iter().map(|message| message.seq).max().unwrap_or(-1) + 1;
    Ok((history, next_seq))
}

/// Receives human-visible output while a turn runs.
///
/// The REPL uses [`PrintObserver`] for plain stdout; the TUI forwards these
/// calls into its transcript instead. Methods are no-ops by default so a
/// caller only has to implement what it cares about.
pub trait ChatObserver {
    fn thinking(&mut self, _text: &str) {}
    fn assistant(&mut self, _text: &str) {}
    fn tool_result(&mut self, _name: &str, _text: &str, _is_error: bool) {}
    fn error(&mut self, _text: &str) {}
    fn warning(&mut self, _text: &str) {}
}

/// Preserves the CLI's existing output format.
pub struct PrintObserver;

impl ChatObserver for PrintObserver {
    fn thinking(&mut self, text: &str) {
        println!("\n[thinking]\n{}\n[/thinking]", text);
    }

    fn assistant(&mut self, text: &str) {
        println!("Assistant: {}", text);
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

        let msg = match chat_req.send().await {
            Ok(resp) => {
                let status = resp.status();
                let body = resp.text().await?;
                if !status.is_success() {
                    observer.error(&format!("HTTP error {}: {}", status, body));
                    break 'tool_round;
                }
                match serde_json::from_str::<ChatResponse>(&body) {
                    Ok(chat_res) => chat_res.choices.into_iter().next().map(|c| c.message),
                    Err(e) => {
                        observer.error(&format!(
                            "Failed to parse JSON response: {}\nRaw body: {}",
                            e, body
                        ));
                        break 'tool_round;
                    }
                }
            }
            Err(e) => {
                observer.error(&format!("Failed to send chat request: {}", e));
                break 'tool_round;
            }
        };

        let Some(msg) = msg else {
            observer.error("Assistant: (response has no choice)");
            break 'tool_round;
        };

        if options.thinking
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

        if msg.tool_calls.is_empty() {
            match &msg.content {
                Some(c) if !c.is_empty() => observer.assistant(c),
                _ => observer.assistant("(no content)"),
            }
            break 'tool_round;
        }

        // Execute each tool call and feed results back
        for call in msg.tool_calls {
            let args: Value = serde_json::from_str(&call.function.arguments).unwrap_or(Value::Null);
            let result = execute_tool(&call.function.name, &args);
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
