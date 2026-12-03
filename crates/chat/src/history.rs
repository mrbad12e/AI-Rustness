//! Converts between persisted message rows and API-shaped history.

use anyhow::Result;
use chat_protocol::{ChatMessage, ToolCall};
use store::{Session, StoredMessage};

/// Marks the generated launch-directory note inside the system message. An HTML
/// comment is invisible when the prompt is rendered as Markdown, and is far less
/// likely to appear in a hand-written agent prompt than a bare heading.
const CWD_NOTE_MARKER: &str = "\n\n<!-- harness:launch-dir -->\n";

/// Appends the launch directory to a system prompt.
///
/// The model is told to pass repo-root-relative paths to the tools, but it cannot
/// see the working directory any other way: the file tools take only relative
/// paths and `bash` runs in a fresh shell each call. Without this note the model
/// reaches for `cd <dir> && cat …` to name any file outside `.`, which is what
/// the recorded sessions show.
///
/// Any previous note is stripped first, so re-applying is idempotent and a
/// resumed session in a different directory reports the directory it is actually
/// running in rather than the one it was created in.
pub fn with_launch_dir(prompt: &str, cwd: &str) -> String {
    let base = prompt
        .split(CWD_NOTE_MARKER)
        .next()
        .unwrap_or(prompt)
        .trim_end();
    if cwd.is_empty() {
        return base.to_string();
    }
    format!(
        "{base}{CWD_NOTE_MARKER}The harness was launched in `{cwd}`. Every tool resolves \
         relative paths against that directory, and each `bash` call starts a fresh shell \
         there (a `cd` does not carry over to the next call or to the file tools), so pass \
         paths relative to it, such as `crates/todo/src/lib.rs`, instead of prefixing \
         commands with `cd`.\n"
    )
}

/// The directory the tools resolve relative paths against: the process working
/// directory. Callers pass it in explicitly so the chat crate carries no ambient
/// state and the note stays testable.
pub fn launch_dir() -> String {
    std::env::current_dir()
        .map(|dir| dir.to_string_lossy().to_string())
        .unwrap_or_else(|_| ".".to_string())
}

/// Builds the initial history for a brand-new session. The matching system
/// message is already persisted by `Store::create_session` at `seq = 0`, without
/// the launch-directory note: that is generated here from `launch_dir` so it
/// always describes the directory this process runs in, and is never frozen into
/// stored history.
pub fn initial_history(session: &Session, launch_dir: &str) -> Vec<ChatMessage> {
    vec![ChatMessage {
        role: "system".to_string(),
        content: Some(with_launch_dir(&session.system_prompt, launch_dir)),
        tool_call_id: None,
        tool_calls: None,
    }]
}

/// Like [`history_from_stored`], but also re-inserts the session's compaction
/// summary, so a resumed session stays compacted instead of reloading every
/// message the summary replaced.
pub fn history_from_session(
    session: &Session,
    messages: &[StoredMessage],
    launch_dir: &str,
) -> Result<(Vec<ChatMessage>, i64)> {
    let (mut history, next_seq) = history_from_stored(messages)?;
    // The resume directory can differ from the one recorded at creation, and the
    // note must describe where the tools actually resolve paths.
    if let Some(system) = history.first_mut().filter(|m| m.role == "system") {
        let prompt = system.content.as_deref().unwrap_or_default();
        system.content = Some(with_launch_dir(prompt, launch_dir));
    }
    if !session.context_summary.is_empty() {
        let index = usize::from(
            history
                .first()
                .is_some_and(|message| message.role == "system"),
        );
        history.insert(index, context::summary_message(&session.context_summary));
    }
    Ok((history, next_seq))
}

/// Converts persisted rows back into the wire-shaped history and returns the
/// next free `seq`. `reasoning_content` is intentionally dropped: it is
/// display-only and some providers reject it when sent back.
pub fn history_from_stored(messages: &[StoredMessage]) -> Result<(Vec<ChatMessage>, i64)> {
    let mut history = Vec::with_capacity(messages.len());
    for message in messages {
        let tool_calls = match &message.tool_calls_json {
            Some(json) => Some(serde_json::from_str::<Vec<ToolCall>>(json)?),
            None => None,
        };
        history.push(ChatMessage {
            role: message.role.clone(),
            content: message.content.clone(),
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
