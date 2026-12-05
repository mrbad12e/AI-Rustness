//! One-shot, tool-less completion used for background work such as compaction.
//!
//! Unlike [`crate::run_turn`], this never streams, never calls tools, and never
//! persists anything: it sends the given messages and returns the assistant
//! text. Compaction itself goes through [`crate::complete_responses`], which
//! posts to the Responses API; this stays for callers that already have a
//! message list (the TUI's agent-system-prompt generation).

use anyhow::{anyhow, Result};
use chat_protocol::{ChatMessage, ChatObserver, ThinkingKwargs};
use reqwest::Client;
use store::Session;

use crate::stream::send_request;
use crate::wire::ChatRequest;

struct Silent;

impl ChatObserver for Silent {}

pub async fn complete(
    client: &Client,
    session: &Session,
    api_key: &str,
    messages: &[ChatMessage],
) -> Result<String> {
    let chat_url = format!(
        "{}/chat/completions",
        session.base_url.trim_end_matches('/')
    );
    let payload = ChatRequest {
        model: session.model.clone(),
        messages: messages.to_vec(),
        stream: false,
        chat_template_kwargs: ThinkingKwargs { thinking: false },
        tools: None,
        tool_choice: None,
    };

    let (message, _) = send_request(
        || {
            let mut request = client.post(&chat_url).json(&payload);
            if !api_key.is_empty() {
                request = request.bearer_auth(api_key);
            }
            request
        },
        false,
        false,
        &mut Silent,
    )
    .await
    .map_err(|error| anyhow!(error))?;
    message
        .content
        .map(|content| content.trim().to_string())
        .filter(|content| !content.is_empty())
        .ok_or_else(|| anyhow!("the model returned an empty response"))
}
