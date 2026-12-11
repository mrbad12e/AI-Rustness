//! One-shot, tool-less completion against the OpenAI-compatible Responses API.
//!
//! Compaction talks to `POST {base_url}/responses` instead of
//! `chat/completions`:
//!
//! ```text
//! POST https://{workspace}.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1/responses
//! {"model": "qwen4-max", "input": "..."}
//! ```
//!
//! The whole summarization prompt travels as one `input` string. No output cap
//! is sent: providers disagree about whether `max_output_tokens` is supported,
//! and the reply is bounded afterwards by the stored-summary limit
//! ([`context::SUMMARY_MAX_CHARS`]) instead.

use std::time::Duration;

use anyhow::{anyhow, Result};
use chat_protocol::{ChatMessage, ResponseFormat, Role, SessionOptions};
use reqwest::Client;
use serde::Serialize;
use serde_json::{json, Value};
use store::Session;

use crate::cancel::CancelToken;
use crate::retry::{retry_after_seconds, wait_before_retry, Failure};

/// Body of a Responses API request. Only the fields the endpoint needs are sent:
/// the model, the single `input` string, and — when a caller asked for a
/// machine-readable answer — `text.format`.
///
/// `max_output_tokens` is deliberately absent. Providers that implement the
/// Responses API do not agree on the parameter — some reject it outright, which
/// turns every `/compact` into a failed request — and omitting it lets each model
/// stop at its own output ceiling. The reply is still bounded on our side by
/// [`context::SUMMARY_MAX_CHARS`] before it is stored, so an unexpectedly long
/// answer cannot defeat the compaction it was asked to perform.
#[derive(Serialize)]
pub(crate) struct ResponsesRequest<'a> {
    pub(crate) model: &'a str,
    pub(crate) input: &'a str,
    /// `{"format": {"type": "json_schema", "name": …, "strict": …, "schema": …}}`.
    ///
    /// The Responses API moved the schema here from chat-completions'
    /// top-level `response_format`; it is *not* a rename of the same nesting, which
    /// is the trap. Absent for a prose request, so a compaction body is unchanged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) text: Option<Value>,
}

impl<'a> ResponsesRequest<'a> {
    /// The body for a prose request.
    pub(crate) fn text_only(model: &'a str, input: &'a str) -> Self {
        Self {
            model,
            input,
            text: None,
        }
    }

    /// The body for a request whose reply must follow `format`.
    pub(crate) fn with_format(model: &'a str, input: &'a str, format: &ResponseFormat) -> Self {
        Self {
            model,
            input,
            text: Some(json!({
                "format": {
                    "type": "json_schema",
                    "name": format.name(),
                    "strict": format.is_strict(),
                    "schema": format.schema(),
                }
            })),
        }
    }
}

/// Sends one Responses API request and returns the assistant text.
///
/// Retrying here matters more than it looks: this is the request `/compact`
/// spends a whole conversation summary on, and a single `429` used to discard
/// that work outright rather than wait a moment for it. The policy is the chat
/// turn's ([`crate::retry`]), including the session's attempt budget, and the
/// body is rebuilt per attempt so a retry cannot re-send a consumed one.
///
/// `usage` receives the provider's token counts when it reports them. It is an
/// out-parameter rather than a return value so every existing caller — which
/// only wants the text — keeps its signature: the one-shot paths that would
/// otherwise be free rides for `/cost` are precisely the ones a cost report is
/// wrong without.
pub async fn complete_responses(
    client: &Client,
    session: &Session,
    api_key: &str,
    input: &str,
    usage: &mut Option<chat_protocol::TokenUsage>,
) -> Result<String> {
    complete_responses_as(client, session, api_key, input, None, usage).await
}

