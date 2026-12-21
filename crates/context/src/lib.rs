//! Context-window management: reporting usage against an assumed window and
//! compacting old turns into a summary so a long session keeps fitting.
//!
//! The crate is deliberately transport-agnostic. [`compact`] takes a
//! caller-supplied summarization callback, so this crate depends only on the
//! shared wire types; the binary wires the callback to the chat client and
//! persists the result.

use std::future::Future;

use anyhow::{Result, anyhow};
use chat_protocol::{ChatMessage, Role, ToolCall};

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

/// How full is too full, and how much to keep when compacting.
///
/// A value type rather than three constants at the point of use, because a project
/// can override them (`[compaction]` in `.agents/config.toml`) and every reader —
/// the gauge, the level, the compaction call — must consult the *same* set. Three
/// copies of "80" is how a warning fires at a threshold the compaction does not
/// agree with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Thresholds {
    pub warn_percent: usize,
    pub critical_percent: usize,
    /// Messages kept verbatim; everything older becomes the summary.
    pub keep_recent: usize,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            warn_percent: WARN_PERCENT,
            critical_percent: CRITICAL_PERCENT,
            keep_recent: DEFAULT_KEEP_RECENT,
        }
    }
}

impl Thresholds {
    /// The levels actually used, pulled back into something coherent.
    ///
    /// A crossing pair (`warn >= critical`) would make the warning level
    /// unreachable or the critical level fire first, so it is repaired here rather
    /// than in the config loader: a caller that sets them from a flag or a test has
    /// to get the same repair. `keep_recent` of zero would summarize the very
    /// message the model is answering, so it is floored at one.
    pub fn sanitized(self) -> Self {
        let critical = self.critical_percent.clamp(1, 100);
        let warn = self.warn_percent.min(critical.saturating_sub(1));
        Self {
            warn_percent: warn,
            critical_percent: critical,
            keep_recent: self.keep_recent.max(1),
        }
    }
}

/// The thresholds in effect for this process.
///
/// Process-wide rather than threaded through every call, following the same
/// `OnceLock` pattern as `tools::set_memory_roots` and `tools::set_disabled_tools`:
/// the value comes from one config read at startup, it never changes during a run,
/// and the alternative is an extra parameter on a dozen call sites that all only
/// ever pass the same thing. Only the first call takes effect, so one test cannot
/// redirect another mid-run.
static THRESHOLDS: std::sync::OnceLock<Thresholds> = std::sync::OnceLock::new();

/// Install the compaction thresholds. Only the first call has an effect.
pub fn set_thresholds(thresholds: Thresholds) -> bool {
    THRESHOLDS.set(thresholds.sanitized()).is_ok()
}

/// The thresholds in effect: the configured ones, or the defaults.
pub fn thresholds() -> Thresholds {
    THRESHOLDS.get().copied().unwrap_or_default().sanitized()
}

/// Roughly four characters per token, the usual English/code estimate.
const CHARS_PER_TOKEN: usize = 4;
/// A conservative per-image estimate for the gauge.
///
/// OpenAI's high-detail formula is a base plus one 170-token unit per 512×512
/// tile, so a 1024×1024 image is ~765 tokens and a 4k screenshot is well over
/// 1k. Without a decoder the dimensions are unknown, so the estimate assumes a
/// large image: over-reporting a budget is recoverable, under-reporting is how a
/// turn hits a hard context error mid-conversation.
const IMAGE_TOKENS: usize = 1_200;
/// Input budget for a single summarization request (keeps one request inside
/// most context windows even when the whole transcript is much larger).
const SUMMARY_INPUT_CHARS: usize = 48_000;
/// Per-message clip inside a summarization transcript.
///
/// Deliberately small: one long tool result used to be able to spend the whole
/// input budget on text the summary will not contain anyway. The summarizer
/// needs to know *what* was tried, not to read the output again.
const MESSAGE_CHARS: usize = 2_000;

/// Clip for one tool call argument or result, which is rendered as a single
/// line of the form `- bash: cargo test → ok`.
///
/// Large enough to keep a full compiler or test error intact: the exact error
/// text is one of the things the next session cannot recover, and clipping it to
/// a couple of hundred characters used to leave the summarizer with the first
/// half of the message.
const TOOL_CHARS: usize = 600;

