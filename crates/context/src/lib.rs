//! Context-window management: reporting usage against an assumed window and
//! compacting old turns into a summary so a long session keeps fitting.
//!
//! The crate is deliberately transport-agnostic. [`compact`] takes a
//! caller-supplied summarization callback, so this crate depends only on the
//! shared wire types; the binary wires the callback to the chat client and
//! persists the result.

use std::future::Future;

use anyhow::{anyhow, Result};
use chat_protocol::ChatMessage;

/// Messages kept verbatim after a compaction; everything older becomes summary.
pub const DEFAULT_KEEP_RECENT: usize = 8;

/// Fallback context window, in tokens, when the provider's model metadata does
/// not report one (or for sessions created before detection existed).
///
/// Kept deliberately conservative: providers that omit limits usually support
/// at least a few hundred thousand tokens, and underestimating forces an
/// unnecessarily early compaction.
pub const DEFAULT_CONTEXT_WINDOW: usize = 512_000;

/// Usage at or above this percentage is a warning.
pub const WARN_PERCENT: usize = 80;
/// Usage at or above this percentage is critical; `/compact` should run now.
pub const CRITICAL_PERCENT: usize = 95;

/// Roughly four characters per token, the usual English/code estimate.
const CHARS_PER_TOKEN: usize = 4;
/// Input budget for a single summarization request (keeps one request inside
/// most context windows even when the whole transcript is much larger).
const SUMMARY_INPUT_CHARS: usize = 48_000;
/// Per-message clip inside a summarization transcript.
const MESSAGE_CHARS: usize = 8_000;

pub const SUMMARY_SYSTEM_PROMPT: &str = "You compress conversation history into a condensed file-list summary so a coding assistant can continue from the summary alone.\n\nReply WITHOUT any prose or explanations. Format:\n- FILE: <path> (one per line for each key file)\n- CMD: <command> (only if a notable command was run)\n- DECISION: <brief description> (only if a decision was made)\n- ERROR: <brief description> (only if an error occurred)\n\nExample:\n- FILE: crates/todo/src/lib.rs\n- CMD: cargo test\n- DECISION: added todo_add tool\n\nKeep it strictly to the format above. No introductions, no apologies, no apologies.";

/// Output cap for one summarization request, sent as `max_output_tokens`.
/// Summaries are prose, so a small budget keeps the request cheap and bounded.
pub const SUMMARY_MAX_OUTPUT_TOKENS: usize = 131072;

/// Result of a successful compaction.
#[derive(Debug, Clone)]
pub struct Compacted {
    /// Replacement history: system prompt, summary message, then kept messages.
    pub history: Vec<ChatMessage>,
    /// The final summary text.
    pub summary: String,
    /// How many leading messages were replaced by the summary.
    pub summarized: usize,
    /// How many trailing messages were kept verbatim.
    pub kept: usize,
}

/// How full the context window is, in the TUI's terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ContextLevel {
    Normal,
    Warning,
    Critical,
}

/// Estimated transcript usage against an assumed window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextUsage {
    tokens: usize,
    window: usize,
}

impl ContextUsage {
    pub fn new(tokens: usize, window: usize) -> Self {
        Self {
            tokens,
            window: window.max(1),
        }
    }

    pub fn tokens(&self) -> usize {
        self.tokens
    }

    pub fn window(&self) -> usize {
        self.window
    }

    pub fn percent(&self) -> usize {
        ((self.tokens as f64 / self.window as f64) * 100.0).round() as usize
    }

    pub fn level(&self) -> ContextLevel {
        let percent = self.percent();
        if percent >= CRITICAL_PERCENT {
            ContextLevel::Critical
        } else if percent >= WARN_PERCENT {
            ContextLevel::Warning
        } else {
            ContextLevel::Normal
        }
    }

    /// Compact status text, e.g. `12.3k/512k 2%`.
    pub fn label(&self) -> String {
        format!(
            "{}/{} {}%",
            format_tokens(self.tokens),
            format_tokens(self.window),
            self.percent()
        )
    }
}