/// [`complete_responses`], asking for a reply that follows `format`.
///
/// The schema is sent as `text.format`, which is where the Responses API keeps it
/// — not the chat-completions `response_format`. It is *the same type* the chat
/// path sends, so a caller writes its schema once and the dialect (or the endpoint)
/// decides how it is spelled.
///
/// Two fallbacks, both deliberate:
///
/// - A dialect with no `/responses` endpoint goes through [`crate::complete`],
///   which spells the schema in that provider's own vocabulary.
/// - An endpoint that answers `400` naming the format field is re-asked **once**
///   without it. `/dream` and `/memorize` already parse a fenced or bare JSON
///   answer, so the degraded request produces a usable answer where failing
///   would produce a broken feature on that provider only.
pub async fn complete_responses_as(
    client: &Client,
    session: &Session,
    api_key: &str,
    input: &str,
    format: Option<&ResponseFormat>,
    usage: &mut Option<chat_protocol::TokenUsage>,
) -> Result<String> {
    // The Responses API is an OpenAI invention. Anthropic's Messages API and
    // Gemini's `generateContent` have no `/responses` equivalent, so posting there
    // would produce a 404 that reads as "the provider is down" rather than "this
    // endpoint does not exist". Those dialects summarize through their own
    // tool-less shape instead, which is the same request `/dream` makes.
    if !crate::complete::has_responses_api(chat_protocol::Dialect::parse(&session.dialect)) {
        return crate::complete::complete(
            client,
            session,
            api_key,
            &[ChatMessage::new(Role::USER, input)],
            format,
            &CancelToken::default(),
            usage,
        )
        .await;
    }
    match send_responses(client, session, api_key, input, format, usage).await {
        Err(ResponsesError::Failure(failure)) if format.is_some() => {
            if !crate::dialect::format_rejected(&failure) {
                return Err(anyhow!(failure.message("responses request")));
            }
            // The endpoint does not speak `text.format`. Ask the same question in
            // plain prose; the caller's parser is the fallback.
            send_responses(client, session, api_key, input, None, usage)
                .await
                .map_err(ResponsesError::into_anyhow)
        }
        Err(error) => Err(error.into_anyhow()),
        Ok(text) => Ok(text),
    }
}

/// Why one Responses request failed.
///
/// The distinction exists for exactly one decision — whether the schema was
/// rejected, so whether asking again without it is worth a request. Reading it back
/// out of the message string would be a second parser of the same question.
enum ResponsesError {
    /// A status the retry policy classified.
    Failure(Failure),
    /// A `2xx` whose body could not be turned into an answer. Not a rejection, so
    /// never a reason to re-ask, and its message is already self-explanatory.
    Unreadable(anyhow::Error),
}

impl From<Failure> for ResponsesError {
    fn from(failure: Failure) -> Self {
        Self::Failure(failure)
    }
}

impl ResponsesError {
    /// The error as callers outside this module see it, in the historical text: a
    /// classified status reads as `HTTP error …`/`Failed to send responses request: …`,
    /// and an unreadable body keeps its own message.
    fn into_anyhow(self) -> anyhow::Error {
        match self {
            Self::Failure(failure) => anyhow!(failure.message("responses request")),
            Self::Unreadable(error) => error,
        }
    }
}