/// Most file paths carried over as observed facts.
///
/// Generous, because the point of the brief is correctness and the next session
/// has no other way back to a path that was opened once.
const MAX_FILES: usize = 40;
/// Most commands carried over as observed facts.
const MAX_COMMANDS: usize = 20;

pub const SUMMARY_SYSTEM_PROMPT: &str = r#"You MUST use this format for your response (you may omit sections that aren't applicable). Do not include the <template> tags in your response.
<template>
## Objective
- [one or two brief sentences describing what the user is trying to accomplish]

## Requirements
- [constraints, preferences, requirements, and scope boundaries stated by the user, or "(none)"]

## Decisions
- [decisions already made and why, or "(none)"]

## Work State
Break the objective into smaller goals and report which are completed, which are being worked on, and which are blocked.
### Completed
- [goals that have been completed; otherwise "(none)"]

### Active
- [goals currently being worked on; otherwise "(none)"]

### Blocked
- [anything blocking progress, and why; otherwise "(none)"]

## Next Move
1. [ordered list of next actions, or "(none)"]

## Relevant Files
List the files and directories, other than the current working directory, that another agent would need to open to continue this work. Include at most 15, most important first. Do not list every file that was read or changed. Include paths outside the current working directory when relevant. If none, write "(none)".
- `[file or directory path]`: [brief reason it matters]

