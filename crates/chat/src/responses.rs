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
//! The whole summarization prompt travels as one `input` string, and the request
//! is streamed: some relays refuse a non-streamed body with a generic
//! `400 upstream_error`, which no schema or field fallback can recover from. The
//! deltas are reassembled into the one string the caller wanted.
//!
//! No output cap is sent: providers disagree about whether
//! `max_output_tokens` is supported, and the reply is bounded afterwards by the
//! stored-summary limit ([`context::SUMMARY_MAX_CHARS`]) instead.

use anyhow::{Result, anyhow};
use chat_protocol::{ChatMessage, ChatObserver, ResponseFormat, Role, SessionOptions};
use reqwest::Client;
use serde::Serialize;
use serde_json::{Value, json};
use store::Session;

use crate::cancel::CancelToken;
use crate::retry::Failure;

/// Body of a Responses API request. Only the fields the endpoint needs are sent:
/// the model, the single `input` string, `stream`, and — when a caller asked for
/// a machine-readable answer — `text.format`.
///
/// `stream` is always `true`: some relays answer a non-streamed request with a
/// generic `400 upstream_error`, and a one-shot has no user to retry it. The
/// response is reassembled by the Responses streamer, so the caller still gets
/// one string.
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
    pub(crate) stream: bool,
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
///
/// Streamed, like every other request the harness sends. A relay that refuses a
/// non-streamed body cannot be worked around from here — the refusal carries no
/// field to correct, just `{"type":"upstream_error"}` — so the one-shot asks for
/// the shape every provider accepts and reassembles it with the same
/// [`crate::stream::send_request`] loop the turn uses.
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

    // Only on success: a failed attempt is retried, and its usage (if the
    // provider sent any) describes a request that produced nothing the user kept.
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
/// deltas to nobody, exactly as the turn does when its observer is silent.
struct Silent;

impl ChatObserver for Silent {}
