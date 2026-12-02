//! Interactive REPL: reads prompts, dispatches slash commands, and drives one
//! chat turn at a time. All conversation logic lives in the `chat` crate.

use anyhow::Result;
use chat::{run_turn, ChatMessage, SessionOptions};
use reqwest::Client;
use store::{NewMessage, Session, Store};

use crate::commands;
use crate::prompt::prompt;

pub async fn run_chat(
    client: &Client,
    session: &Session,
    api_key: &str,
    store: &mut Store,
    mut options: SessionOptions,
    mut history: Vec<ChatMessage>,
    mut next_seq: i64,
) -> Result<()> {
    commands::print_history(&history);
    println!(
        "Chatting with model '{}' (session {}, thinking: {}, stream: {}, native tools: ON). Type 'exit' or /help.",
        session.model,
        session.id,
        if options.thinking { "ON" } else { "OFF" },
        if options.stream { "ON" } else { "OFF" }
    );

    loop {
        let user_msg = prompt("\nYou: ")?;
        if commands::is_exit(&user_msg) {
            break;
        }
        if user_msg.trim().is_empty() {
            continue;
        }
        if commands::is_command(&user_msg) {
            commands::handle(&user_msg, &mut options, store, session, &history)?;
            continue;
        }

        history.push(ChatMessage {
            role: "user".to_string(),
            content: Some(user_msg.clone()),
            tool_call_id: None,
            tool_calls: None,
        });
        store.append_message(&session.id, next_seq, &NewMessage::user(&user_msg))?;
        next_seq += 1;

        run_turn(
            client,
            session,
            api_key,
            &options,
            &mut history,
            &mut next_seq,
            store,
        )
        .await?;
    }

    Ok(())
}