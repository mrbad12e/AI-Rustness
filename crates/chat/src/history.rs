//! Converts between persisted message rows and API-shaped history.

use anyhow::Result;
use chat_protocol::{ChatMessage, ToolCall};
use store::{Session, StoredMessage};

/// Builds the initial history for a brand-new session. The matching system
/// message is already persisted by `Store::create_session` at `seq = 0`.
pub fn initial_history(session: &Session) -> Vec<ChatMessage> {
    vec![ChatMessage {
        role: "system".to_string(),
        content: Some(session.system_prompt.clone()),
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
) -> Result<(Vec<ChatMessage>, i64)> {
    let (mut history, next_seq) = history_from_stored(messages)?;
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
