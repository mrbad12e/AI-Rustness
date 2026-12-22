//! Sending requests and decoding JSON or SSE responses.
//!
//! The transport is one retry loop shared by every dialect; only the *shapes* in
//! it differ. [`crate::dialect::Wire`] supplies the URL, the body, the credential
//! header, and two decoders (a whole JSON reply, and an SSE one), so the retry
//! policy, the silence bounds and the cancel handling cannot drift between
//! providers.

use std::time::Duration;

use chat_protocol::{ChatObserver, SessionOptions, TokenUsage, ToolCall};

use crate::cancel::CancelToken;
use crate::dialect::Wire;
use crate::retry::{Failure, retry_after_seconds, wait_before_retry};

/// The assistant reply, normalized out of whichever dialect produced it.
///
/// This is the one shape the rest of the crate reads: [`crate::run_turn`] persists
/// it, reports it, and turns its tool calls into tool results. Keeping it
/// dialect-neutral is what lets the three decoders share one tool loop.
#[derive(Debug)]
pub(crate) struct ChatResponseMessage {
    pub content: Option<String>,
    pub tool_calls: Vec<ToolCall>,
    pub role: String,
    pub reasoning_content: Option<String>,
}

/// Which blocks were already delivered through streaming deltas, and what the
/// provider said the request cost.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct StreamedOutput {
    pub(crate) assistant: bool,
    pub(crate) reasoning: bool,
    /// Provider-reported tokens, or `None` when it sent no `usage` object.
    pub(crate) usage: Option<TokenUsage>,
}

/// Render the full std::error::Error chain, including source errors.
fn describe_error(error: &(dyn std::error::Error + 'static)) -> String {
    let mut out = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        out.push_str(&format!("\n  caused by: {cause}"));
        source = cause.source();
    }
    out
}

