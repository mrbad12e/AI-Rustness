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
    // Tắt thinking cho các model hỗ trợ qua chat_template_kwargs (như DeepSeek / Qwen / NIM)
    pub chat_template_kwargs: ThinkingKwargs,
    // Một số endpoint/model dùng cờ enable_thinking ở top-level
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
        "Đang chat với model '{}' (thinking: OFF). Gõ 'exit' để thoát.",
        model_id
    );

    loop {
        let user_msg = crate::prompt::prompt("\nYou: ")?;
        if user_msg.eq_ignore_ascii_case("exit") || user_msg.is_empty() {
            break;
        }

        history.push(ChatMessage {
            role: "user".to_string(),
            content: user_msg,
        });

        let payload = ChatRequest {
            model: model_id.to_string(),
            messages: history.clone(),
            chat_template_kwargs: ThinkingKwargs { thinking: false },
            enable_thinking: false,
        };

        let mut chat_req = client.post(&chat_url).json(&payload);
        if !api_key.is_empty() {
            chat_req = chat_req.bearer_auth(api_key);
        }

        let chat_res: ChatResponse = chat_req.send().await?.error_for_status()?.json().await?;

        if let Some(choice) = chat_res.choices.first() {
            let reply = choice.message.content.clone().unwrap_or_default();
            println!("Assistant: {}", reply);
            history.push(ChatMessage {
                role: "assistant".to_string(),
                content: reply,
            });
        }
    }

    Ok(())
}
