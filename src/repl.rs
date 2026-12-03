//! Interactive REPL: reads prompts, dispatches slash commands, and drives one
//! chat turn at a time. All conversation logic lives in the `chat` crate.

use anyhow::Result;
use chat::{ChatMessage, ChatObserver, PrintObserver, SessionOptions, run_turn};
use commands::{handle, is_command, is_exit, print_history};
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
        "Chatting with model '{}' (session {}, thinking: {}, stream: {}, native tools: ON). Type 'exit' or /help.",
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
            handle(&user_msg, &mut options, store, session, &history)?;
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