/// Format a JSON value for display in an error message.
pub(crate) fn format_value(error: &serde_json::Value) -> String {
    match error {
        serde_json::Value::Null => "null".to_string(),
        serde_json::Value::Bool(b) => b.to_string(),
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::String(s) => {
            // Trim surrounding quotes for display
            s.trim_matches('"').to_string()
        }
        serde_json::Value::Array(arr) => {
            let items: Vec<String> = arr.iter().take(3).map(format_value).collect();
            if arr.len() > 3 {
                format!("[{}, ...]", items.join(", "))
            } else {
                format!("[{}]", items.join(", "))
            }
        }
        serde_json::Value::Object(obj) => {
            let keys: Vec<String> = obj.keys().take(3).cloned().collect();
            if obj.keys().len() > 3 {
                format!("{{{}, ...}}", keys.join(", "))
            } else {
                format!(
                    "{{{}}}",
                    keys.iter()
                        .map(|k| format!("{}: {}", k, format_value(&obj[k])))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
        }
    }
}

/// The three retry knobs one request runs under, read once from the session
/// options so no attempt re-derives them.
struct Attempt {
    /// How many attempts the budget allows.
    budget: usize,
    /// The longest wait a `Retry-After` may impose.
    max_wait: Option<Duration>,
    /// How long one attempt may go without hearing from the provider.
    timeout: Option<Duration>,
}

impl Attempt {
    fn new(options: &SessionOptions) -> Self {
        Self {
            budget: options.effective_retry_attempts(),
            max_wait: options
                .effective_retry_max_wait_secs()
                .map(Duration::from_secs),
            timeout: options
                .effective_request_timeout_secs()
                .map(Duration::from_secs),
        }
    }

    /// Waits before the next attempt, or reports the failure when there is no
    /// next one: `Some` to stop the loop (not retryable, budget spent, or the
    /// user cancelled during the wait), `None` to try again.
    async fn back_off(
        &self,
        failure: &Failure,
        number: usize,
        observer: &mut dyn ChatObserver,
        cancel: &CancelToken,
    ) -> Option<Failure> {
        if !failure.is_retryable() || number + 1 >= self.budget {
            return Some(failure.clone());
        }
        // The provider's own instruction wins over the schedule (it knows when
        // its window reopens); the schedule is only the fallback. A wait longer
        // than `max_wait` never reaches here — the call site stopped the turn.
        let delay = failure
            .wait()
            .map(|wait| self.max_wait.map_or(wait, |max| wait.min(max)))
            .unwrap_or_else(|| wait_before_retry(None, number, self.max_wait));
        observer.info(&format!(
            "{} — retrying in {}s (attempt {}/{})",
            failure.message("chat request"),
            delay.as_secs_f32().round() as u64,
            number + 1,
            self.budget
        ));
        if wait_or_cancel(delay, cancel).await {
            return Some(Failure::cancelled());
        }
        None
    }
}

/// Sends one chat request and returns the assembled message plus which blocks
/// were already delivered through streaming deltas.
///
/// The request is built by `build` rather than taken ready-made so it can be
/// re-issued on a retry: `RequestBuilder` cannot be cloned by this build of
/// reqwest (no `clone` feature), and rebuilding a small JSON body is cheaper
/// than widening the dependency's feature set for it. Retrying is why the
/// budget is a parameter at all: `options` carries the attempt count and the
/// `Retry-After` clamp (see `SessionOptions::effective_retry_attempts`).
///
/// `wire` is the dialect, used only to *decode* the reply: the caller already
/// built the request through the same value ([`Wire::plan`]/[`Wire::authorize`]),
/// so a retry cannot accidentally re-send an OpenAI body at an Anthropic endpoint
/// — the closure rebuilds from the same plan every time.
///
/// Only what can safely be repeated is repeated ([`Failure::is_retryable`]): a
/// connection failure, a timeout, `429`, and `5xx`. Once the response body has
/// started streaming, a failure is returned instead of retried — deltas for the
/// abandoned attempt were already forwarded to the observer, so a second attempt
/// would duplicate them in the transcript.
///
/// Every attempt is bounded twice, because the failure worth defending against is
/// silence rather than slowness: the response must *start* within
/// `request_timeout_secs`, and a stream must deliver its next chunk within the
/// same bound. Without either, a half-open connection hung the turn with no error
/// to retry and nothing to show — the worst outcome, since a `429` at least says
/// what happened.
///
/// A wait is interruptible: `cancel` is tested before and during every backoff
/// sleep. Without that, "retry a few more times" and "Esc stops the turn" would
/// be in direct conflict, because the turn only otherwise checks the token at
/// tool boundaries — so a wide budget would leave the user watching a frozen
/// screen with no way out.
pub(crate) async fn send_request<F>(
    build: F,
    wire: &dyn Wire,
    stream: bool,
    thinking: bool,
    observer: &mut dyn ChatObserver,
    options: &SessionOptions,
    cancel: &CancelToken,
) -> Result<(ChatResponseMessage, StreamedOutput), Failure>
where
    F: Fn() -> reqwest::RequestBuilder,
{
    let attempt = Attempt::new(options);
    let mut last_error = Failure::Connection {
        detail: "chat request failed".to_string(),
    };

    for number in 0..attempt.budget {
        let sent = match attempt.timeout {
            // Bounding `send` and not just the read is the point: a provider that
            // accepts the connection and then never answers is the case a
            // read-side timeout cannot catch.
            Some(limit) => match tokio::time::timeout(limit, build().send()).await {
                Ok(result) => result,
                Err(_) => {
                    last_error = Failure::Timeout {
                        detail: format!(
                            "no response within {}s (HARNESS_REQUEST_TIMEOUT_SECS)",
                            limit.as_secs()
                        ),
                    };
                    if let Some(done) = attempt
                        .back_off(&last_error, number, observer, cancel)
                        .await
                    {
                        return Err(done);
                    }
                    continue;
                }
            },
            None => build().send().await,
        };

        let response = match sent {
            Ok(response) => response,
            Err(error) => {
                last_error = Failure::from_transport(&error, describe_error(&error));
                if let Some(done) = attempt
                    .back_off(&last_error, number, observer, cancel)
                    .await
                {
                    return Err(done);
                }
                continue;
            }
        };

        let status = response.status();
        if !status.is_success() {
            let wait = retry_after_seconds(response.headers()).map(Duration::from_secs);
            let body = response.text().await.unwrap_or_default();
            last_error = Failure::from_status(status, body, wait);
            // The harness's patience, applied before the attempt budget: a provider
            // asking for longer than the clamp will not be ready inside this turn,
            // so four more attempts at `max_wait` each only hammer a window that is
            // still shut. Stopping is the honest answer and `advice()` explains it;
            // the failure stays `is_retryable`, so a delegation still reads it as
            // "trying later could work".
            if let Some(asked) = last_error.wait()
                && let Some(max) = attempt.max_wait
                && asked > max
            {
                observer.warning(&format!(
                    "the provider asked to wait {}s before retrying, longer than this \
                     session will wait ({}s)",
                    asked.as_secs(),
                    max.as_secs()
                ));
                return Err(last_error);
            }
            if let Some(done) = attempt
                .back_off(&last_error, number, observer, cancel)
                .await
            {
                return Err(done);
            }
            continue;
        }

        // A *successful* response can still carry a provider error in its stream —
        // gateways answer `200` and then send an SSE `error` event with a `5xx` inside.
        // That failure only becomes retryable when nothing has reached the user yet:
        // [`payload_failure`] classifies an in-stream server error as
        // [`Failure::ServerError`] only before the first delta, so a retry here cannot
        // duplicate output. Every other read failure is not retryable and `back_off`
        // stops the loop at once.
        match attempt
            .read(response, wire, stream, thinking, observer)
            .await
        {
            Ok(done) => return Ok(done),
            Err(failure) => {
                last_error = failure;
                if let Some(done) = attempt
                    .back_off(&last_error, number, observer, cancel)
                    .await
                {
                    return Err(done);
                }
                continue;
            }
        }
    }

    Err(last_error)
}

/// Sleeps for `delay`, returning `true` if the turn was cancelled meanwhile.
///
/// The sleep is cut short rather than merely followed by a check, so a 15s
/// `Retry-After` does not keep Esc waiting 15s.
async fn wait_or_cancel(delay: Duration, cancel: &CancelToken) -> bool {
    let deadline = tokio::time::Instant::now() + delay;
    while tokio::time::Instant::now() < deadline {
        if cancel.is_cancelled() {
            return true;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        // Poll the token often enough that a cancellation is felt promptly,
        // without busy-waiting on a long wait.
        tokio::time::sleep(remaining.min(CANCEL_POLL_INTERVAL)).await;
    }
    cancel.is_cancelled()
}

/// How often a waiting request re-checks the cancel token.
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Waits for `future` at most `limit`, turning a stall into a describable reason.
///
/// `Err` is the stall, with the number the user would change in it; `Ok` is the
/// future's own result. Bounding the *await* rather than the whole request is what
/// catches a provider that accepted the connection and then went quiet, which no
/// client-level timeout distinguishes from slow work.
async fn bounded<F, T>(
    limit: Option<Duration>,
    future: F,
) -> Result<Result<T, reqwest::Error>, String>
where
    F: std::future::Future<Output = Result<T, reqwest::Error>>,
{
    match limit {
        Some(limit) => match tokio::time::timeout(limit, future).await {
            Ok(result) => Ok(result),
            Err(_) => Err(format!(
                "the provider sent nothing for {}s (HARNESS_REQUEST_TIMEOUT_SECS)",
                limit.as_secs()
            )),
        },
        None => Ok(future.await),
    }
}

/// Decodes a successful response: SSE when the provider honoured `stream`, and
/// ordinary JSON when it did not.
impl Attempt {
    /// The timeout bounds *silence* through the read as well, not just through the
    /// send: a provider that answers `200`, streams two deltas and then stops
    /// sending is the same hang as one that never answers, and it is the one a
    /// user is most likely to mistake for "the model is still thinking".
    async fn read(
        &self,
        mut response: reqwest::Response,
        wire: &dyn Wire,
        stream: bool,
        thinking: bool,
        observer: &mut dyn ChatObserver,
    ) -> Result<(ChatResponseMessage, StreamedOutput), Failure> {
        let event_stream = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.contains("text/event-stream"));

        if stream && event_stream {
            return self
                .read_stream(&mut response, wire, thinking, observer)
                .await;
        }

        // Servers that ignore `stream: true` still return one ordinary JSON body;
        // parsing it keeps those providers working, and every dialect's decoder
        // handles its own shape.
        let body = self.read_body(response).await?;
        let (message, usage) = wire.decode(&body).map_err(|failure| {
            // A decode failure is the provider's answer, not the transport's, so it
            // is reported with the body it could not read.
            match failure {
                Failure::Malformed { detail } => Failure::malformed(format!(
                    "{detail}\nRaw body: {}",
                    clip_body_for_error(&body)
                )),
                other => other,
            }
        })?;
        Ok((
            message,
            StreamedOutput {
                usage,
                ..StreamedOutput::default()
            },
        ))
    }

    /// Reads a whole (non-streamed) body under the same silence bound.
    ///
    /// Takes the response by value because `Response::text` consumes it; the
    /// streaming path keeps the `&mut` borrow, and the two are alternative branches.
    async fn read_body(&self, response: reqwest::Response) -> Result<String, Failure> {
        bounded(self.timeout, response.text())
            .await
            .map_err(|detail| Failure::interrupted(detail, false))?
            .map_err(|error| {
                Failure::interrupted(
                    format!("Failed to read chat response: {}", describe_error(&error)),
                    false,
                )
            })
    }

    /// Reads an SSE stream, forwarding deltas as they arrive and accumulating the
    /// complete message for persistence and replay.
    ///
    /// The line splitting, the silence bound and the failure classification are
    /// shared; only the payload decoding is [`Wire::streamer`]'s. That split is
    /// deliberate: three copies of this loop would be three places for the
    /// cancellation and retry rules to drift.
    ///
    /// Every await on a chunk is bounded, so a stalled stream is reported as an
    /// interrupted reply instead of holding the turn forever. A failure here is
    /// *never* retried — the deltas already forwarded are the user's — which is
    /// why the classification carries `received_output` rather than just "it broke".
    async fn read_stream(
        &self,
        response: &mut reqwest::Response,
        wire: &dyn Wire,
        thinking: bool,
        observer: &mut dyn ChatObserver,
    ) -> Result<(ChatResponseMessage, StreamedOutput), Failure> {
        let mut streamer = wire.streamer(thinking, observer);
        let mut buffer: Vec<u8> = Vec::new();

        loop {
            let next = bounded(self.timeout, response.chunk()).await;
            let chunk = match next {
                Ok(Ok(chunk)) => chunk,
                // A stall or a transport failure mid-stream: retrying would
                // duplicate the deltas already shown, so it is reported with what
                // arrived.
                Ok(Err(error)) => {
                    return Err(Failure::interrupted(
                        describe_error(&error),
                        streamer.started(),
                    ));
                }
                Err(detail) => {
                    return Err(Failure::interrupted(detail, streamer.started()));
                }
            };
            let Some(chunk) = chunk else {
                // End of stream. A compliant server sent its terminator first; a
                // stream that just stops is treated the same way, because the two
                // are indistinguishable once the body is exhausted.
                break;
            };

            buffer.extend_from_slice(&chunk);
            while let Some(position) = buffer.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = buffer.drain(..=position).collect();
                if let Err(error) = apply_sse_line(&line, &mut *streamer) {
                    return Err(payload_failure(error, streamer.started()));
                }
            }
        }

        // A compliant server terminates every event with a newline, but a final
        // unterminated line should still be processed.
        if !buffer.is_empty() {
            let line = std::mem::take(&mut buffer);
            if let Err(error) = apply_sse_line(&line, &mut *streamer) {
                return Err(payload_failure(error, streamer.started()));
            }
        }

        Ok(streamer.finish())
    }
}

/// The longest body quoted in a decode failure.
///
/// The same rule the retry policy applies to an error response, applied here: a
/// provider that answers `200` with something unreadable is not worth a
/// transcript row, but the first few hundred characters are what makes it
/// diagnosable.
const ERROR_BODY_CHARS: usize = 500;

fn clip_body_for_error(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.chars().count() <= ERROR_BODY_CHARS {
        return trimmed.to_string();
    }
    let mut clipped: String = trimmed.chars().take(ERROR_BODY_CHARS).collect();
    clipped.push_str("… (body truncated)");
    clipped
}

/// Applies one SSE line to a dialect's streamer.
///
/// The framing is the same in all three dialects — `data: {json}` lines, `:`
/// comments, an optional `[DONE]` sentinel — so it is parsed once here. `event:`
/// lines are deliberately ignored: every payload in every dialect carries its own
/// `type`, and trusting the payload means a provider that omits or renames the
/// event name still decodes.
pub(crate) fn apply_sse_line(line: &[u8], streamer: &mut dyn Streamer) -> Result<(), PayloadError> {
    let line = String::from_utf8_lossy(line);
    let line = line.trim_end_matches(['\r', '\n']);
    if line.is_empty() || line.starts_with(':') {
        return Ok(());
    }
    let Some(data) = line.strip_prefix("data:") else {
        return Ok(());
    };
    let data = data.trim();
    if data.is_empty() || data == "[DONE]" {
        return Ok(());
    }
    streamer.payload(data)
}

/// Why a stream payload could not be folded in.
///
/// Two causes, kept apart because they want opposite answers: an unreadable payload
/// is the provider/harness mismatch nothing can retry, while a provider *error event*
/// may carry a status that says "try again". A `String` alone could not tell them
/// apart, which is how an in-stream `504` was reported as a permanent failure before
/// its first token ever arrived.
#[derive(Debug)]
pub(crate) enum PayloadError {
    /// Bytes that are not the dialect's shape: bad JSON, a chunk that is not a delta.
    Malformed(String),
    /// The provider's own error event, with the numeric status when it gave one.
    Provider { status: Option<u16>, body: String },
}

impl From<String> for PayloadError {
    fn from(detail: String) -> Self {
        PayloadError::Malformed(detail)
    }
}

/// The message a payload failure is reported as.
///
/// One spelling for both causes, so the three dialect tests that read the text of an
/// error event (`bad key`, `Overloaded`, `Quota exceeded`) keep working while the
/// classification stays available beside it.
impl std::fmt::Display for PayloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PayloadError::Malformed(detail) => f.write_str(detail),
            PayloadError::Provider {
                status: Some(code),
                body,
            } => write!(f, "Stream returned an error ({code}): {body}"),
            PayloadError::Provider { status: None, body } => {
                write!(f, "Stream returned an error: {body}")
            }
        }
    }
}

