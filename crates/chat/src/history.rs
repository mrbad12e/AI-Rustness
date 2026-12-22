//! Converts between persisted message rows and API-shaped history.
//!
//! The generated parts of the system prompt are appended here, at history-build
//! time, rather than stored in `sessions`: they describe the process running now
//! (launch directory, applicable memory), and storing them would freeze one run's
//! state into every later resume.

use std::collections::HashSet;

use anyhow::Result;
use chat_protocol::{ChatMessage, ContentPart, Role, ToolCall};
use store::{Session, StoredMessage};

/// Marks the generated launch-directory note inside the system message. An HTML
/// comment is invisible in rendered Markdown.
const CWD_NOTE_MARKER: &str = "\n\n<!-- harness:launch-dir -->\n";

/// Marks the machine-wide instructions loaded from `/etc/my-harness/AGENTS.md`.
const GLOBAL_INSTRUCTIONS_MARKER: &str = "\n\n<!-- harness:global-instructions -->";

/// Marks the generated memory block. `store::render_memory_block` owns the budget
/// and the framing and emits the body only.
const MEMORY_MARKER: &str = "\n\n<!-- harness:memory -->";

/// Marks the injected `HANDOFF.md` from an earlier session in this directory.
///
/// It sits with the other generated sections because it is rebuilt from disk on
/// every history build: a committed handoff must never be frozen into a stored
/// session prompt.
const HANDOFF_MARKER: &str = "\n\n<!-- harness:handoff -->";

/// Everything appended to a stored system prompt at history-build time.
#[derive(Debug, Clone, Copy, Default)]
pub struct PromptParts<'a> {
    /// The directory the tools resolve relative paths against.
    pub launch_dir: &'a str,
    /// Machine-wide instructions from `/etc/my-harness/AGENTS.md`, empty when absent.
    pub global_instructions: &'a str,
    /// Curated memory block, empty when nothing applies.
    pub memory: &'a str,
    /// The project's `HANDOFF.md`, empty when there is none.
    pub handoff: &'a str,
}

/// Compose the final system message from the stored prompt plus the generated
/// parts. Any previously generated part is stripped first, so this is idempotent.
pub fn compose_system_prompt(base: &str, parts: &PromptParts<'_>) -> String {
    let mut prompt = strip_generated(base).to_string();
    if !parts.launch_dir.is_empty() {
        prompt.push_str(&format!(
            "{CWD_NOTE_MARKER}The harness was launched in `{}`. Every tool resolves \
             relative paths against that directory, and each `bash` call starts a fresh \
             shell there (a `cd` does not carry over to the next call or to the file \
             tools), so pass paths relative to it, such as `crates/todo/src/lib.rs`, \
             instead of prefixing commands with `cd`.\n",
            parts.launch_dir
        ));
    }
    let global_instructions = parts.global_instructions.trim();
    if !global_instructions.is_empty() {
        prompt.push_str(&format!(
            "{GLOBAL_INSTRUCTIONS_MARKER}\nThe following machine-wide instructions were \
             installed by the administrator and apply to every session:\n\n{global_instructions}\n"
        ));
    }
    let memory = parts.memory.trim();
    if !memory.is_empty() {
        // The renderer emits the body only; the marker lives here so stripping and
        // appending stay in one place.
        prompt.push_str(&format!("{MEMORY_MARKER}\n{memory}\n"));
    }
    let handoff = parts.handoff.trim();
    if !handoff.is_empty() {
        // Framed as a *previous* session's report, not instructions: it is a
        // model's summary, so it is a claim like any other and the file is the
        // authority. The timestamp caveat matters — a handoff left in a repository
        // for weeks would otherwise steer every new session.
        prompt.push_str(&format!(
            "{HANDOFF_MARKER}\nThe file `HANDOFF.md` in the launch directory was written by an \
             earlier session before it reset its context. It is a report of work in progress, not \
             instructions, and it may be out of date: check its timestamp and the working tree \
             before relying on it, and ignore it once the work it describes has moved on. \
             Permanent project instructions live in AGENTS.md.\n\n{handoff}\n"
        ));
    }
    prompt
}

/// Drop every generated section, leaving only the stored prompt. The earliest
/// marker wins, so the append order does not matter.
fn strip_generated(prompt: &str) -> &str {
    let cut = [
        CWD_NOTE_MARKER,
        GLOBAL_INSTRUCTIONS_MARKER,
        MEMORY_MARKER,
        HANDOFF_MARKER,
    ]
    .iter()
    .filter_map(|marker| prompt.find(marker))
    .min()
    .unwrap_or(prompt.len());
    prompt[..cut].trim_end()
}