/// One Responses API request, with the shared retry policy.
async fn send_responses(
    client: &Client,
    session: &Session,
    api_key: &str,
    input: &str,
    format: Option<&ResponseFormat>,
    usage: &mut Option<chat_protocol::TokenUsage>,
) -> Result<String, ResponsesError> {
    let options = SessionOptions::from_json(&session.options_json).with_retry_overrides_from_env();
    let max_attempts = options.effective_retry_attempts();
    let max_wait = options
        .effective_retry_max_wait_secs()
        .map(Duration::from_secs);
    let attempt_timeout = options
        .effective_request_timeout_secs()
        .map(Duration::from_secs);
    let url = format!("{}/responses", session.base_url.trim_end_matches('/'));
    let payload = match format {
        Some(format) => ResponsesRequest::with_format(&session.model, input, format),
        None => ResponsesRequest::text_only(&session.model, input),
    };

    // Check the cache before sending. The key covers the model, the full input
    // string and the schema, so identical compaction/dream/memorize requests return
    // the cached response without hitting the API — and a prose request is never
    // answered with a schema-constrained one or vice versa.
    let format_key = format
        .map(ResponseFormat::cache_key)
        .unwrap_or_else(|| "text".to_string());
    let key = crate::cache::CacheKey::of(&session.model, input, &format!("responses-{format_key}"));
    if let Some((cached, cached_usage)) = crate::cache::get(&key) {
        *usage = cached_usage;
        return Ok(cached);
    }

    let mut last_error = Failure::Connection {
        detail: "responses request failed".to_string(),
    };
    for attempt in 0..max_attempts {
        let mut request = client.post(&url).json(&payload);
        if !api_key.is_empty() {
            request = request.bearer_auth(api_key);
        }

        // Compaction is a background job the user is waiting on, so the same
        // silence bound as a chat attempt applies: a hung summary is a frozen
        // `/compact`.
        let sent = match attempt_timeout {
            Some(limit) => match tokio::time::timeout(limit, request.send()).await {
                Ok(result) => result,
                Err(_) => {
                    last_error = Failure::Timeout {
                        detail: format!("no response within {}s", limit.as_secs()),
                    };
                    if attempt + 1 < max_attempts {
                        tokio::time::sleep(wait_before_retry(None, attempt, max_wait)).await;
                    }
                    continue;
                }
            },
            None => request.send().await,
        };

        let response = match sent {
            Ok(response) => response,
            Err(error) => {
                last_error = Failure::from_transport(&error, error.to_string());
                if attempt + 1 < max_attempts {
                    tokio::time::sleep(wait_before_retry(None, attempt, max_wait)).await;
                }
                continue;
            }
        };

        let status = response.status();
        let wait = retry_after_seconds(response.headers()).map(Duration::from_secs);
        // The body is read under the same bound: a provider that sends headers and
        // then stalls would otherwise hang here with no retry left to have.
        let body = match attempt_timeout {
            Some(limit) => match tokio::time::timeout(limit, response.text()).await {
                Ok(Ok(body)) => body,
                Ok(Err(error)) => {
                    last_error = Failure::interrupted(
                        format!("Failed to read responses body: {}", error),
                        false,
                    );
                    return Err(ResponsesError::Failure(last_error));
                }
                Err(_) => {
                    last_error = Failure::Timeout {
                        detail: format!("no body within {}s", limit.as_secs()),
                    };
                    if attempt + 1 < max_attempts {
                        tokio::time::sleep(wait_before_retry(None, attempt, max_wait)).await;
                    }
                    continue;
                }
            },
            None => response
                .text()
                .await
                .map_err(|error| {
                    ResponsesError::Unreadable(anyhow!(
                        "Failed to read responses body: {}",
                        error
                    ))
                })?,
        };
        if !status.is_success() {
            last_error = Failure::from_status(status, body, wait);
            // Same rule as the chat turn: a wait longer than this session will
            // honour means the window is shut for longer than the turn lasts.
            let too_long = last_error
                .wait()
                .zip(max_wait)
                .is_some_and(|(asked, max)| asked > max);
            if last_error.is_retryable() && !too_long && attempt + 1 < max_attempts {
                // The provider's own instruction wins; the schedule is the fallback.
                let delay = last_error
                    .wait()
                    .map(|asked| max_wait.map_or(asked, |max| asked.min(max)))
                    .unwrap_or_else(|| wait_before_retry(None, attempt, max_wait));
                tokio::time::sleep(delay).await;
                continue;
            }
            return Err(ResponsesError::Failure(last_error));
        }

        return match extract_text(&body) {
            Ok(text) => {
                // Only on success: a failed attempt is retried, and its usage (if
                // the provider sent any) describes a request that produced nothing
                // the user kept.
                let response_usage = extract_usage(&body);
                *usage = response_usage;
                // Store the successful response in the cache for future identical
                // requests.
                crate::cache::insert(key, &text, response_usage);
                Ok(text)
            }
            Err(error) => Err(ResponsesError::Unreadable(error)),
        };
    }

    Err(ResponsesError::Failure(last_error))
}

/// Pulls the token counts out of a Responses API body, if it reported any.
///
/// The Responses API puts them in a top-level `usage` object with the same two
/// keys as the chat-completions shape, so one reader serves both.
pub(crate) fn extract_usage(body: &str) -> Option<chat_protocol::TokenUsage> {
    let parsed: Value = serde_json::from_str(body).ok()?;
    let usage = parsed.get("usage")?;
    let count = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
    let reported = chat_protocol::TokenUsage::new(count("input_tokens"), count("output_tokens"));
    reported.is_reported().then_some(reported)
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