fn format_tokens(tokens: usize) -> String {
    let (value, suffix) = if tokens >= 1_000_000 {
        (tokens as f64 / 1_000_000.0, "m")
    } else if tokens >= 1_000 {
        (tokens as f64 / 1_000.0, "k")
    } else {
        return tokens.to_string();
    };
    if value.fract() == 0.0 {
        format!("{:.0}{}", value, suffix)
    } else {
        format!("{:.1}{}", value, suffix)
    }
}

/// Remembers the last severity so callers act once per threshold crossing.
#[derive(Debug, Clone, Default)]
pub struct ContextAlert {
    level: Option<ContextLevel>,
}

impl ContextAlert {
    /// Records `level` and returns it only when it is a new, higher severity.
    /// Falling back to normal re-arms the alert for a later crossing.
    pub fn observe(&mut self, level: ContextLevel) -> Option<ContextLevel> {
        let previous = self.level.unwrap_or(ContextLevel::Normal);
        self.level = Some(level);
        (level > previous).then_some(level)
    }

    pub fn level(&self) -> Option<ContextLevel> {
        self.level
    }
}

/// Approximate token count, used for user-facing reporting rather than billing.
pub fn estimate_tokens(history: &[ChatMessage]) -> usize {
    history
        .iter()
        .map(|message| {
            let content = message.content.as_deref().unwrap_or("").chars().count();
            let calls: usize = message
                .tool_calls
                .as_ref()
                .map(|calls| {
                    calls
                        .iter()
                        .map(|call| {
                            call.function.name.chars().count()
                                + call.function.arguments.chars().count()
                        })
                        .sum()
                })
                .unwrap_or(0);
            (content + calls) / CHARS_PER_TOKEN + 4
        })
        .sum()
}

/// Index where the retained suffix starts, or `None` when there is nothing
/// worth compacting.
///
/// The split keeps at least `keep_recent` messages, rounded back to the user
/// turn that contains the cut, so the API never sees a tool result separated
/// from the assistant call that produced it.
pub fn split_index(history: &[ChatMessage], keep_recent: usize) -> Option<usize> {
    let start = usize::from(history.first().is_some_and(|message| message.role == "system"));
    let body = &history[start..];
    if body.is_empty() {
        return None;
    }
    let candidate = body.len().saturating_sub(keep_recent.max(1));
    let split = (0..=candidate)
        .rev()
        .find(|&index| body[index].role == "user")?;
    let split = start + split;
    (split > start).then_some(split)
}

/// Splits history into the part that becomes a summary and the part kept
/// verbatim. Returns `None` when [`split_index`] finds nothing to do.
pub fn plan(
    history: &[ChatMessage],
    keep_recent: usize,
) -> Option<(Vec<ChatMessage>, Vec<ChatMessage>)> {
    let split = split_index(history, keep_recent)?;
    Some((history[..split].to_vec(), history[split..].to_vec()))
}

/// Canonical summary message inserted into history (and replayed on resume).
pub fn summary_message(summary: &str) -> ChatMessage {
    ChatMessage {
        role: "system".to_string(),
        content: Some(format!(
            "Summary of the conversation so far (older messages were compacted):\n{}",
            summary.trim()
        )),
        tool_call_id: None,
        tool_calls: None,
    }
}

/// Applies a summary to the transcript: the leading system prompt, the summary,
/// then the kept suffix.
pub fn apply(history: &[ChatMessage], summary: &str, split: usize) -> Vec<ChatMessage> {
    let mut compacted = Vec::with_capacity(history.len().saturating_sub(split) + 2);
    if let Some(system) = history.first().filter(|message| message.role == "system") {
        compacted.push(system.clone());
    }
    compacted.push(summary_message(summary));
    compacted.extend_from_slice(&history[split.min(history.len())..]);
    compacted
}

/// Renders the whole summarization prompt as one `input` string for the
/// Responses API.
///
/// The endpoint takes a single input (not a `messages` array), so the system
/// instructions, the optional previous summary, and the transcript all become
/// one document separated by blank lines.
pub fn summary_input(previous: Option<&str>, messages: &[ChatMessage]) -> String {
    let mut input = String::from(SUMMARY_SYSTEM_PROMPT);
    input.push_str("\n\n");
    if let Some(previous) = previous.map(str::trim).filter(|text| !text.is_empty()) {
        input.push_str("Summary so far:\n");
        input.push_str(previous);
        input.push_str("\n\nFold these older messages into that summary:\n\n");
    } else {
        input.push_str("Conversation transcript to summarize:\n\n");
    }
    input.push_str(&transcript(messages));
    input
}

