//! Full-screen chat front end.
//!
//! This module is the bridge between the `tui` crate (terminal/keyboard) and
//! the `chat` crate (HTTP/tool loop). The chat loop runs concurrently with the
//! event loop so the UI stays responsive while a request is in flight.

use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::Duration;

use anyhow::Result;
use chat::{ChatMessage, ChatObserver, SessionOptions};
use commands::{Command, HELP, ThinkingArg, is_command, is_exit};
use reqwest::Client;
use store::{Session, Store};
use tui::{Action, App, Event, EventReader, Terminal, Update};

use crate::repl::run_once_with;

struct TuiObserver {
    tx: Sender<Update>,
}

impl TuiObserver {
    fn send(&self, update: Update) {
        let _ = self.tx.send(update);
    }
}

impl ChatObserver for TuiObserver {
    fn thinking(&mut self, text: &str) {
        self.send(Update::Thinking(text.to_string()));
    }

    fn assistant(&mut self, text: &str) {
        self.send(Update::Assistant(text.to_string()));
    }

    fn tool_result(&mut self, name: &str, text: &str, is_error: bool) {
        self.send(Update::Tool {
            name: name.to_string(),
            text: text.to_string(),
            is_error,
        });
    }

    fn error(&mut self, text: &str) {
        self.send(Update::Error(text.to_string()));
    }

    fn warning(&mut self, text: &str) {
        self.send(Update::Warning(text.to_string()));
    }
}

#[derive(Default)]
struct Polled {
    submit: Option<String>,
    toggle_thinking: bool,
    quit: bool,
    /// Any key event or chat update changed what should be on screen.
    changed: bool,
}

/// Drains pending keyboard and chat events without blocking.
fn poll_ui(events: &Receiver<Event>, updates: &Receiver<Update>, app: &mut App) -> Polled {
    let mut polled = Polled::default();

    loop {
        match events.try_recv() {
            Ok(event) => {
                polled.changed = true;
                match app.handle_event(event) {
                    Some(Action::Submit(text)) => polled.submit = Some(text),
                    Some(Action::Quit) => {
                        polled.quit = true;
                        break;
                    }
                    Some(Action::ToggleThinking) => polled.toggle_thinking = true,
                    None => {}
                }
            }
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Disconnected) => {
                polled.quit = true;
                break;
            }
        }
    }

    while let Ok(update) = updates.try_recv() {
        polled.changed = true;
        app.apply(update);
    }

    polled
}

