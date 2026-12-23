//! One-shot, tool-less completion against the OpenAI-compatible Responses API.
//!
//! Compaction posts to `{base_url}/responses` with the whole summarization prompt
//! as one `input` string. The request is streamed (some relays refuse a
//! non-streamed body) and the deltas reassembled into the one string the caller
//! wanted. No output cap is sent: providers disagree about `max_output_tokens`,
//! and the reply is bounded afterwards by [`context::SUMMARY_MAX_CHARS`].

use anyhow::{Result, anyhow};
use chat_protocol::{ChatMessage, ChatObserver, ResponseFormat, Role, SessionOptions};
use reqwest::Client;
use serde::Serialize;
use serde_json::{Value, json};
use store::Session;

use crate::cancel::CancelToken;
use crate::retry::Failure;

/// Body of a Responses API request: the model, the single `input` string, `stream`,
/// and — when a caller asked for a machine-readable answer — `text.format`.
///
/// `stream` is always `true`, and `max_output_tokens` is deliberately absent: some
/// providers reject it outright, which would turn every `/compact` into a failed
/// request. The reply is bounded on our side instead, before it is stored.
#[derive(Serialize)]
pub(crate) struct ResponsesRequest<'a> {
    pub(crate) model: &'a str,
    pub(crate) input: &'a str,
    pub(crate) stream: bool,
    /// `{"format": {"type": "json_schema", "name": …, "strict": …, "schema": …}}`.
    ///
    /// The Responses API keeps the schema here, not in chat-completions'
    /// top-level `response_format`; it is *not* a rename of the same nesting.
    /// Absent for a prose request, so a compaction body is unchanged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) text: Option<Value>,
}

impl<'a> ResponsesRequest<'a> {
    /// The body for a prose request.
    pub(crate) fn text_only(model: &'a str, input: &'a str) -> Self {
        Self {
            model,
            input,
            stream: true,
            text: None,
        }
    }

    /// The body for a request whose reply must follow `format`.
    pub(crate) fn with_format(model: &'a str, input: &'a str, format: &ResponseFormat) -> Self {
        Self {
            model,
            input,
            stream: true,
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
/// The policy is the chat turn's ([`crate::retry`]), including the session's
/// attempt budget, and the body is rebuilt per attempt so a retry cannot re-send a
/// consumed one. `usage` is an out-parameter so callers that only want the text
/// keep their signature.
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
/// The schema is sent as `text.format`, where the Responses API keeps it. It is
/// *the same type* the chat path sends, so a caller writes its schema once and the
/// dialect decides how it is spelled.
///
/// Two deliberate fallbacks: a dialect with no `/responses` endpoint goes through
/// [`crate::complete`], and an endpoint that answers `400` naming the format field
/// is re-asked **once** without it (the callers already parse a fenced or bare
/// JSON answer).
pub async fn complete_responses_as(
    client: &Client,
    session: &Session,
    api_key: &str,
    input: &str,
    format: Option<&ResponseFormat>,
    usage: &mut Option<chat_protocol::TokenUsage>,
) -> Result<String> {
    // Anthropic and Gemini have no `/responses` equivalent, so posting there would
    // produce a 404 that reads as "the provider is down". Those dialects summarize
    // through their own tool-less shape instead.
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

/// Why one Responses request failed: the only decision it serves is whether the
/// schema was rejected, so whether asking again without it is worth a request.
enum ResponsesError {
    /// A status the retry policy classified.
    Failure(Failure),
    /// A `2xx` whose body could not be turned into an answer, so never a reason to
    /// re-ask.
    Unreadable(anyhow::Error),
}

impl From<Failure> for ResponsesError {
    fn from(failure: Failure) -> Self {
        Self::Failure(failure)
    }
}

impl ResponsesError {
    /// The error as callers outside this module see it: a classified status reads
    /// as `HTTP error …`, an unreadable body keeps its own message.
    fn into_anyhow(self) -> anyhow::Error {
        match self {
            Self::Failure(failure) => anyhow!(failure.message("responses request")),
            Self::Unreadable(error) => error,
        }
    }
}

/// One Responses API request, with the shared retry policy. Streamed like every
/// other request the harness sends, since a relay's refusal to stream carries no
/// field to correct.
async fn send_responses(
    client: &Client,
    session: &Session,
    api_key: &str,
    input: &str,
    format: Option<&ResponseFormat>,
    usage: &mut Option<chat_protocol::TokenUsage>,
) -> Result<String, ResponsesError> {
    let options = SessionOptions::from_json(&session.options_json).with_retry_overrides_from_env();
    let url = format!("{}/responses", session.base_url.trim_end_matches('/'));
    let payload = match format {
        Some(format) => ResponsesRequest::with_format(&session.model, input, format),
        None => ResponsesRequest::text_only(&session.model, input),
    };

    // The key covers the model, the full input string and the schema, so a prose
    // request is never answered with a schema-constrained one or vice versa.
    let format_key = format
        .map(ResponseFormat::cache_key)
        .unwrap_or_else(|| "text".to_string());
    let key = crate::cache::CacheKey::of(&session.model, input, &format!("responses-{format_key}"));
    if let Some((cached, cached_usage)) = crate::cache::get(&key) {
        *usage = cached_usage;
        return Ok(cached);
    }

    let wire = crate::dialect::wire_for(chat_protocol::Dialect::Responses);
    let mut silent = Silent;
    let (message, streamed) = crate::stream::send_request(
        || {
            let mut request = client.post(&url).json(&payload);
            if !api_key.is_empty() {
                request = request.bearer_auth(api_key);
            }
            request
        },
        wire,
        true,
        false,
        &mut silent,
        &options,
        &CancelToken::default(),
    )
    .await
    .map_err(ResponsesError::Failure)?;

    // Only on success: a failed attempt is retried, and its usage describes a
    // request that produced nothing the user kept.
    *usage = streamed.usage;
    let text = message
        .content
        .map(|content| content.trim().to_string())
        .filter(|content| !content.is_empty())
        .ok_or_else(|| {
            ResponsesError::Unreadable(anyhow!("the model returned an empty response"))
        })?;
    // Store the successful response in the cache for future identical requests.
    crate::cache::insert(key, &text, streamed.usage);
    Ok(text)
}

/// A [`ChatObserver`] for a path nobody is watching: a streamed one-shot forwards
/// deltas to nobody.
struct Silent;

impl ChatObserver for Silent {}