/// Builds the messages for one summarization request (the chat-completions
/// shape). Prefer [`summary_input`] for the Responses API; this stays for
/// callers that need a message list.
pub fn summary_request(previous: Option<&str>, messages: &[ChatMessage]) -> Vec<ChatMessage> {
    let instructions = SUMMARY_SYSTEM_PROMPT.to_string();
    let mut prompt = String::new();
    if let Some(previous) = previous.map(str::trim).filter(|text| !text.is_empty()) {
        prompt.push_str("Summary so far:\n");
        prompt.push_str(previous);
        prompt.push_str("\n\nFold these older messages into that summary:\n\n");
    } else {
        prompt.push_str("Conversation transcript to summarize:\n\n");
    }
    prompt.push_str(&transcript(messages));

    vec![
        ChatMessage {
            role: "system".to_string(),
            content: Some(instructions),
            tool_call_id: None,
            tool_calls: None,
        },
        ChatMessage {
            role: "user".to_string(),
            content: Some(prompt),
            tool_call_id: None,
            tool_calls: None,
        },
    ]
}

/// Renders messages as plain text for the summarizer.
pub fn transcript(messages: &[ChatMessage]) -> String {
    let mut out = String::new();
    for message in messages {
        let line = render_message(message);
        if !line.trim().is_empty() {
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

fn render_message(message: &ChatMessage) -> String {
    let content = clip(message.content.as_deref().unwrap_or(""), MESSAGE_CHARS);
    match message.role.as_str() {
        "user" => format!("USER: {}", content),
        "assistant" => {
            let mut rendered = format!("ASSISTANT: {}", content);
            if let Some(calls) = &message.tool_calls {
                for call in calls {
                    rendered.push_str(&format!(
                        "\n[tool call: {}({})]",
                        call.function.name,
                        clip(&call.function.arguments, 500)
                    ));
                }
            }
            rendered
        }
        "tool" => format!("TOOL RESULT: {}", content),
        other => format!("{}: {}", other.to_uppercase(), content),
    }
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max.saturating_sub(1)).collect();
    clipped.push('…');
    clipped
}

/// Groups messages into summarization requests under the input budget.
fn chunks(messages: &[ChatMessage]) -> Vec<Vec<ChatMessage>> {
    let mut chunks = Vec::new();
    let mut current: Vec<ChatMessage> = Vec::new();
    let mut size = 0;

    for message in messages {
        let length = render_message(message).chars().count() + 1;
        if !current.is_empty() && size + length > SUMMARY_INPUT_CHARS {
            chunks.push(std::mem::take(&mut current));
            size = 0;
        }
        current.push(message.clone());
        size += length;
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// Replaces older turns with a summary produced by `summarize`.
///
/// `summarize` receives the whole prompt as one string, because the Responses
/// API used for compaction takes a single `input` rather than a message list.
///
/// Returns `Ok(None)` when the transcript is already short enough to keep
/// verbatim (or the only safe boundary would not drop anything).
pub async fn compact<F, Fut>(
    history: &[ChatMessage],
    keep_recent: usize,
    mut summarize: F,
) -> Result<Option<Compacted>>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<String>>,
{
    let Some(split) = split_index(history, keep_recent) else {
        return Ok(None);
    };

    let start = usize::from(history.first().is_some_and(|message| message.role == "system"));

    // Fold large prefixes in several requests so the summarizer itself does not
    // overflow the window it is trying to free.
    let mut carried: Option<String> = None;
    for chunk in chunks(&history[..split]) {
        let input = summary_input(carried.as_deref(), &chunk);
        let summary = summarize(input).await?;
        let summary = summary.trim().to_string();
        if summary.is_empty() {
            return Err(anyhow!("the summarizer returned an empty summary"));
        }
        carried = Some(summary);
    }
    let summary = carried.ok_or_else(|| anyhow!("nothing to summarize"))?;

    Ok(Some(Compacted {
        history: apply(history, &summary, split),
        summary,
        summarized: split - start,
        kept: history.len() - split,
    }))
}

#[cfg(test)]
#[path = "../test/context.rs"]
mod tests;