/// Turns a stream payload failure into the failure the retry policy reads.
///
/// The `started` flag is the whole safety argument for retrying: an error event that
/// arrives **before any delta** lost nothing, so a `429`/`5xx` is the same transient
/// failure the status line would have produced; once output has been forwarded, a
/// second attempt would duplicate it, so the identical event is reported as a
/// malformed stream instead.
pub(crate) fn payload_failure(error: PayloadError, started: bool) -> Failure {
    match error {
        PayloadError::Malformed(detail) => Failure::malformed(detail),
        PayloadError::Provider {
            status: Some(code),
            body,
        } if !started && (code == 429 || (500..600).contains(&code)) => {
            match reqwest::StatusCode::from_u16(code) {
                Ok(status) => Failure::from_status(status, body, None),
                Err(_) => Failure::malformed(format!("Stream returned an error ({code}): {body}")),
            }
        }
        PayloadError::Provider { status, body } => Failure::malformed(match status {
            Some(code) => format!("Stream returned an error ({code}): {body}"),
            None => format!("Stream returned an error: {body}"),
        }),
    }
}

/// The numeric status inside a provider's streamed error object, when it sent one.
///
/// Providers disagree on where it lives (`error.code` for Gemini, `error.status` for
/// gateways, a top-level `code` for some proxies), and the message alone is not enough
/// to distinguish "server broke" from "request was wrong". Only an integer counts: a
/// symbolic `overloaded_error` is not a status and is left to the message.
pub(crate) fn provider_status(value: &serde_json::Value) -> Option<u16> {
    fn as_status(value: &serde_json::Value) -> Option<u16> {
        value.as_u64().and_then(|code| u16::try_from(code).ok())
    }
    let error = value.get("error");
    error
        .and_then(|error| error.get("status"))
        .and_then(as_status)
        .or_else(|| {
            error
                .and_then(|error| error.get("code"))
                .and_then(as_status)
        })
        .or_else(|| value.get("status").and_then(as_status))
        .or_else(|| value.get("code").and_then(as_status))
}