#[allow(clippy::too_many_arguments)]
pub async fn run_chat(
    client: &Client,
    session: &Session,
    api_key: &str,
    store: &mut Store,
    mut options: SessionOptions,
    mut history: Vec<ChatMessage>,
    mut next_seq: i64,
) -> Result<()> {
    let mut terminal = Terminal::enter()?;
    let (reader, events) = EventReader::spawn()?;
    let (updates_tx, updates) = mpsc::channel::<Update>();

    let mut app = App::new(format!(
        "my-rust-harness  ·  {}  ·  session {}",
        session.model,
        crate::short_session_id(&session.id)
    ));
    app.set_thinking(options.thinking);
    seed_history(&mut app, &history);

    let mut dirty = true;
    loop {
        let polled = poll_ui(&events, &updates, &mut app);
        if polled.quit {
            break;
        }
        if polled.changed {
            dirty = true;
        }

        if polled.toggle_thinking {
            if app.busy() {
                app.apply(Update::Warning(
                    "Wait for the current turn before changing thinking mode.".to_string(),
                ));
            } else {
                toggle_thinking(&mut options, store, session, &mut app)?;
            }
            dirty = true;
        }

        if let Some(text) = polled.submit {
            if is_exit(&text) {
                break;
            }
            if is_command(&text) {
                handle_command(&text, &mut options, store, session, &mut app, history.len())?;
            } else {
                let quit = run_ui_turn(
                    client,
                    session,
                    api_key,
                    &options,
                    &mut history,
                    &mut next_seq,
                    store,
                    &text,
                    &updates_tx,
                    &events,
                    &updates,
                    &mut app,
                    &mut terminal,
                )
                .await?;
                if quit {
                    break;
                }
            }
            dirty = true;
        }

        if dirty {
            app.tick();
            terminal.draw(&app)?;
            dirty = false;
        }
        tokio::time::sleep(Duration::from_millis(33)).await;
    }

    drop(reader);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_ui_turn(
    client: &Client,
    session: &Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    text: &str,
    updates_tx: &Sender<Update>,
    events: &Receiver<Event>,
    updates: &Receiver<Update>,
    app: &mut App,
    terminal: &mut Terminal,
) -> Result<bool> {
    app.apply(Update::User(text.to_string()));
    app.apply(Update::Busy(true));
    app.tick();
    terminal.draw(app)?;

    let mut observer = TuiObserver {
        tx: updates_tx.clone(),
    };
    let turn = run_once_with(
        client,
        session,
        api_key,
        options,
        history,
        next_seq,
        store,
        text,
        &mut observer,
    );
    tokio::pin!(turn);

    let outcome = loop {
        tokio::select! {
            result = &mut turn => break result,
            _ = tokio::time::sleep(Duration::from_millis(33)) => {
                while let Ok(update) = updates.try_recv() {
                    app.apply(update);
                }
                loop {
                    match events.try_recv() {
                        Ok(event) => {
                            if let Some(Action::Quit) = app.handle_event(event) {
                                app.apply(Update::Busy(false));
                                return Ok(true);
                            }
                        }
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => {
                            app.apply(Update::Busy(false));
                            return Ok(true);
                        }
                    }
                }
                app.tick();
                terminal.draw(app)?;
            }
        }
    };

    app.apply(Update::Busy(false));
    if let Err(error) = outcome {
        app.apply(Update::Error(format!("{:#}", error)));
    }
    app.tick();
    terminal.draw(app)?;
    Ok(false)
}

fn set_thinking(
    desired: bool,
    options: &mut SessionOptions,
    store: &mut Store,
    session: &Session,
    app: &mut App,
) -> Result<()> {
    options.thinking = desired;
    store.update_options(&session.id, &options.to_json())?;
    app.set_thinking(desired);
    app.apply(Update::Info(format!(
        "Thinking mode {}.",
        if desired { "ON" } else { "OFF" }
    )));
    Ok(())
}

fn toggle_thinking(
    options: &mut SessionOptions,
    store: &mut Store,
    session: &Session,
    app: &mut App,
) -> Result<()> {
    set_thinking(!options.thinking, options, store, session, app)
}

fn handle_command(
    input: &str,
    options: &mut SessionOptions,
    store: &mut Store,
    session: &Session,
    app: &mut App,
    history_len: usize,
) -> Result<()> {
    let Some(command) = Command::parse(input) else {
        return Ok(());
    };

    match command {
        Command::Thinking(ThinkingArg::Toggle) => {
            toggle_thinking(options, store, session, app)?;
        }
        Command::Thinking(ThinkingArg::On) => {
            set_thinking(true, options, store, session, app)?;
        }
        Command::Thinking(ThinkingArg::Off) => {
            set_thinking(false, options, store, session, app)?;
        }
        Command::Thinking(ThinkingArg::Invalid(value)) => {
            app.apply(Update::Error(format!(
                "Unknown value '{}'. Usage: /thinking [on|off]",
                value
            )));
        }
        Command::History => {
            app.apply(Update::Info(format!(
                "{} messages in this session. Use ↑/↓ or PgUp/PgDn to scroll, or `exit` to quit.",
                history_len
            )));
        }
        Command::Help => {
            app.apply(Update::Info(format!(
                "{}\nTUI: Enter send · ↑/↓ scroll · PgUp/PgDn page · Ctrl-T thinking · Ctrl-C quit",
                HELP
            )));
        }
        Command::Unknown(name) => {
            app.apply(Update::Error(format!(
                "Unknown command '{}'. Try /help.",
                name
            )));
        }
    }

    Ok(())
}

fn seed_history(app: &mut App, history: &[ChatMessage]) {
    for message in history {
        match message.role.as_str() {
            "user" => {
                if let Some(content) = &message.content {
                    app.apply(Update::User(content.clone()));
                }
            }
            "assistant" => {
                if let Some(calls) = &message.tool_calls {
                    for call in calls {
                        app.apply(Update::Info(format!(
                            "Assistant -> {}({})",
                            call.function.name,
                            crate::clip(&call.function.arguments, 120)
                        )));
                    }
                }
                if let Some(content) = message.content.as_deref().filter(|c| !c.trim().is_empty()) {
                    app.apply(Update::Assistant(content.to_string()));
                }
            }
            "tool" => {
                app.apply(Update::Tool {
                    name: "tool".to_string(),
                    text: message.content.clone().unwrap_or_default(),
                    is_error: false,
                });
            }
            _ => {}
        }
    }
}
