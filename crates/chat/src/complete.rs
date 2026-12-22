//! One-shot, tool-less completion used for background work such as compaction.
//!
//! Unlike [`crate::run_turn`], it never calls tools and never persists anything.
//! It speaks whatever dialect the session is on, since it generates an agent's
//! system prompt and serves `/dream` and `/memorize`.
//!
//! It **streams and reassembles**: relays increasingly refuse a non-streamed
//! request outright, and a one-shot has no user to ask for a retry.

use anyhow::{Result, anyhow};
use chat_protocol::{ChatMessage, ChatObserver, Dialect, ResponseFormat, SessionOptions};
use reqwest::Client;
use store::Session;

use crate::cancel::CancelToken;
use crate::dialect;
use crate::stream::send_request;

struct Silent;

impl ChatObserver for Silent {}

/// One-shot, tool-less request for background work (an agent's system prompt).
///
/// It shares the chat turn's retry policy, including the session's attempt budget
/// and any `cancel` between attempts, and reports the provider's token counts
/// through `usage`, so this path is not a free ride in `/cost`.
///
/// `format` is the schema a machine-readable reply must have; `None` for prose. A
/// provider that rejects the schema is **retried once without it**: a caller
/// asking for JSON already parses a fenced or bare answer, so a degraded request
/// is a degraded answer rather than a lost one.
#[allow(clippy::too_many_arguments)]
pub async fn complete(
    client: &Client,
    session: &Session,
    api_key: &str,
    messages: &[ChatMessage],
    format: Option<&ResponseFormat>,
    cancel: &CancelToken,
    usage: &mut Option<chat_protocol::TokenUsage>,
) -> Result<String> {
    let options = SessionOptions::from_json(&session.options_json).with_retry_overrides_from_env();
    let dialect = Dialect::parse(&session.dialect);
    let wire = dialect::wire_for(dialect);
    // Tool-less by construction, and streamed because a relay can refuse a
    // single-body request. The plan is rebuilt per wire and per schema, so a retry
    // cannot re-send a body built for another protocol.
    let send = |wire: &dyn dialect::Wire, format: Option<&ResponseFormat>| {
        dialect::dialect_plan(
            wire,
            &session.model,
            session.base_url.trim_end_matches('/'),
            messages,
            &SessionOptions {
                stream: true,
                thinking: false,
                ..options.clone()
            },
            // No tools: `complete` is the one-shot path, and offering declarations
            // here would invite a reply the caller cannot answer.
            &[],
            format,
            api_key,
        )
    };

    // The key covers the dialect, model, full message list and schema, so two
    // dialects can never collide and a JSON request is never answered with prose.
    let messages_json = serde_json::to_string(messages).unwrap_or_default();
    let format_key = format
        .map(ResponseFormat::cache_key)
        .unwrap_or_else(|| "text".to_string());
    let key = crate::cache::CacheKey::of(
        &session.model,
        &messages_json,
        &format!("complete-{}-{format_key}", dialect.as_str()),
    );
    if let Some((cached, cached_usage)) = crate::cache::get(&key) {
        *usage = cached_usage;
        return Ok(cached);
    }

    let mut asked = format;
    let mut active_wire = wire;
    let mut plan =
        send(active_wire, asked).map_err(|failure| anyhow!(failure.message("chat request")))?;
    let mut attempt_stream = send_one(client, &*plan, active_wire, &options, cancel).await;

    if let (Err(failure), Some(_)) = (&attempt_stream, asked)
        && dialect::format_rejected(failure)
    {
        // The endpoint does not know the field: ask again as plain prose and let
        // the caller's parser be the fallback.
        asked = None;
        plan =
            send(active_wire, asked).map_err(|failure| anyhow!(failure.message("chat request")))?;
        attempt_stream = send_one(client, &*plan, active_wire, &options, cancel).await;
    }
    // A gateway that retired `/chat/completions` expects `/responses`. The session
    // row cannot be written from here (this takes `&Session`), so the switch is
    // in-memory for this request and the turn path persists it.
    if let Some(next) = dialect.after_chat_completions_disabled()
        && let Err(failure) = &attempt_stream
        && dialect::chat_completions_disabled(failure)
    {
        active_wire = dialect::wire_for(next);
        plan =
            send(active_wire, asked).map_err(|failure| anyhow!(failure.message("chat request")))?;
        attempt_stream = send_one(client, &*plan, active_wire, &options, cancel).await;
    }
    let (message, streamed) =
        attempt_stream.map_err(|failure| anyhow!(failure.message("chat request")))?;
    *usage = streamed.usage;
    let response = message
        .content
        .map(|content| content.trim().to_string())
        .filter(|content| !content.is_empty())
        .ok_or_else(|| anyhow!("the model returned an empty response"))?;

    // A response that came back without the schema (the retry path) is *not*
    // cached under the schema's key: the next JSON caller would be handed prose.
    if asked == format {
        crate::cache::insert(key, &response, streamed.usage);
    }

    Ok(response)
}

/// Sends one planned request through the shared retry loop.
async fn send_one(
    client: &Client,
    plan: &dyn dialect::Plan,
    wire: &dyn dialect::Wire,
    options: &SessionOptions,
    cancel: &CancelToken,
) -> Result<
    (
        crate::stream::ChatResponseMessage,
        crate::stream::StreamedOutput,
    ),
    crate::retry::Failure,
> {
    send_request(
        || {
            let mut request = client
                .post(plan.url())
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .json(plan.body());
            request = plan.auth().apply(request);
            request
        },
        wire,
        true,
        false,
        &mut Silent,
        options,
        cancel,
    )
    .await
}

/// Whether a dialect has the OpenAI Responses API.
///
/// Anthropic and Gemini have no equivalent, so [`crate::complete_responses`] falls
/// back to the dialect's own tool-less chat shape rather than guessing a URL: a
/// 404 from a guessed path reads as "the provider is down".
pub(crate) fn has_responses_api(dialect: Dialect) -> bool {
    dialect.has_responses_endpoint()
}