/// One dialect's SSE decoder, fed one `data:` payload at a time.
///
/// Each implementation owns its own accumulation because the three providers
/// disagree about how a reply arrives: OpenAI streams tool-call *fragments* keyed
/// by index, Anthropic streams content *blocks* announced by a start event, and
/// Gemini sends whole `parts` in every chunk.
///
/// `Send` because the TUI drives a whole turn from a spawned task; the observer it
/// borrows is already `Send` (`ChatObserver: Send`), so this only rules out a
/// decoder that secretly holds an `Rc`.
pub(crate) trait Streamer: Send {
    /// Folds one payload in, forwarding text and reasoning deltas to the observer.
    fn payload(&mut self, data: &str) -> Result<(), PayloadError>;

    /// Whether anything has reached the user yet. A stream that died before this
    /// was true lost nothing and says so; one that died after it keeps its partial
    /// output instead of being retried.
    fn started(&self) -> bool;

    /// Closes the streamed blocks and turns what arrived into the reply.
    fn finish(self: Box<Self>) -> (ChatResponseMessage, StreamedOutput);
}

/// What one stream has produced so far, accumulated by every dialect.
#[derive(Default)]
pub(crate) struct Assembled {
    pub(crate) content: String,
    pub(crate) reasoning: String,
    pub(crate) tool_calls: Vec<ToolCall>,
    /// Whether any assistant delta arrived: a partial reply must never be silently
    /// merged with a retry.
    pub(crate) assistant: bool,
    pub(crate) saw_reasoning: bool,
    /// Provider-reported tokens, kept across chunks because the chunk carrying
    /// them may arrive before or after the last delta.
    pub(crate) usage: Option<TokenUsage>,
}

