//! Sending requests and decoding JSON or SSE responses.

use std::time::Duration;

use chat_protocol::{ChatObserver, SessionOptions, TokenUsage, ToolCall};

use crate::cancel::CancelToken;
use crate::retry::{retry_after_seconds, wait_before_retry, Failure};
use crate::wire::{ChatResponse, ChatResponseMessage, StreamChunk, StreamToolCall};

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
fn format_value(error: &serde_json::Value) -> String {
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

        return attempt.read(response, stream, thinking, observer).await;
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
            return self.read_stream(&mut response, thinking, observer).await;
        }

        // Servers that ignore `stream: true` still return ordinary JSON; parsing
        // the body keeps those providers working.
        let body = self.read_body(response).await?;
        let parsed = serde_json::from_str::<ChatResponse>(&body).map_err(|error| {
            Failure::malformed(format!(
                "Failed to parse JSON response: {}\nRaw body: {}",
                describe_error(&error),
                body
            ))
        })?;
        let message = parsed
            .choices
            .into_iter()
            .next()
            .map(|choice| choice.message)
            .ok_or_else(|| Failure::malformed("response has no choice"))?;
        Ok((
            message,
            StreamedOutput {
                usage: parsed.usage.map(|usage| usage.to_usage()),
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

    /// Reads an OpenAI-compatible SSE stream, forwarding deltas as they arrive and
    /// accumulating the complete message for persistence and replay.
    ///
    /// Every await on a chunk is bounded, so a stalled stream is reported as an
    /// interrupted reply instead of holding the turn forever. A failure here is
    /// *never* retried — the deltas already forwarded are the user's — which is
    /// why the classification carries `received_output` rather than just "it broke".
    async fn read_stream(
        &self,
        response: &mut reqwest::Response,
        thinking: bool,
        observer: &mut dyn ChatObserver,
    ) -> Result<(ChatResponseMessage, StreamedOutput), Failure> {
        let mut reader = StreamReader {
            buffer: Vec::new(),
            assembled: Assembled::default(),
            thinking,
            observer,
        };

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
                        reader.assembled.streamed(),
                    ));
                }
                Err(detail) => {
                    return Err(Failure::interrupted(detail, reader.assembled.streamed()));
                }
            };
            let Some(chunk) = chunk else {
                // End of stream. A compliant server sent `[DONE]` first; a stream
                // that just stops is treated the same way, because the two are
                // indistinguishable once the body is exhausted.
                break;
            };

            reader.buffer.extend_from_slice(&chunk);
            while let Some(position) = reader.buffer.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = reader.buffer.drain(..=position).collect();
                reader.apply_line(&line).map_err(Failure::malformed)?;
            }
        }

        // A compliant server terminates every event with a newline, but a final
        // unterminated line should still be processed.
        if !reader.buffer.is_empty() {
            let line = std::mem::take(&mut reader.buffer);
            reader.apply_line(&line).map_err(Failure::malformed)?;
        }

        Ok(reader.finish())
    }
}

/// What one stream has produced so far.
#[derive(Default)]
pub(crate) struct Assembled {
    pub(crate) content: String,
    pub(crate) reasoning: String,
    pub(crate) tool_calls: Vec<ToolCall>,
    /// Whether any assistant or reasoning delta arrived: a partial reply must
    /// never be silently merged with a retry.
    pub(crate) assistant: bool,
    pub(crate) saw_reasoning: bool,
    /// Provider-reported tokens, kept across chunks because the chunk carrying
    /// them may arrive before or after the last delta.
    pub(crate) usage: Option<TokenUsage>,
}

impl Assembled {
    fn streamed(&self) -> bool {
        self.assistant || self.saw_reasoning
    }
}

/// One SSE stream being decoded line by line, forwarding deltas as they arrive.
pub(crate) struct StreamReader<'a> {
    pub(crate) buffer: Vec<u8>,
    pub(crate) assembled: Assembled,
    pub(crate) thinking: bool,
    pub(crate) observer: &'a mut dyn ChatObserver,
}

impl StreamReader<'_> {
    /// Applies one SSE line. A line that will not parse is the provider's fault,
    /// and retrying the same bytes cannot fix it.
    pub(crate) fn apply_line(&mut self, line: &[u8]) -> Result<(), String> {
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

        let chunk: StreamChunk = serde_json::from_str(data).map_err(|error| {
            let preview: String = data.chars().take(200).collect();
            format!(
                "Failed to parse stream chunk: {}\n{preview}",
                describe_error(&error)
            )
        })?;
        if let Some(error) = chunk.error {
            return Err(format!(
                "Stream returned an error: {}",
                format_value(&error)
            ));
        }

        // Keep the last reported counts. A provider that repeats a running total
        // per chunk must not have them summed, which is why this replaces.
        if let Some(reported) = chunk.usage.map(|usage| usage.to_usage())
            && reported.is_reported()
        {
            self.assembled.usage = Some(reported);
        }

        for choice in chunk.choices {
            let delta = choice.delta;
            if let Some(reasoning) = delta.reasoning_content.filter(|text| !text.is_empty()) {
                self.assembled.reasoning.push_str(&reasoning);
                if self.thinking {
                    self.assembled.saw_reasoning = true;
                    self.observer.thinking_delta(&reasoning);
                }
            }
            if let Some(content) = delta.content.filter(|text| !text.is_empty()) {
                self.assembled.content.push_str(&content);
                self.assembled.assistant = true;
                self.observer.assistant_delta(&content);
            }
            for call in delta.tool_calls {
                self.extend_tool_call(call);
            }
        }
        Ok(())
    }

    /// Folds one streamed fragment into the call at its index: ids, names and
    /// arguments each arrive in one or more deltas.
    fn extend_tool_call(&mut self, call: StreamToolCall) {
        while self.assembled.tool_calls.len() <= call.index {
            self.assembled
                .tool_calls
                .push(ToolCall::function("", "", ""));
        }
        let entry = &mut self.assembled.tool_calls[call.index];
        if let Some(id) = call.id.filter(|id| !id.is_empty()) {
            entry.id = id;
        }
        if let Some(kind) = call.type_field.filter(|kind| !kind.is_empty()) {
            entry.type_field = kind;
        }
        if let Some(function) = call.function {
            if let Some(name) = function.name {
                entry.function.name.push_str(&name);
            }
            if let Some(arguments) = function.arguments {
                entry.function.arguments.push_str(&arguments);
            }
        }
    }

    /// Closes the streamed blocks and turns what arrived into the reply.
    pub(crate) fn finish(mut self) -> (ChatResponseMessage, StreamedOutput) {
        if self.assembled.saw_reasoning {
            self.observer.thinking_end();
        }
        if self.assembled.assistant {
            self.observer.assistant_end();
        }
        // A provider that omits either field still produced a call, so it gets a
        // positional id and the type this harness speaks rather than being dropped.
        let tool_calls = std::mem::take(&mut self.assembled.tool_calls)
            .into_iter()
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

        let content = std::mem::take(&mut self.assembled.content);
        let reasoning = std::mem::take(&mut self.assembled.reasoning);
        (
            ChatResponseMessage {
                content: (!content.is_empty()).then_some(content),
                tool_calls,
                refusal: None,
                role: "assistant".to_string(),
                reasoning_content: (!reasoning.is_empty()).then_some(reasoning),
            },
            StreamedOutput {
                assistant: self.assembled.assistant,
                reasoning: self.assembled.saw_reasoning,
                usage: self.assembled.usage,
            },
        )
    }
}