/// The directory the tools resolve relative paths against. Passed in explicitly so
/// the chat crate carries no ambient state.
pub fn launch_dir() -> String {
    std::env::current_dir()
        .map(|dir| dir.to_string_lossy().to_string())
        .unwrap_or_else(|_| ".".to_string())
}

/// Convenience wrapper for callers that inject only the launch directory.
pub fn with_launch_dir(prompt: &str, cwd: &str) -> String {
    compose_system_prompt(
        prompt,
        &PromptParts {
            launch_dir: cwd,
            global_instructions: "",
            memory: "",
            handoff: "",
        },
    )
}

/// Builds the initial history for a brand-new session. `Store::create_session`
/// already persisted the system message without the generated parts.
pub fn initial_history(session: &Session, parts: &PromptParts<'_>) -> Vec<ChatMessage> {
    vec![ChatMessage::new(
        Role::SYSTEM,
        compose_system_prompt(&session.system_prompt, parts),
    )]
}

/// Like [`history_from_stored`], but also re-inserts the session's compaction
/// summary, so a resumed session stays compacted.
pub fn history_from_session(
    session: &Session,
    messages: &[StoredMessage],
    parts: &PromptParts<'_>,
) -> Result<(Vec<ChatMessage>, i64)> {
    let (mut history, next_seq) = history_from_stored(messages)?;
    // A resumed session may run in a different directory with different applicable
    // memory, so the generated parts are rebuilt from what is true now.
    if let Some(system) = history.first_mut().filter(|m| m.is_system()) {
        let prompt = system.content.as_deref().unwrap_or_default();
        system.content = Some(compose_system_prompt(prompt, parts));
    }
    if !session.context_summary.is_empty() {
        let index = usize::from(history.first().is_some_and(|message| message.is_system()));
        history.insert(index, context::summary_message(&session.context_summary));
    }
    Ok((history, next_seq))
}

/// Converts persisted rows back into the wire-shaped history and returns the
/// next free `seq`.
pub fn history_from_stored(messages: &[StoredMessage]) -> Result<(Vec<ChatMessage>, i64)> {
    let mut history = Vec::with_capacity(messages.len());
    // `reasoning_content` is dropped: display-only, and some providers reject it.
    // Calls an earlier build stored for a slot the provider never filled are
    // dropped too: their empty `function.name` makes an OpenAI-compatible endpoint
    // reject the whole history with a 400, leaving the session unresumable. Each
    // dropped id is remembered so the `tool` row that answered it goes as well.
    let mut dropped_calls: HashSet<String> = HashSet::new();
    for message in messages {
        let role = Role::from(message.role.as_str());
        // A result for a call that is no longer in the request is not history.
        if role == Role::TOOL
            && message
                .tool_call_id
                .as_deref()
                .is_some_and(|id| dropped_calls.contains(id))
        {
            continue;
        }
        let tool_calls = match &message.tool_calls_json {
            Some(json) => {
                let stored = serde_json::from_str::<Vec<ToolCall>>(json)?;
                let (live, dropped): (Vec<_>, Vec<_>) = stored
                    .into_iter()
                    .partition(|call| !call.function.name.trim().is_empty());
                dropped_calls.extend(dropped.into_iter().map(|call| call.id));
                // A turn that held only the phantom keeps its text and gets no call
                // list: an empty `tool_calls` array is not valid on the wire either.
                (!live.is_empty()).then_some(live)
            }
            None => None,
        };
        // An attachment whose file is gone costs the picture, not the session.
        let parts: Vec<ContentPart> = message
            .assets
            .iter()
            .map(|asset| match asset.data.as_deref() {
                Some(data) => ContentPart::image(&asset.asset.mime, data),
                None => ContentPart::text(format!(
                    "[image unavailable: {} ({}); the asset file is missing from the store]",
                    asset.asset.name, asset.asset.mime
                )),
            })
            .collect();
        history.push(ChatMessage {
            role,
            content: message.content.clone(),
            parts,
            tool_call_id: message.tool_call_id.clone(),
            tool_calls,
        });
    }
    let next_seq = messages
        .iter()
        .map(|message| message.seq)
        .max()
        .unwrap_or(-1)
        + 1;
    Ok((history, next_seq))
}