impl Assembled {
    /// Appends assistant text and forwards it.
    pub(crate) fn push_text(&mut self, text: &str, observer: &mut dyn ChatObserver) {
        if text.is_empty() {
            return;
        }
        self.content.push_str(text);
        self.assistant = true;
        observer.assistant_delta(text);
    }

    /// Appends a reasoning delta. `thinking` gates only *reporting*: the text is
    /// always kept, because the transcript persists it either way and a later
    /// `/cost` or resume should not depend on a display toggle.
    pub(crate) fn push_reasoning(
        &mut self,
        text: &str,
        thinking: bool,
        observer: &mut dyn ChatObserver,
    ) {
        if text.is_empty() {
            return;
        }
        self.reasoning.push_str(text);
        if thinking {
            self.saw_reasoning = true;
            observer.thinking_delta(text);
        }
    }

    /// Keeps the last reported counts, and only when they say something. A provider
    /// that repeats a running total per chunk must not have them summed, which is
    /// why this replaces.
    pub(crate) fn push_usage(&mut self, usage: TokenUsage) {
        if usage.is_reported() {
            let previous = self.usage.and_then(|counts| counts.reasoning);
            self.usage = Some(TokenUsage {
                reasoning: usage.reasoning.or(previous),
                ..usage
            });
        } else if usage.reasoning.is_some() {
            self.usage.get_or_insert_default().reasoning = usage.reasoning;
        }
    }

