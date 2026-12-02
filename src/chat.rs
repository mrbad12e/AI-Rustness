use crate::store::{NewMessage, Session, StoredMessage, Store};
use crate::tools::{execute_tool, tools, ToolSpec};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;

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
pub fn history_from_stored(
    messages: &[StoredMessage],
) -> Result<(Vec<ChatMessage>, i64), Box<dyn std::error::Error>> {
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

const HISTORY_LIMIT: usize = 20;
const HISTORY_TEXT_LIMIT: usize = 400;

fn clip_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max.saturating_sub(1)).collect();
    clipped.push('…');
    clipped
}

/// Prints prior turns so a resumed session doesn't start blind. The model always
/// receives the full transcript; this is only the human-visible summary.
pub fn print_history(history: &[ChatMessage]) {
    let visible: Vec<&ChatMessage> = history
        .iter()
        .filter(|message| message.role != "system")
        .collect();
    if visible.is_empty() {
        return;
    }

    println!("\n--- previous messages ---");
    let start = visible.len().saturating_sub(HISTORY_LIMIT);
    if start > 0 {
        println!("... {} earlier messages omitted ...", start);
    }

    for message in &visible[start..] {
        match message.role.as_str() {
            "user" => println!(
                "You: {}",
                clip_chars(message.content.as_deref().unwrap_or(""), HISTORY_TEXT_LIMIT)
            ),
            "assistant" => {
                if let Some(calls) = &message.tool_calls {
                    for call in calls {
                        println!(
                            "Assistant -> {}({})",
                            call.function.name,
                            clip_chars(&call.function.arguments, 120)
                        );
                    }
                }
                if let Some(content) = message.content.as_deref().filter(|c| !c.trim().is_empty()) {
                    println!("Assistant: {}", clip_chars(content, HISTORY_TEXT_LIMIT));
                }
            }
            "tool" => {
                let content = message.content.as_deref().unwrap_or("");
                let mut lines = content.lines();
                let header = lines.next().unwrap_or("");
                let body = lines.find(|line| !line.trim().is_empty()).unwrap_or("");
                let body = clip_chars(body.trim(), 200);
                if body.is_empty() {
                    println!("  {}", header);
                } else {
                    println!("  {} {}", header, body);
                }
            }
            other => println!(
                "{}: {}",
                other,
                clip_chars(message.content.as_deref().unwrap_or(""), HISTORY_TEXT_LIMIT)
            ),
        }
    }
    println!("--- end of history ---\n");
}

fn handle_command(
    input: &str,
    options: &mut SessionOptions,
    store: &mut Store,
    session: &Session,
    history: &[ChatMessage],
) -> Result<(), Box<dyn std::error::Error>> {
    let mut parts = input.split_whitespace();
    match parts.next().unwrap_or("") {
        "/thinking" => {
            let desired = match parts.next() {
                None => !options.thinking,
                Some("on" | "true" | "1") => true,
                Some("off" | "false" | "0") => false,
                Some(other) => {
                    println!("Unknown value '{}'. Usage: /thinking [on|off]", other);
                    return Ok(());
                }
            };
            options.thinking = desired;
            store.update_options(&session.id, &options.to_json())?;
            println!("Thinking mode {}.", if desired { "ON" } else { "OFF" });
        }
        "/history" => print_history(history),
        "/help" => println!(
            "Commands: /thinking [on|off] (toggle extended thinking), /history (show recent turns), exit"
        ),
        other => println!("Unknown command '{}'. Try /help.", other),
    }
    Ok(())
}

