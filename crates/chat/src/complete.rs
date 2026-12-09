//! One-shot, tool-less completion used for background work such as compaction.
//!
//! Unlike [`crate::run_turn`], this never streams, never calls tools, and never
//! persists anything: it sends the given messages and returns the assistant
//! text. Compaction itself goes through [`crate::complete_responses`], which
//! posts to the Responses API; this stays for callers that already have a
//! message list (the TUI's agent-system-prompt generation).

use anyhow::{anyhow, Result};
use chat_protocol::{ChatMessage, ChatObserver, SessionOptions, ThinkingKwargs};
use reqwest::Client;
use store::Session;

use crate::cancel::CancelToken;
use crate::stream::send_request;
use crate::wire::ChatRequest;

struct Silent;

impl ChatObserver for Silent {}

/// One-shot, tool-less request for background work (an agent's system prompt).
///
/// It shares the chat turn's retry policy, including the attempt budget stored
/// on the session, so a `429` does not lose the work to a single attempt.
///
/// `cancel` interrupts a wait between attempts. An interactive caller holds a
/// token (`CancelToken::default()`); a background caller that already owns a
/// token should pass it rather than invent one.
///
/// `usage` receives the provider's token counts when it reports them, so this
/// path is not a free ride in `/cost`.
pub async fn complete(
    client: &Client,
    session: &Session,
    api_key: &str,
    messages: &[ChatMessage],
    cancel: &CancelToken,
    usage: &mut Option<chat_protocol::TokenUsage>,
) -> Result<String> {
    let options = SessionOptions::from_json(&session.options_json).with_retry_overrides_from_env();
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

    // Check the cache before sending. The key covers the model and the full
    // message list, so identical requests return the cached response without
    // hitting the API.
    let messages_json = serde_json::to_string(messages).unwrap_or_default();
    let key = crate::cache::CacheKey::of(&session.model, &messages_json, "complete");
    if let Some((cached, cached_usage)) = crate::cache::get(&key) {
        *usage = cached_usage;
        return Ok(cached);
    }

    let (message, streamed) = send_request(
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
        &options,
        cancel,
    )
    .await
    .map_err(|failure| anyhow!(failure.message("chat request")))?;
    *usage = streamed.usage;
    let response = message
        .content
        .map(|content| content.trim().to_string())
        .filter(|content| !content.is_empty())
        .ok_or_else(|| anyhow!("the model returned an empty response"))?;

    // Store the successful response in the cache for future identical requests.
    crate::cache::insert(key, &response, streamed.usage);

    Ok(response)
}
