//! One-shot, tool-less completion used for background work such as compaction.
//!
//! Unlike [`crate::run_turn`], this never calls tools and never persists
//! anything: it sends the given messages and returns the assistant text.
//! Compaction itself goes through [`crate::complete_responses`], which posts to
//! the Responses API; this stays for callers that already have a message list
//! (the TUI's agent-system-prompt generation).
//!
//! It **streams and reassembles**. A request that ends in one body would be
//! cheaper to decode, but a growing number of relays refuse non-streamed
//! requests outright — one answers `400 {"type":"upstream_error"}` with no
//! field to blame — and a one-shot has no user to ask for a retry. Streaming is
//! what the interactive turn already does, so the one-shots present the same
//! shape to the provider.
//!
//! It speaks whatever dialect the session is on. That is not a detail: this path
//! generates an agent's system prompt and (through `/dream` and `/memorize`'s
//! helper) reads a machine-shaped reply, so a session pointed at an Anthropic
//! endpoint that could not complete anything here would silently lose those
//! features.

use anyhow::{anyhow, Result};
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
/// It shares the chat turn's retry policy, including the attempt budget stored
/// on the session, so a `429` does not lose the work to a single attempt.
///
/// `cancel` interrupts a wait between attempts. An interactive caller holds a
/// token (`CancelToken::default()`); a background caller that already owns a
/// token should pass it rather than invent one.
///
/// `usage` receives the provider's token counts when it reports them, so this
/// path is not a free ride in `/cost`.
///
/// `format` is the schema a machine-readable reply must have; `None` for prose.
/// A provider that rejects the schema — an OpenAI-compatible gateway that does not
/// implement `response_format`, an older model — is **retried once without it**
/// rather than failing: a caller asking for JSON parses a fenced or bare JSON
/// answer already, so a degraded request is a degraded answer and not a lost one.
/// Failing instead would make `/dream` depend on the endpoint, which is exactly
/// the kind of provider-specific coupling the dialect seam exists to hide.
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
    // Tool-less by construction. Streamed because a relay can refuse a request
    // that asks for one body, and this one-shot has no user to retry it: the
    // streamer reassembles the deltas into the same string the caller wants. The
    // plan is rebuilt per wire and per schema, so a retry cannot re-send a body
    // built for another protocol.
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

    // Check the cache before sending. The key covers the dialect, the model, the
    // full message list *and the schema*, so identical requests return the cached
    // response without hitting the API — two dialects can never collide on one
    // key, and a request that asked for JSON is never answered with prose.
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
    let mut plan = send(active_wire, asked)
        .map_err(|failure| anyhow!(failure.message("chat request")))?;
    let mut attempt_stream = send_one(client, &*plan, active_wire, &options, cancel).await;

    if let (Err(failure), Some(_)) = (&attempt_stream, asked)
        && dialect::format_rejected(failure)
    {
        // The endpoint does not know the field. Ask again as plain prose; the
        // caller's parser is the fallback, and saying so beats failing.
        asked = None;
        plan =
            send(active_wire, asked).map_err(|failure| anyhow!(failure.message("chat request")))?;
        attempt_stream = send_one(client, &*plan, active_wire, &options, cancel).await;
    }
    // A gateway that retired `/chat/completions` expects `/responses`. The session
    // row cannot be written from here (this takes `&Session`), so the switch is
    // in-memory for this request and the *turn* path persists it; a one-shot that
    // runs first still succeeds instead of reporting a disabled endpoint.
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

    // Store the successful response in the cache for future identical requests.
    // A response that came back without the schema (the retry path) is *not*
    // cached under the schema's key — the next caller asking for JSON would then
    // be handed prose.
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
/// Both OpenAI shapes do (`POST {base}/responses`): the chat-completions dialect
/// has always used it for tool-less one-shots, and the Responses dialect *is* it.
/// Anthropic and Gemini have no equivalent, so [`crate::complete_responses`] falls
/// back to the dialect's own tool-less chat shape rather than guessing a URL — a
/// 404 from a guessed path reads as "the provider is down" instead of "that
/// endpoint does not exist".
pub(crate) fn has_responses_api(dialect: Dialect) -> bool {
    dialect.has_responses_endpoint()
}