## Important Context
- [facts the next agent cannot continue without and cannot easily find on its own; or "(none)"]
- Observed files: [paths, appended mechanically when any were accessed]
- Observed commands: [non-routine commands, appended mechanically when any were run]
</template>
"#;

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
        self.level_with(thresholds())
    }

    /// The level against explicit thresholds, so a caller that has them in hand
    /// does not have to install them process-wide first.
    pub fn level_with(&self, thresholds: Thresholds) -> ContextLevel {
        let thresholds = thresholds.sanitized();
        let percent = self.percent();
        if percent >= thresholds.critical_percent {
            ContextLevel::Critical
        } else if percent >= thresholds.warn_percent {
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
            // An image has no characters to count, and providers bill it far above
            // its byte size: OpenAI charges a base plus one unit per 512×512 tile.
            // The dimensions are not known here (no decoder, deliberately), so this
            // is the conservative high-detail estimate for a large image. It drives
            // the gauge and the pre-send warning, never a bill.
            let images = message.parts.iter().filter(|part| part.is_image()).count();
            (content + calls) / CHARS_PER_TOKEN + 4 + images * IMAGE_TOKENS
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
    let start = usize::from(history.first().is_some_and(|message| message.is_system()));
    let body = &history[start..];
    if body.is_empty() {
        return None;
    }
    let candidate = body.len().saturating_sub(keep_recent.max(1));
    let split = (0..=candidate).rev().find(|&index| body[index].is_user())?;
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

/// Hard cap on a stored summary.
///
/// `/compact` no longer sends an output-token cap (providers disagree about
/// `max_output_tokens`), so this is the only thing that keeps a "summary" from
/// growing larger than the history it replaced. Truncating here keeps a runaway
/// reply from undoing the compaction it was asked to perform.
pub const SUMMARY_MAX_CHARS: usize = 32_000;

/// Opening line of the summary message. Kept as a constant because a later
/// compaction has to recognise the previous summary by its shape.
pub const SUMMARY_PREFIX: &str =
    "Summary of the conversation so far (older messages were compacted):";

/// Canonical summary message inserted into history (and replayed on resume).
pub fn summary_message(summary: &str) -> ChatMessage {
    ChatMessage::new(
        Role::SYSTEM,
        format!(
            "{}\n{}",
            SUMMARY_PREFIX,
            clip(summary.trim(), SUMMARY_MAX_CHARS)
        ),
    )
}

/// The compaction summary already present in `history`, without its header.
///
/// [`transcript`] skips system rows, and the summary is a system row, so without
/// this the second compaction of a session would summarize only what happened
/// since the first and silently drop everything the first one preserved.
/// `apply` puts the summary directly after the standing system prompt, and
/// resumed sessions rebuild it with [`summary_message`], so matching the header
/// finds it in both cases.
pub fn previous_summary(history: &[ChatMessage]) -> Option<String> {
    history
        .iter()
        .filter(|message| message.is_system())
        .filter_map(|message| message.content.as_deref())
        .find_map(|content| {
            content
                .strip_prefix(SUMMARY_PREFIX)
                .map(|rest| rest.trim().to_string())
        })
        .filter(|summary| !summary.is_empty())
}

/// Applies a summary to the transcript: the leading system prompt, the summary,
/// then the kept suffix.
pub fn apply(history: &[ChatMessage], summary: &str, split: usize) -> Vec<ChatMessage> {
    let mut compacted = Vec::with_capacity(history.len().saturating_sub(split) + 2);
    if let Some(system) = history.first().filter(|message| message.is_system()) {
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
        ChatMessage::new(Role::SYSTEM, instructions),
        ChatMessage::new(Role::USER, prompt),
    ]
}

/// Renders messages as plain text for the summarizer.
///
/// Each tool result is folded into the call that produced it, so one tool round
/// costs one line instead of two multi-KB blocks:
///
/// ```text
/// ASSISTANT: I'll look at the parser.
/// - read_file: {"path": "src/parse.rs"} → 812 lines, the recursive descent parser
/// ```
pub fn transcript(messages: &[ChatMessage]) -> String {
    // Results are looked up by call id, because a `tool` row does not say which
    // call it answers.
    let results = messages
        .iter()
        .filter(|message| message.is_tool())
        .filter_map(|message| {
            message.tool_call_id.as_deref().map(|id| {
                (
                    id,
                    clip_line(message.content.as_deref().unwrap_or(""), TOOL_CHARS),
                )
            })
        })
        .collect::<std::collections::HashMap<_, _>>();

    let mut out = String::new();
    for message in messages {
        // The system prompt is this session's standing instructions (persona,
        // launch directory, memory). It is not part of the conversation and it
        // is sent again on every turn, so summarizing it wastes budget and
        // invites the summary to restate instructions back at the model.
        if message.is_system() || message.is_tool() {
            continue;
        }
        let line = render_message(message, &results);
        if !line.trim().is_empty() {
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

/// One transcript line per message, with any tool results folded into the
/// assistant call that produced them.
fn render_message(
    message: &ChatMessage,
    results: &std::collections::HashMap<&str, String>,
) -> String {
    let content = clip(message.content.as_deref().unwrap_or(""), MESSAGE_CHARS);
    // A part cannot be summarized as text, but dropping the message entirely would
    // make the summary claim the turn was empty. One marker line is the honest form.
    let images = message.parts.iter().filter(|part| part.is_image()).count();
    let marker = if images == 0 {
        String::new()
    } else {
        format!(" [{} image(s) attached]", images)
    };
    match message.role.as_str() {
        "user" => format!("USER: {}{}", content, marker),
        "assistant" => {
            let mut rendered = if content.trim().is_empty() {
                "ASSISTANT:".to_string()
            } else {
                format!("ASSISTANT: {}", content)
            };
            if let Some(calls) = &message.tool_calls {
                for call in calls {
                    rendered.push_str(&format!("\n- {}: {}", call.function.name, tool_label(call)));
                    if let Some(result) = results.get(call.id.as_str()) {
                        let result = result.trim();
                        if !result.is_empty() {
                            rendered.push_str(&format!(" → {result}"));
                        }
                    }
                }
            }
            rendered
        }
        other => format!("{}: {}", other.to_uppercase(), content),
    }
}

/// What to show for one tool call in the summarizer transcript.
///
/// A `subagent` call's arguments are the *child's* instruction plus the prompt
/// the child read. None of that is context the parent has to carry forward, and
/// including it was what made summaries balloon: one delegated run could add a
/// whole prompt to every later compaction. Only the delegation itself is worth
/// recording.
fn tool_label(call: &ToolCall) -> String {
    if call.function.name == "subagent" {
        let agent = serde_json::from_str::<serde_json::Value>(&call.function.arguments)
            .ok()
            .and_then(|arguments| {
                arguments
                    .get("agent")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "sub-agent".to_string());
        return format!("delegated to {agent}");
    }
    clip_line(&call.function.arguments, TOOL_CHARS)
}

/// Appends the files and commands recorded so far to a summary, in one line
/// each, so they survive compaction without the model spending lines on them.
///
/// These are observed facts: a path is here because a tool opened or wrote it,
/// and a command is here because a shell tool ran it, so they cannot be
/// hallucinated or silently dropped. Appending them to the stored text (rather
/// than asking the model to repeat them) also means the TUI's expanded view and
/// the model see the same summary.
pub fn with_facts(summary: &str, messages: &[ChatMessage]) -> String {
    with_prior_facts(summary, messages, "")
}

/// [`with_facts`] plus the facts a previous summary already recorded, so a
/// second compaction does not lose the files and commands of the first span
/// just because the model chose not to repeat them.
fn with_prior_facts(summary: &str, messages: &[ChatMessage], previous: &str) -> String {
    // Preserve the structured summary while adding observed facts within its
    // Important Context section. Legacy summaries that had top-level fact labels
    // are still parsed by `carried_facts` and normalized here.
    let facts = fact_lines(messages, previous);
    if facts.is_empty() {
        return summary.to_string();
    }
    let mut summary = summary.trim().to_string();
    let context_heading = "## Important Context";
    if let Some(index) = summary.find(context_heading) {
        let after_heading = index + context_heading.len();
        let end = summary[after_heading..]
            .find("\n## ")
            .map(|offset| after_heading + offset)
            .unwrap_or(summary.len());
        summary.insert_str(end, &format!("\n{facts}"));
        summary
    } else if summary.is_empty() {
        format!("## Important Context\n{facts}")
    } else {
        format!("{summary}\n\n## Important Context\n{facts}")
    }
}

/// The files the summarized span touched and the commands worth remembering.
///
/// These are observed facts, not model judgement: a path appears because a tool
/// opened or wrote it, and a command appears because the shell or a program tool
/// ran it. Extracted mechanically so they cannot be hallucinated, dropped, or
/// reformatted differently on every compaction.
fn fact_lines(messages: &[ChatMessage], previous: &str) -> String {
    let mut files: Vec<String> = Vec::new();
    let mut commands: Vec<String> = Vec::new();
    for message in messages {
        let Some(calls) = &message.tool_calls else {
            continue;
        };
        for call in calls {
            let name = call.function.name.as_str();
            let Ok(arguments) = serde_json::from_str::<serde_json::Value>(&call.function.arguments)
            else {
                continue;
            };
            let field = |key: &str| {
                arguments
                    .get(key)
                    .and_then(serde_json::Value::as_str)
                    .map(|value| clip_line(value.trim(), TOOL_CHARS))
                    .filter(|value| !value.is_empty())
            };
            match name {
                "read_file" | "write_file" | "edit_file" | "str_replace" => {
                    if let Some(path) = field("path") {
                        push_unique(&mut files, path, MAX_FILES);
                    }
                }
                "bash" => {
                    if let Some(command) = field("command") {
                        // A plain build or test is already documented in the
                        // project's AGENTS.md; repeating it crowds out the one
                        // command that actually matters (a failing filter, an
                        // unusual flag).
                        if !is_routine_command(&command) {
                            push_unique(&mut commands, command, MAX_COMMANDS);
                        }
                    }
                }
                // A delegated task is the child's own instruction, not something
                // the parent has to remember.
                "subagent" => {}
                _ => {}
            }
        }
    }

    // The previous brief's facts go in after this span's, so a cap that is
    // reached drops the oldest path rather than the work just done.
    let (prior_files, prior_commands) = carried_facts(previous);
    for path in prior_files {
        push_unique(&mut files, path, MAX_FILES);
    }
    for command in prior_commands {
        push_unique(&mut commands, command, MAX_COMMANDS);
    }

    let mut out = String::new();
    if !files.is_empty() {
        out.push_str("- Observed files: ");
        out.push_str(&files.join(", "));
        out.push('\n');
    }
    if !commands.is_empty() {
        out.push_str("- Observed commands: ");
        out.push_str(&commands.join("; "));
        out.push('\n');
    }
    out
}

/// Commands whose exact spelling the next session can recover from the
/// project's own documentation: a plain build, test, check, lint, format or run.
///
/// Exact matches only, deliberately: `cargo test` adds nothing `AGENTS.md` does
/// not already say, while `cargo test -p store` or a single-test filter is a
/// fact the next session cannot derive.
fn is_routine_command(command: &str) -> bool {
    const ROUTINE: [&str; 8] = [
        "cargo build",
        "cargo test",
        "cargo check",
        "cargo clippy",
        "cargo fmt",
        "cargo run",
        "cargo doc",
        "make",
    ];
    let normalized = command.split_whitespace().collect::<Vec<_>>().join(" ");
    ROUTINE.contains(&normalized.as_str())
}

/// Reads the fact lines out of a previous summary, so they survive a second
/// compaction instead of depending on the model repeating them.
fn carried_facts(previous: &str) -> (Vec<String>, Vec<String>) {
    let mut files = Vec::new();
    let mut commands = Vec::new();
    for line in previous.lines() {
        let line = line.trim();
        if let Some(rest) = line
            .strip_prefix("- Observed files: ")
            .or_else(|| line.strip_prefix("FILES TOUCHED: "))
        {
            for path in rest
                .split(',')
                .map(str::trim)
                .filter(|path| !path.is_empty())
            {
                push_unique(&mut files, path.to_string(), MAX_FILES);
            }
        } else if let Some(rest) = line
            .strip_prefix("- Observed commands: ")
            .or_else(|| line.strip_prefix("COMMANDS RUN: "))
        {
            for command in rest.split(';').map(str::trim).filter(|cmd| !cmd.is_empty()) {
                push_unique(&mut commands, command.to_string(), MAX_COMMANDS);
            }
        }
    }
    (files, commands)
}

fn push_unique(items: &mut Vec<String>, value: String, max: usize) {
    if items.len() < max && !items.contains(&value) {
        items.push(value);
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

/// Collapses a multi-line value into one line, then clips it.
///
/// Tool arguments and results are multi-line by nature; leaving the newlines in
/// would turn one call into a block of transcript and break the "one line per
/// tool round" shape the summarizer is told to expect.
fn clip_line(text: &str, max: usize) -> String {
    let flattened = text.split_whitespace().collect::<Vec<_>>().join(" ");
    clip(&flattened, max)
}

/// Groups messages into summarization requests under the input budget.
///
/// Sizes are measured with the same rendering [`transcript`] uses, so a chunk
/// cannot overflow the budget because its tool results were counted twice.
fn chunks(messages: &[ChatMessage], budget: usize) -> Vec<Vec<ChatMessage>> {
    let empty = std::collections::HashMap::new();
    let mut chunks = Vec::new();
    let mut current: Vec<ChatMessage> = Vec::new();
    let mut size = 0;

    for message in messages {
        let length = if message.is_tool() {
            0
        } else {
            render_message(message, &empty).chars().count() + 1
        };
        if !current.is_empty() && size + length > budget {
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

    let start = usize::from(history.first().is_some_and(|message| message.is_system()));

    // A previous summary is the starting point, not something to replace: the
    // older messages it describes are already gone, so folding the new span in
    // is the only way they survive. Its fact lines are carried mechanically as
    // well, because the model may not repeat them.
    let previous = previous_summary(history);
    let previous_text = previous.clone().unwrap_or_default();

    // Fold large prefixes in several requests so the summarizer itself does not
    // overflow the window it is trying to free. The previous brief rides in the
    // prompt, so the transcript budget must leave room for it: a full summary
    // plus a full chunk would otherwise overflow the window itself.
    let overhead = SUMMARY_SYSTEM_PROMPT.chars().count() + previous_text.chars().count() + 512;
    let budget = SUMMARY_INPUT_CHARS
        .saturating_sub(overhead)
        .max(MESSAGE_CHARS);

    let mut carried: Option<String> = previous;
    for chunk in chunks(&history[..split], budget) {
        let input = summary_input(carried.as_deref(), &chunk);
        let summary = summarize(input).await?;
        let summary = summary.trim().to_string();
        if summary.is_empty() {
            return Err(anyhow!("the summarizer returned an empty summary"));
        }
        // The facts accumulate across chunks: the last chunk only knows the
        // files it saw, but the summary has to cover the whole span.
        carried = Some(with_prior_facts(
            &summary,
            &history[..split],
            &previous_text,
        ));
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
