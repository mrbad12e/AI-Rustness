use reqwest::Client;
use serde::{Deserialize, Serialize};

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
    // Some endpoint/model use top-level enable_thinking flag
    pub enable_thinking: bool,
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

pub async fn run_chat(
    client: &Client,
    model_id: &str,
    base_url: &str,
    api_key: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let clean_base = base_url.trim_end_matches('/');
    let chat_url = format!("{}/chat/completions", clean_base);

    let mut history: Vec<ChatMessage> = Vec::new();

    println!(
        "Chatting with model '{}' (thinking: OFF, stream: OFF). Type 'exit' to quit.",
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

        let payload = ChatRequest {
            model: model_id.to_string(),
            messages: history.clone(),
            stream: false,
            chat_template_kwargs: ThinkingKwargs { thinking: false },
            enable_thinking: false,
        };

        let mut chat_req = client.post(&chat_url).json(&payload);
        if !api_key.is_empty() {
            chat_req = chat_req.bearer_auth(api_key);
        }

        // Send request; if a message errors, only print error and continue loop
        // instead of exiting the whole chat session.
        match chat_req.send().await {
            Ok(resp) => {
                let status = resp.status();
                let body = resp.text().await?;

                if !status.is_success() {
                    eprintln!("HTTP error {}: {}", status, body);
                    continue;
                }

                match serde_json::from_str::<ChatResponse>(&body) {
                    Ok(chat_res) => {
                        if let Some(choice) = chat_res.choices.first() {
                            let reply = choice.message.content.clone().unwrap_or_default();
                            if reply.is_empty() {
                                println!("Assistant: (no content)");
                            } else {
                                println!("Assistant: {}", reply);
                            }
                            history.push(ChatMessage {
                                role: "assistant".to_string(),
                                content: reply,
                            });
                        } else {
                            println!("Assistant: (response has no choice)");
                        }
                    }
                    Err(e) => {
                        eprintln!("Failed to parse JSON response: {}\nRaw body: {}", e, body);
                        continue;
                    }
                }
            }
            Err(e) => {
                eprintln!("Failed to send chat request: {}", e);
                continue;
            }
        }
    }

    Ok(())
}
