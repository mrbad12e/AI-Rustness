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

fn system_prompt() -> String {
    String::from(
        "You are a helpful coding assistant with access to tools for reading, writing,\
        and editing files and running commands. Use the tools when they help answer\
        the user's request.",
    )
}

pub async fn run_chat(
    client: &Client,
    model_id: &str,
    base_url: &str,
    api_key: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let clean_base = base_url.trim_end_matches('/');
    let chat_url = format!("{}/chat/completions", clean_base);

    let api_tools: Vec<ApiTool> = tools()
        .iter()
        .map(|t| ApiTool {
            r#type: "function".to_string(),
            function: t.clone(),
        })
        .collect();

    let mut history: Vec<ChatMessage> = Vec::new();
    history.push(ChatMessage {
        role: "system".to_string(),
        content: Some(system_prompt()),
        tool_call_id: None,
        tool_calls: None,
    });

    println!(
        "Chatting with model '{}' (thinking: OFF, stream: OFF, native tools: ON). Type 'exit' to quit.",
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
            content: Some(user_msg.clone()),
            tool_call_id: None,
            tool_calls: None,
        });

        'tool_round: loop {
            let payload = ChatRequest {
                model: model_id.to_string(),
                messages: history.clone(),
                stream: false,
                chat_template_kwargs: ThinkingKwargs { thinking: false },
                tools: Some(api_tools.clone()),
                tool_choice: Some("auto".to_string()),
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

            // Store assistant message in history (with tool_calls if any)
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
                let result_str = match result {
                    Ok(text) => format!("[tool result: {}]\n{}", call.function.name, text),
                    Err(e) => format!("[tool error: {}]\n{}", call.function.name, e),
                };
                println!("{}", result_str);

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