pub async fn run_chat(
    client: &Client,
    session: &Session,
    api_key: &str,
    store: &mut Store,
    mut options: SessionOptions,
    mut history: Vec<ChatMessage>,
    mut next_seq: i64,
) -> Result<(), Box<dyn std::error::Error>> {
    let clean_base = session.base_url.trim_end_matches('/');
    let chat_url = format!("{}/chat/completions", clean_base);

    let api_tools: Vec<ApiTool> = tools()
        .iter()
        .map(|t| ApiTool {
            r#type: "function".to_string(),
            function: t.clone(),
        })
        .collect();

    print_history(&history);
    println!(
        "Chatting with model '{}' (session {}, thinking: {}, stream: {}, native tools: ON). Type 'exit' or /help.",
        session.model,
        session.id,
        if options.thinking { "ON" } else { "OFF" },
        if options.stream { "ON" } else { "OFF" }
    );

    loop {
        let user_msg = crate::prompt::prompt("\nYou: ")?;
        if user_msg.eq_ignore_ascii_case("exit") || user_msg.eq_ignore_ascii_case("/exit") {
            break;
        }
        if user_msg.trim().is_empty() {
            continue;
        }
        if user_msg.starts_with('/') {
            handle_command(&user_msg, &mut options, store, session, &history)?;
            continue;
        }

        history.push(ChatMessage {
            role: "user".to_string(),
            content: Some(user_msg.clone()),
            tool_call_id: None,
            tool_calls: None,
        });
        store.append_message(&session.id, next_seq, &NewMessage::user(&user_msg))?;
        next_seq += 1;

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
                        eprintln!("HTTP error {}: {}", status, body);
                        break 'tool_round;
                    }
                    match serde_json::from_str::<ChatResponse>(&body) {
                        Ok(chat_res) => chat_res.choices.into_iter().next().map(|c| c.message),
                        Err(e) => {
                            eprintln!("Failed to parse JSON response: {}\nRaw body: {}", e, body);
                            break 'tool_round;
                        }
                    }
                }
                Err(e) => {
                    eprintln!("Failed to send chat request: {}", e);
                    break 'tool_round;
                }
            };

            let Some(msg) = msg else {
                eprintln!("Assistant: (response has no choice)");
                break 'tool_round;
            };

            if options.thinking {
                if let Some(reasoning) = msg
                    .reasoning_content
                    .as_deref()
                    .map(str::trim)
                    .filter(|reasoning| !reasoning.is_empty())
                {
                    println!("\n[thinking]\n{}\n[/thinking]", reasoning);
                }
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
                next_seq,
                &NewMessage::assistant(
                    msg.content.as_deref(),
                    tool_calls_json.as_deref(),
                    msg.reasoning_content.as_deref(),
                ),
            )?;
            next_seq += 1;

            if msg.tool_calls.is_empty() {
                match &msg.content {
                    Some(c) if !c.is_empty() => println!("Assistant: {}", c),
                    _ => println!("Assistant: (no content)"),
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
                println!("{}", result_str);

                store.append_message(
                    &session.id,
                    next_seq,
                    &NewMessage::tool(&call.id, &call.function.name, &result_str, is_error),
                )?;
                next_seq += 1;

                history.push(ChatMessage {
                    role: "tool".to_string(),
                    content: Some(result_str),
                    tool_call_id: Some(call.id),
                    tool_calls: None,
                });
            }
            // Loop again so the model sees the tool results
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(seq: i64, role: &str, content: Option<&str>) -> StoredMessage {
        StoredMessage {
            seq,
            role: role.to_string(),
            content: content.map(str::to_string),
            reasoning_content: None,
            tool_calls_json: None,
            tool_call_id: None,
            tool_name: None,
            is_error: false,
        }
    }

    #[test]
    fn options_default_and_round_trip() {
        assert!(!SessionOptions::from_json("{}").thinking);
        assert!(!SessionOptions::from_json("not json").thinking);

        let enabled = SessionOptions::from_json(r#"{"thinking":true}"#);
        assert!(enabled.thinking);
        assert_eq!(enabled.tool_choice, "auto");
        assert!(!enabled.stream);

        let reparsed = SessionOptions::from_json(&enabled.to_json());
        assert!(reparsed.thinking);
        assert_eq!(reparsed.tool_choice, "auto");
    }

    #[test]
    fn stored_history_replays_tool_calls_and_drops_reasoning() {
        let calls = r#"[{"id":"c1","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"x\"}"}}]"#;

        let mut assistant = stored(2, "assistant", Some("checking"));
        assistant.tool_calls_json = Some(calls.to_string());
        assistant.reasoning_content = Some("hidden chain of thought".to_string());

        let messages = vec![
            stored(0, "system", Some("sys")),
            stored(1, "user", Some("hi")),
            assistant,
            StoredMessage {
                seq: 3,
                role: "tool".to_string(),
                content: Some("[tool result: read_file]\nok".to_string()),
                reasoning_content: None,
                tool_calls_json: None,
                tool_call_id: Some("c1".to_string()),
                tool_name: Some("read_file".to_string()),
                is_error: false,
            },
        ];

        let (history, next_seq) = history_from_stored(&messages).unwrap();
        assert_eq!(next_seq, 4);
        assert_eq!(history.len(), 4);
        assert_eq!(history[2].tool_calls.as_ref().unwrap()[0].id, "c1");
        assert_eq!(history[3].tool_call_id.as_deref(), Some("c1"));
        // ChatMessage has no reasoning field, so it cannot be replayed.
        assert_eq!(history[2].content.as_deref(), Some("checking"));
    }
}
