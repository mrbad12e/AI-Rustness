//! Interactive REPL: reads prompts, dispatches slash commands, and drives one
//! chat turn at a time. All conversation logic lives in the `chat` crate.

use anyhow::Result;
use chat::{ChatMessage, ChatObserver, PrintObserver, SessionOptions, run_turn};
use commands::{Handled, handle, is_command, is_exit, print_history};
use reqwest::Client;
use store::{NewMessage, Session, Store};

use crate::mentions::expand_mentions;
use crate::prompt::prompt;

/// Appends one user message and runs the tool loop with plain stdout output.
/// Shared by the REPL and the `--prompt` one-shot mode.
#[allow(clippy::too_many_arguments)]
pub async fn run_once(
    client: &Client,
    session: &Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    text: &str,
) -> Result<()> {
    run_once_with(
        client,
        session,
        api_key,
        options,
        history,
        next_seq,
        store,
        text,
        &mut PrintObserver::default(),
    )
    .await
}

/// Same as [`run_once`], but reports output through a custom observer (used by
/// the TUI so nothing writes to stdout behind the alternate screen).
#[allow(clippy::too_many_arguments)]
pub async fn run_once_with(
    client: &Client,
    session: &Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    text: &str,
    observer: &mut dyn ChatObserver,
) -> Result<()> {
    let expanded = expand_mentions(text);
    for warning in &expanded.warnings {
        observer.warning(warning);
    }
    let text = expanded.text;

    history.push(ChatMessage {
        role: "user".to_string(),
        content: Some(text.clone()),
        tool_call_id: None,
        tool_calls: None,
    });
    store.append_message(&session.id, *next_seq, &NewMessage::user(&text))?;
    *next_seq += 1;

    run_turn(
        client, session, api_key, options, history, next_seq, store, observer,
    )
    .await
}

/// Replaces older turns with a model-written summary so the next request fits
/// the context window. The store keeps the raw rows; only the compaction point
/// and summary are persisted, and the summary is replayed on resume.
#[allow(clippy::too_many_arguments)]
pub async fn compact_history(
    client: &Client,
    session: &Session,
    api_key: &str,
    history: &mut Vec<ChatMessage>,
    next_seq: i64,
    store: &mut Store,
    observer: &mut dyn ChatObserver,
) -> Result<()> {
    let before_tokens = context::estimate_tokens(history);
    let outcome = match context::compact(
        history,
        context::DEFAULT_KEEP_RECENT,
        |messages| async move { chat::complete(client, session, api_key, &messages).await },
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(error) => {
            observer.error(&format!("Could not compact history: {:#}", error));
            return Ok(());
        }
    };
    let Some(outcome) = outcome else {
        observer.info("Nothing to compact: there is no older user turn to summarize.");
        return Ok(());
    };

    // Every message after the summary maps to a stored row, and the newest row
    // is at `next_seq - 1`, so the last summarized row is `kept` rows behind it.
    let compacted_until = next_seq - 1 - outcome.kept as i64;
    store.save_compaction(&session.id, &outcome.summary, compacted_until)?;
    *history = outcome.history;

    observer.info(&format!(
        "Compacted {} messages (~{} tokens) into a summary; kept {} recent messages (~{} tokens).",
        outcome.summarized,
        before_tokens,
        outcome.kept,
        context::estimate_tokens(history),
    ));
    Ok(())
}

pub async fn run_chat(
    client: &Client,
    session: &Session,
    api_key: &str,
    store: &mut Store,
    mut options: SessionOptions,
    mut history: Vec<ChatMessage>,
    mut next_seq: i64,
) -> Result<()> {
    print_history(&history);
    println!(
        "Chatting with model '{}' (session {}, thinking: {}, stream: {}, native tools: ON). Type /help for commands, /quit to exit.",
        session.model,
        session.id,
        if options.thinking { "ON" } else { "OFF" },
        if options.stream { "ON" } else { "OFF" }
    );

    loop {
        let user_msg = prompt("\nYou: ")?;
        if is_exit(&user_msg) {
            break;
        }
        if user_msg.trim().is_empty() {
            continue;
        }
        if is_command(&user_msg) {
            if handle(&user_msg, &mut options, store, session, &history)? == Handled::Compact {
                compact_history(
                    client,
                    session,
                    api_key,
                    &mut history,
                    next_seq,
                    store,
                    &mut PrintObserver::default(),
                )
                .await?;
            }
            continue;
        }

        run_once(
            client,
            session,
            api_key,
            &options,
            &mut history,
            &mut next_seq,
            store,
            &user_msg,
        )
        .await?;
    }

    Ok(())
}
