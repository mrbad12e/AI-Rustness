//! One-shot, tool-less completion against the OpenAI-compatible Responses API.
//!
//! Compaction talks to `POST {base_url}/responses` instead of
//! `chat/completions`:
//!
//! ```text
//! POST https://{workspace}.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1/responses
//! {"model": "qwen4-max", "input": "...", "max_output_tokens": 1024}
//! ```
//!
//! The whole summarization prompt travels as one `input` string and the reply
//! is capped by `max_output_tokens`, so a request can never grow past the
//! budget it is trying to free.

use std::time::Duration;

use anyhow::{anyhow, Result};
use chat_protocol::SessionOptions;
use context::SUMMARY_MAX_OUTPUT_TOKENS;
use reqwest::Client;
use serde::Serialize;
use serde_json::Value;
use store::Session;

use crate::retry::{is_retryable_status, retry_delay, wait_before_retry};

/// Body of a Responses API request. Only the three fields the endpoint needs
/// are sent: the model, the single `input` string, and the output cap.
#[derive(Serialize)]
pub(crate) struct ResponsesRequest<'a> {
    pub(crate) model: &'a str,
    pub(crate) input: &'a str,
    pub(crate) max_output_tokens: usize,
}

/// Sends one Responses API request and returns the assistant text.
///
/// Retrying here matters more than it looks: this is the request `/compact`
/// spends a whole conversation summary on, and a single `429` used to discard
/// that work outright rather than wait a moment for it. The policy is the chat
/// turn's ([`crate::retry`]), including the session's attempt budget, and the
/// body is rebuilt per attempt so a retry cannot re-send a consumed one.
pub async fn complete_responses(
    client: &Client,
    session: &Session,
    api_key: &str,
    input: &str,
) -> Result<String> {
    let options = SessionOptions::from_json(&session.options_json).with_retry_overrides_from_env();
    let max_attempts = options.effective_retry_attempts();
    let max_wait = Duration::from_secs(options.effective_retry_max_wait_secs());
    let url = format!("{}/responses", session.base_url.trim_end_matches('/'));
    let payload = ResponsesRequest {
        model: &session.model,
        input,
        max_output_tokens: SUMMARY_MAX_OUTPUT_TOKENS,
    };

    let mut last_error = anyhow!("responses request failed");
    for attempt in 0..max_attempts {
        let mut request = client.post(&url).json(&payload);
        if !api_key.is_empty() {
            request = request.bearer_auth(api_key);
        }

        let response = match request.send().await {
            Ok(response) => response,
            Err(error) => {
                last_error = anyhow!("Failed to send responses request: {}", error);
                if attempt + 1 < max_attempts {
                    tokio::time::sleep(retry_delay(attempt)).await;
                }
                continue;
            }
        };

        let status = response.status();
        let wait = wait_before_retry(Some(response.headers()), attempt, max_wait);
        let body = response
            .text()
            .await
            .map_err(|error| anyhow!("Failed to read responses body: {}", error))?;
        if !status.is_success() {
            last_error = anyhow!("HTTP error {}: {}", status, body);
            if is_retryable_status(status) && attempt + 1 < max_attempts {
                tokio::time::sleep(wait).await;
                continue;
            }
            return Err(last_error);
        }

        return extract_text(&body);
    }

    Err(last_error)
}

/// Pulls the assistant text out of a Responses API body.
///
/// Text normally lives in `output[].content[].text` for `output_text` parts, but
/// gateways also send a top-level `output_text` aggregate or fall back to the
/// chat-completions shape, so all three are accepted.
pub(crate) fn extract_text(body: &str) -> Result<String> {
    let parsed: Value = serde_json::from_str(body).map_err(|error| {
        anyhow!(
            "Failed to parse responses JSON: {}\nRaw body: {}",
            error,
            body
        )
    })?;

    if let Some(message) = parsed.get("error").and_then(error_message) {
        return Err(anyhow!("responses request failed: {}", message));
    }

    let text = output_items_text(&parsed)
        .or_else(|| parsed.get("output_text").and_then(flatten_text))
        .or_else(|| chat_completions_text(&parsed))
        .unwrap_or_default();
    let text = text.trim().to_string();
    if text.is_empty() {
        return Err(anyhow!(
            "the model returned an empty response\nRaw body: {}",
            body
        ));
    }
    Ok(text)
}

/// Concatenates every `output_text`/`text` part of the `output` array.
fn output_items_text(parsed: &Value) -> Option<String> {
    let items = parsed.get("output")?.as_array()?;
    let mut text = String::new();
    for item in items {
        let Some(contents) = item.get("content").and_then(Value::as_array) else {
            continue;
        };
        for content in contents {
            let kind = content.get("type").and_then(Value::as_str).unwrap_or("");
            if !matches!(kind, "output_text" | "text" | "") {
                continue;
            }
            if let Some(piece) = content.get("text").and_then(Value::as_str) {
                text.push_str(piece);
            } else if let Some(piece) = content.get("text").and_then(flatten_text) {
                text.push_str(&piece);
            }
        }
    }
    (!text.trim().is_empty()).then_some(text)
}

/// Text from `output_text`, which providers send as a string or as an array of
/// strings/parts.
fn flatten_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(parts) => {
            let mut text = String::new();
            for part in parts {
                if let Some(piece) = part.as_str() {
                    text.push_str(piece);
                } else if let Some(piece) = part.get("text").and_then(Value::as_str) {
                    text.push_str(piece);
                }
            }
            (!text.is_empty()).then_some(text)
        }
        _ => None,
    }
}

/// Fallback for providers that answer with the chat-completions shape.
fn chat_completions_text(parsed: &Value) -> Option<String> {
    parsed
        .get("choices")?
        .get(0)?
        .get("message")?
        .get("content")?
        .as_str()
        .map(str::to_string)
}

fn error_message(error: &Value) -> Option<String> {
    match error {
        Value::String(message) => Some(message.clone()),
        Value::Object(fields) => fields
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| fields.get("code").and_then(Value::as_str).map(str::to_string)),
        _ => None,
    }
}