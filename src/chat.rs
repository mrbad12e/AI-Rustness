use crate::sandbox::run_command;
use crate::tools::{execute_tool, TOOLS};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Serialize)]
pub struct ThinkingKwargs {
	pub thinking: bool,
}

#[derive(Serialize, Clone)]
pub struct ChatMessage {
	pub role: String,
	pub content: String,
}

#[derive(Serialize)]
pub struct ChatRequest {
	pub model: String,
	pub messages: Vec<ChatMessage>,
	// Disable streaming to receive a single JSON object (easier to handle for simple harness)
	pub stream: bool,
	// Disable thinking for models that support it via chat_template_kwargs (like DeepSeek / Qwen / NIM)
	pub chat_template_kwargs: ThinkingKwargs,
}

#[derive(Deserialize)]
pub struct ChatResponseMessage {
	pub content: Option<String>,
}

#[derive(Deserialize)]
pub struct ChatChoice {
	pub message: ChatResponseMessage,
}

#[derive(Deserialize)]
pub struct ChatResponse {
	pub choices: Vec<ChatChoice>,
}

/// Tool-call wrapper emitted by the model: `<tool_call> { ... } </tool_call>`
const TOOL_CALL_START: &str = "<tool_call>";
const TOOL_CALL_END: &str = "</tool_call>";

fn system_prompt_with_tools() -> String {
	let mut s = String::from(
		"You are a helpful coding assistant with access to the following tools.\n\
		When you want to use a tool, output exactly one tool call block like:\n\
        <tool_call>\n{\"name\": \"read_file\", \"arguments\": {\"path\": \"src/main.rs\"}}\n</tool_call>\n\
		After a tool result is returned, continue working or give your final answer.\n\
		Available tools:\n",
	);
	for tool in TOOLS {
		s.push_str(&format!(
			"- {}: {}\n  Parameters: {}\n",
			tool.name, tool.description, tool.parameters
		));
	}
	s
}

/// Extract all `<tool_call> ... </tool_call>` JSON tool-call blocks from the model's response.
fn extract_tool_calls(content: &str) -> Vec<Value> {
	let mut calls = Vec::new();
	let mut remaining = content;
	while let Some(start) = remaining.find(TOOL_CALL_START) {
		let after = &remaining[start + TOOL_CALL_START.len()..];
		if let Some(end) = after.find(TOOL_CALL_END) {
			let body = &after[..end];
			if let Ok(call) = serde_json::from_str::<Value>(body) {
				calls.push(call);
			}
			remaining = &after[end + TOOL_CALL_END.len()..];
		} else {
			break;
		}
	}
	calls
}

pub async fn run_chat(
	client: &Client,
	model_id: &str,
	base_url: &str,
	api_key: &str,
) -> Result<(), Box<dyn std::error::Error>> {
	let clean_base = base_url.trim_end_matches('/');
	let chat_url = format!("{}/chat/completions", clean_base);

	let mut history: Vec<ChatMessage> = Vec::new();
	history.push(ChatMessage {
		role: "system".to_string(),
		content: system_prompt_with_tools(),
	});

	println!(
		"Chatting with model '{}' (thinking: OFF, stream: OFF, tools: ON). Type 'exit' to quit.",
		model_id
	);

	loop {
		let user_msg = crate::prompt::prompt("\nYou: ")?;
		if user_msg.eq_ignore_ascii_case("exit") {
			break;
		}
		if user_msg.trim().is_empty() {
			continue;
		}

		history.push(ChatMessage {
			role: "user".to_string(),
			content: user_msg.clone(),
		});

		// Tool-use round: keep sending until the model stops requesting tools.
		'tool_round: loop {
			let payload = ChatRequest {
				model: model_id.to_string(),
				messages: history.clone(),
				stream: false,
				chat_template_kwargs: ThinkingKwargs { thinking: false },
			};

			let mut chat_req = client.post(&chat_url).json(&payload);
			if !api_key.is_empty() {
				chat_req = chat_req.bearer_auth(api_key);
			}

			let reply = match chat_req.send().await {
				Ok(resp) => {
					let status = resp.status();
					let body = resp.text().await?;

					if !status.is_success() {
						eprintln!("HTTP error {}: {}", status, body);
						break 'tool_round;
					}

					match serde_json::from_str::<ChatResponse>(&body) {
						Ok(chat_res) => {
							if let Some(choice) = chat_res.choices.first() {
								choice.message.content.clone().unwrap_or_default()
							} else {
								eprintln!("Assistant: (response has no choice)");
								break 'tool_round;
							}
						}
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

			history.push(ChatMessage {
				role: "assistant".to_string(),
				content: reply.clone(),
			});

			let tool_calls = extract_tool_calls(&reply);
			if tool_calls.is_empty() {
				if reply.is_empty() {
					println!("Assistant: (no content)");
				} else {
					println!("Assistant: {}", reply);
				}
				break 'tool_round;
			}

			for call in tool_calls {
				let name = call
					.get("name")
					.and_then(Value::as_str)
					.unwrap_or("")
					.to_string();
				let arguments = call.get("arguments").cloned().unwrap_or(Value::Null);

				let result = execute_tool(&name, &arguments);
				let result_str = match result {
					Ok(text) => format!("[tool result: {}]\n{}", name, text),
					Err(e) => format!("[tool error: {}]\n{}", name, e),
				};
				println!("{}", result_str);

				history.push(ChatMessage {
					role: "user".to_string(),
					content: result_str,
				});
			}
			// Loop again so the model sees the tool results.
		}
	}

	Ok(())
}