    /// The call at `index`, created blank if the provider has not introduced it.
    ///
    /// Positional because that is what all three dialects key their fragments by;
    /// [`finish`] fills in an id and a type for a call the provider left without
    /// one, rather than dropping work the model asked for.
    pub(crate) fn call_slot(&mut self, index: usize) -> &mut ToolCall {
        while self.tool_calls.len() <= index {
            self.tool_calls.push(ToolCall::function("", "", ""));
        }
        &mut self.tool_calls[index]
    }

    /// Closes the streamed blocks and builds the reply.
    pub(crate) fn finish(
        mut self,
        observer: &mut dyn ChatObserver,
    ) -> (ChatResponseMessage, StreamedOutput) {
        if self.saw_reasoning {
            observer.thinking_end();
        }
        if self.assistant {
            observer.assistant_end();
        }
        // A call with **no name** is not a call. A provider can reserve a slot and
        // never fill it — a truncated fragment, or an empty `tool_calls` entry — and
        // giving that phantom a positional id is what made it look executable: the
        // turn stored `unknown tool: `, and every later request replayed an empty
        // `function.name`, which providers reject with a 400 (`messages.N.
        // tool_calls.0.function.name ... expected a non-empty string`) that no retry
        // can fix. Dropping it loses no work, because nothing can run a nameless call.
        //
        // A call that omits only its id or type still did the work, so those are
        // filled in below rather than dropped.
        let tool_calls = std::mem::take(&mut self.tool_calls)
            .into_iter()
            .filter(|call| !call.function.name.trim().is_empty())
            .enumerate()
            .map(|(index, mut call)| {
                if call.id.is_empty() {
                    call.id = format!("call_{index}");
                }
                if call.type_field.is_empty() {
                    call.type_field = "function".to_string();
                }
                call
            })
            .collect();

        let content = std::mem::take(&mut self.content);
        let reasoning = std::mem::take(&mut self.reasoning);
        (
            ChatResponseMessage {
                content: (!content.is_empty()).then_some(content),
                tool_calls,
                role: "assistant".to_string(),
                reasoning_content: (!reasoning.is_empty()).then_some(reasoning),
            },
            StreamedOutput {
                assistant: self.assistant,
                reasoning: self.saw_reasoning,
                usage: self.usage,
            },
        )
    }
}

/// The pieces a dialect needs from a history message, extracted once so all three
/// converters agree about what an image part contains.
///
/// A part is a `data:` URL (see `chat_protocol::ContentPart::image`), which the
/// three APIs all want as `(mime type, base64 payload)` — two different field
/// names each, but one split.
pub(crate) fn split_data_url(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("data:")?;
    let (mime, payload) = rest.split_once(";base64,")?;
    if mime.is_empty() || payload.is_empty() {
        return None;
    }
    Some((mime, payload))
}
