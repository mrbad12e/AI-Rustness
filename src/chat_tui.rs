//! Full-screen chat front end.
//!
//! This module is the bridge between the `tui` crate (terminal/keyboard) and
//! the `chat` crate (HTTP/tool loop). The chat loop runs concurrently with the
//! event loop so the UI stays responsive while a request is in flight.

use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::Duration;

use anyhow::Result;
use agents::AgentStore;
use chat::{
    ChatMessage, ChatObserver, SessionOptions, complete, history_from_session, initial_history,
    system_prompt,
};
use commands::{COMMANDS, Command, ToggleArg, help_text, is_command, is_exit, read_skill};
use reqwest::Client;
use store::{LoadedSession, Session, Store};
use tokio::sync::oneshot;
use tui::{
    Action, App, CommandEntry, ContextLevel, ContextUsage, Event, EventReader, SessionChoice,
    Terminal, Update,
};

use crate::config::AgentsConfig;
use crate::repl::{activate_agent, compact_history, run_once_with};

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

    fn thinking_delta(&mut self, text: &str) {
        self.send(Update::ThinkingDelta(text.to_string()));
    }

    fn thinking_end(&mut self) {
        self.send(Update::ThinkingEnd);
    }

    fn assistant(&mut self, text: &str) {
        self.send(Update::Assistant(text.to_string()));
    }

    fn assistant_delta(&mut self, text: &str) {
        self.send(Update::AssistantDelta(text.to_string()));
    }

    fn assistant_end(&mut self) {
        self.send(Update::AssistantEnd);
    }

    fn tool_call(&mut self, name: &str, arguments: &str) {
        self.send(Update::ToolCall {
            name: name.to_string(),
            arguments: arguments.to_string(),
        });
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

/// The session's provider-reported window, or the conservative fallback for
/// sessions created before metadata detection (or providers that omit it).
fn session_context_window(session: &Session) -> usize {
    usize::try_from(session.context_window)
        .ok()
        .filter(|window| *window > 0)
        .unwrap_or(context::DEFAULT_CONTEXT_WINDOW)
}

/// Updates only the status-line gauge, without warning or triggering anything.
fn update_context_gauge(
    app: &mut App,
    history: &[ChatMessage],
    window: usize,
) -> context::ContextUsage {
    let usage = context::ContextUsage::new(context::estimate_tokens(history), window);
    // The UI crate has its own level enum so it stays independent of `context`.
    let level = match usage.level() {
        context::ContextLevel::Normal => ContextLevel::Normal,
        context::ContextLevel::Warning => ContextLevel::Warning,
        context::ContextLevel::Critical => ContextLevel::Critical,
    };
    app.apply(Update::ContextUsage(ContextUsage {
        text: usage.label(),
        level,
    }));
    usage
}

/// Updates the status-line gauge and warns once per severity crossing. Dropping
/// back to normal (e.g. after a compaction) re-arms the warning for later.
/// Returns `true` when usage just crossed upward into a warning level.
fn refresh_context_usage(
    app: &mut App,
    history: &[ChatMessage],
    alert: &mut context::ContextAlert,
    window: usize,
) -> bool {
    let usage = update_context_gauge(app, history, window);
    let Some(level) = alert.observe(usage.level()) else {
        return false;
    };
    // Compaction needs an older user turn to summarize. A single-turn session
    // (for example one giant tool result) has nowhere to split, so promising to
    // compact would only produce a "nothing to compact" no-op.
    if context::split_index(history, context::DEFAULT_KEEP_RECENT).is_none() {
        let headline = match level {
            context::ContextLevel::Critical => "Context is almost full",
            _ => "Context is getting full",
        };
        app.apply(Update::Warning(format!(
            "{} ({}), but there is no older user turn to compact. Start a new session with /new or trim this one with /rewind.",
            headline,
            usage.label()
        )));
        return false;
    }
    match level {
        context::ContextLevel::Warning => app.apply(Update::Warning(format!(
            "Context is getting full ({}). Compacting older messages automatically.",
            usage.label()
        ))),
        context::ContextLevel::Critical => app.apply(Update::Warning(format!(
            "Context is almost full ({}). Compacting older messages now.",
            usage.label()
        ))),
        context::ContextLevel::Normal => {}
    }
    true
}

/// Refreshes the gauge and, when usage has just crossed into warning territory,
/// runs a compaction before the next request. Returns `true` if the user quit
/// while it ran. A failed or useless compaction is not retried at the same
/// level: the alert only re-arms once usage falls back below the threshold.
#[allow(clippy::too_many_arguments)]
async fn auto_compact_on_threshold(
    client: &Client,
    session: &Session,
    api_key: &str,
    store: &mut Store,
    history: &mut Vec<ChatMessage>,
    next_seq: i64,
    updates_tx: &Sender<Update>,
    events: &Receiver<Event>,
    updates: &Receiver<Update>,
    app: &mut App,
    terminal: &mut Terminal,
    alert: &mut context::ContextAlert,
) -> Result<bool> {
    let window = session_context_window(session);
    if !refresh_context_usage(app, history, alert, window) || app.busy() {
        return Ok(false);
    }

    let quit = run_ui_compact(
        client,
        session,
        api_key,
        store,
        history,
        next_seq,
        updates_tx,
        events,
        updates,
        app,
        terminal,
    )
    .await?;
    if !quit {
        // Recompute after compaction; this also re-arms the alert when usage
        // fell back below the warning threshold.
        refresh_context_usage(app, history, alert, window);
    }
    Ok(quit)
}

#[derive(Default)]
struct Polled {
    submit: Option<String>,
    toggle_thinking: bool,
    open_sessions: bool,
    pick_session: Option<String>,
    rewind: Option<i64>,
    interrupt: bool,
    toggle_collapse: Option<usize>,
    agent_form_done: bool,
    quit: bool,
    /// Any key event or chat update changed what should be on screen.
    changed: bool,
}

/// State for an in-flight agent-form system-prompt generation.
struct AgentGeneration {
    /// The background task producing the generated system prompt.
    task: tokio::task::JoinHandle<()>,
    /// Receiver for the result (or cancellation).
    rx: oneshot::Receiver<anyhow::Result<String>>,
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
                    Some(Action::Interrupt) => {
                        polled.interrupt = true;
                        break;
                    }
                    Some(Action::ToggleCollapse(index)) => {
                        polled.toggle_collapse = Some(index);
                        break;
                    }
                    Some(Action::OpenSessions) => {
                        polled.open_sessions = true;
                        // Wait for the caller to supply the session list before
                        // consuming picker keys.
                        break;
                    }
                    Some(Action::PickSession(id)) => {
                        polled.pick_session = Some(id);
                        break;
                    }
                    Some(Action::PickRewind(seq)) => {
                        polled.rewind = Some(seq);
                        break;
                    }
                    Some(Action::AgentFormDone) => {
                        polled.agent_form_done = true;
                        break;
                    }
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

    if drain_updates(updates, app) {
        polled.changed = true;
    }

    polled
}

/// Applies every queued update, merging consecutive stream deltas so a burst of
/// tokens only reparses the Markdown once per frame.
fn drain_updates(updates: &Receiver<Update>, app: &mut App) -> bool {
    let mut changed = false;
    let mut assistant = String::new();
    let mut thinking = String::new();

    loop {
        match updates.try_recv() {
            Ok(Update::AssistantDelta(text)) => {
                // Preserve arrival order if reasoning and content interleave.
                if !thinking.is_empty() {
                    app.apply(Update::ThinkingDelta(std::mem::take(&mut thinking)));
                }
                assistant.push_str(&text);
                changed = true;
            }
            Ok(Update::ThinkingDelta(text)) => {
                if !assistant.is_empty() {
                    app.apply(Update::AssistantDelta(std::mem::take(&mut assistant)));
                }
                thinking.push_str(&text);
                changed = true;
            }
            Ok(update) => {
                flush_deltas(app, &mut assistant, &mut thinking);
                app.apply(update);
                changed = true;
            }
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
        }
    }

    flush_deltas(app, &mut assistant, &mut thinking);
    changed
}

fn flush_deltas(app: &mut App, assistant: &mut String, thinking: &mut String) {
    if !thinking.is_empty() {
        app.apply(Update::ThinkingDelta(std::mem::take(thinking)));
    }
    if !assistant.is_empty() {
        app.apply(Update::AssistantDelta(std::mem::take(assistant)));
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn run_chat(
    client: &Client,
    session: &Session,
    api_key: &str,
    cfg: &AgentsConfig,
    store: &mut Store,
    mut options: SessionOptions,
    mut history: Vec<ChatMessage>,
    mut next_seq: i64,
) -> Result<()> {
    let mut session = session.clone();
    let mut api_key = api_key.to_string();

    let mut terminal = Terminal::enter()?;
    let (reader, events) = EventReader::spawn()?;
    let (updates_tx, updates) = mpsc::channel::<Update>();

    let mut app = App::new(session_title(&session));
    app.set_thinking(options.thinking);
    app.set_stream(options.stream);
    app.set_commands(
        COMMANDS
            .iter()
            .map(|spec| CommandEntry {
                name: spec.name.to_string(),
                arguments: spec.arguments.to_string(),
                description: spec.description.to_string(),
            })
            .collect(),
    );
    seed_history(&mut app, &history);
    let mut context_alert = context::ContextAlert::default();
    if auto_compact_on_threshold(
        client,
        &session,
        &api_key,
        store,
        &mut history,
        next_seq,
        &updates_tx,
        &events,
        &updates,
        &mut app,
        &mut terminal,
        &mut context_alert,
    )
    .await?
    {
        drop(reader);
        return Ok(());
    }

    let mut dirty = true;
    let mut generation: Option<AgentGeneration> = None;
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
                toggle_thinking(&mut options, store, &session, &mut app)?;
            }
            dirty = true;
        }

        if polled.interrupt {
            app.apply(Update::Busy(false));
            app.apply(Update::Info("Interrupted.".to_string()));
            dirty = true;
        }

        if let Some(index) = polled.toggle_collapse {
            app.toggle_collapse(index);
            dirty = true;
        }

        if polled.open_sessions {
            open_session_picker(store, &mut app);
            dirty = true;
        }

        if let Some(target) = polled.pick_session {
            app.close_picker();
            if app.busy() {
                app.apply(Update::Warning(
                    "Wait for the current turn before switching sessions.".to_string(),
                ));
            } else {
                match switch_session(
                    store,
                    &target,
                    &mut app,
                    &mut session,
                    &mut api_key,
                    &mut options,
                    &mut history,
                    &mut next_seq,
                ) {
                    Ok(()) => {
                        context_alert = context::ContextAlert::default();
                        if auto_compact_on_threshold(
                            client,
                            &session,
                            &api_key,
                            store,
                            &mut history,
                            next_seq,
                            &updates_tx,
                            &events,
                            &updates,
                            &mut app,
                            &mut terminal,
                            &mut context_alert,
                        )
                        .await?
                        {
                            break;
                        }
                    }
                    Err(error) => app.apply(Update::Error(format!(
                        "Could not switch session: {:#}",
                        error
                    ))),
                }
            }
            dirty = true;
        }

        if let Some(seq) = polled.rewind {
            app.close_picker();
            if app.busy() {
                app.apply(Update::Warning(
                    "Wait for the current turn before rewinding.".to_string(),
                ));
            } else {
                match rewind_chat(store, &mut session, seq, &mut history, &mut next_seq) {
                    Ok(()) => {
                        // The old transcript no longer matches the history, so
                        // wipe it and seed the restored messages from scratch.
                        app.reset(session_title(&session));
                        seed_history(&mut app, &history);
                        // Rewinding is not a threshold crossing: update the gauge
                        // and seed the alert without warning or auto-compacting.
                        context_alert = context::ContextAlert::default();
                        let usage = update_context_gauge(
                            &mut app,
                            &history,
                            session_context_window(&session),
                        );
                        let _ = context_alert.observe(usage.level());
                        let remaining = history
                            .iter()
                            .filter(|message| message.role != "system")
                            .count();
                        app.apply(Update::Info(format!(
                            "Rewound to the selected turn; {} messages remain.",
                            remaining
                        )));
                    }
                    Err(error) => app.apply(Update::Error(format!(
                        "Could not rewind: {:#}",
                        error
                    ))),
                }
            }
            dirty = true;
        }

        if let Some(text) = polled.submit {
            if is_exit(&text) {
                break;
            }
            if is_command(&text) {
                let outcome = handle_command(
                    &text,
                    &mut options,
                    store,
                    &session,
                    &mut app,
                    history.len(),
                )?;
                match outcome {
                    CommandOutcome::Compact => {
                        let quit = run_ui_compact(
                            client,
                            &session,
                            &api_key,
                            store,
                            &mut history,
                            next_seq,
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
                        // A manual compaction never immediately triggers a second one.
                        refresh_context_usage(
                            &mut app,
                            &history,
                            &mut context_alert,
                            session_context_window(&session),
                        );
                    }
                    CommandOutcome::New => {
                        // Create a new session and reset the TUI state.
                        let new_session = create_new_session(
                            store,
                            &session,
                            &options,
                            &mut app,
                        )?;
                        let config = crate::config::load_config().map_err(|error| {
                            anyhow::anyhow!("{}", error)
                        })?;
                        let provider = config.get(&new_session.provider).ok_or_else(|| {
                            anyhow::anyhow!(
                                "provider '{}' is not in ~/.agents/config.json",
                                new_session.provider
                            )
                        })?;
                        session = new_session;
                        api_key = provider.key.clone();
                        options = SessionOptions::from_json(&session.options_json);
                        history = initial_history(&session);
                        next_seq = 1;
                        app.reset(session_title(&session));
                        app.set_thinking(options.thinking);
                        app.set_stream(options.stream);
                        seed_history(&mut app, &history);
                        app.apply(Update::Info(format!(
                            "Started new session {}.",
                            crate::short_session_id(&session.id)
                        )));
                    }
                    CommandOutcome::AgentActivated(ref agent_name) => {
                        // Apply the agent to the current session and reset the UI.
                        match activate_agent(
                            agent_name,
                            &mut session,
                            &mut history,
                            &mut next_seq,
                            &mut api_key,
                            &options,
                            cfg,
                            store,
                            &mut TuiObserver {
                                tx: updates_tx.clone(),
                            },
                        ) {
                            Ok(true) => {
                                app.reset(session_title(&session));
                                app.set_thinking(options.thinking);
                                app.set_stream(options.stream);
                                seed_history(&mut app, &history);
                                // A new session may have a different window;
                                // reseed the gauge without auto-compacting.
                                context_alert = context::ContextAlert::default();
                                let usage = update_context_gauge(
                                    &mut app,
                                    &history,
                                    session_context_window(&session),
                                );
                                let _ = context_alert.observe(usage.level());
                            }
                            Ok(false) => {}
                            Err(error) => app.apply(Update::Error(format!(
                                "Could not activate agent '{}': {:#}",
                                agent_name, error
                            ))),
                        }
                    }
                    CommandOutcome::None => {}
                }
            } else {
                let quit = run_ui_turn(
                    client,
                    &session,
                    &api_key,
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
                if auto_compact_on_threshold(
                    client,
                    &session,
                    &api_key,
                    store,
                    &mut history,
                    next_seq,
                    &updates_tx,
                    &events,
                    &updates,
                    &mut app,
                    &mut terminal,
                    &mut context_alert,
                )
                .await?
                {
                    break;
                }
            }
            dirty = true;
        }

        if polled.agent_form_done {
            // The user pressed a key on the Done screen: save the agent now so
            // the "saved successfully" message is actually visible before the
            // form is removed.
            if let Some(agent) = app.take_agent_form() {
                match agent_store_save(&agent) {
                    Ok(()) => {
                        app.apply(Update::Info(format!(
                            "Agent '{}' created with {} permission rule(s).",
                            agent.name,
                            agent.permissions.len()
                        )));
                    }
                    Err(error) => app.apply(Update::Error(format!(
                        "Could not save agent '{}': {:#}",
                        agent.name, error
                    ))),
                }
            }
            dirty = true;
        }

        // When the agent form is waiting on AI generation, start (or keep
        // running) a concurrent generation task so the UI stays responsive.
        if app.agent_form_needs_generation() {
            if generation.is_none() {
                let form = app.agent_form().unwrap().clone();
                let client = client.clone();
                let session = session.clone();
                let api_key = api_key.clone();
                let (tx, rx) = oneshot::channel();
                let task = tokio::spawn(async move {
                    let prompt = format!(
                        "You are a helpful assistant. Write a concise system prompt for an agent named \"{}\".\n\nDescription: {}\n\nReturn only the system prompt text, nothing else.",
                        form.name, form.description
                    );
                    let history = vec![ChatMessage {
                        role: "user".to_string(),
                        content: Some(prompt),
                        tool_call_id: None,
                        tool_calls: None,
                    }];
                    let result = complete(&client, &session, &api_key, &history).await;
                    let _ = tx.send(result);
                });
                generation = Some(AgentGeneration { task, rx });
            }

            if let Some(r#gen) = generation.as_mut() {
                // Try to receive the generation result without blocking.
                match r#gen.rx.try_recv() {
                    Ok(result) => {
                        match result {
                            Ok(system_prompt) => {
                                app.set_agent_generated_prompt(system_prompt);
                                dirty = true;
                            }
                            Err(error) => {
                                if let Some(form) = app.agent_form_mut() {
                                    form.generating = false;
                                    form.error = Some(format!("AI generation failed: {error:#}"));
                                }
                                dirty = true;
                            }
                        }
                        generation = None;
                    }
                    Err(oneshot::error::TryRecvError::Empty) => {
                        // Generation still in flight; keep the UI responsive.
                        dirty = true;
                    }
                    Err(oneshot::error::TryRecvError::Closed) => {
                        // The task vanished without sending a result. Clear the
                        // flag so the form does not spin on "Generating…".
                        if let Some(form) = app.agent_form_mut() {
                            form.generating = false;
                            form.error =
                                Some("AI generation was interrupted.".to_string());
                        }
                        generation = None;
                        dirty = true;
                    }
                }
            }
        } else {
            // Not generating: drop any in-flight task (e.g. user cancelled).
            if let Some(r#gen) = generation.take() {
                r#gen.task.abort();
            }
        }

        // Background shells change state and print without any chat update,
        // so keep repainting while one runs or the panel is open.
        if app.running_shells() > 0 || app.shell_picker().is_some() || app.agent_form().is_some() {
            dirty = true;
        }

        if dirty {
            app.tick();
            terminal.draw(&mut app)?;
            dirty = false;
        }
        tokio::time::sleep(Duration::from_millis(33)).await;
    }

    drop(reader);
    Ok(())
}

fn session_title(session: &Session) -> String {
    format!(
        "my-rust-harness  ·  {}  ·  session {}",
        session.model,
        crate::short_session_id(&session.id)
    )
}

fn open_session_picker(store: &Store, app: &mut App) {
    match store.list_sessions(100) {
        Ok(sessions) if sessions.is_empty() => {
            app.apply(Update::Info("No saved sessions yet.".to_string()));
        }
        Ok(sessions) => {
            let items = sessions
                .into_iter()
                .map(|session| SessionChoice {
                    id: session.id,
                    title: if session.title.is_empty() {
                        "(untitled)".to_string()
                    } else {
                        session.title
                    },
                    detail: format!(
                        "{} msgs · {} · {}",
                        session.message_count,
                        crate::clip(&session.model, 24),
                        session.updated_at
                    ),
                })
                .collect();
            app.apply(Update::Sessions(items));
        }
        Err(error) => app.apply(Update::Error(format!(
            "Could not list sessions: {:#}",
            error
        ))),
    }
}

#[allow(clippy::too_many_arguments)]
fn switch_session(
    store: &mut Store,
    target: &str,
    app: &mut App,
    session: &mut Session,
    api_key: &mut String,
    options: &mut SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
) -> Result<()> {
    let config = crate::config::load_config().map_err(|error| anyhow::anyhow!("{}", error))?;
    let LoadedSession {
        session: loaded,
        messages,
    } = store.load_session(target)?;
    let provider = config.get(&loaded.provider).ok_or_else(|| {
        anyhow::anyhow!(
            "provider '{}' is not in ~/.agents/config.json",
            loaded.provider
        )
    })?;
    let (loaded_history, loaded_seq) = history_from_session(&loaded, &messages)?;

    *api_key = provider.key.clone();
    *options = SessionOptions::from_json(&loaded.options_json);
    *history = loaded_history;
    *next_seq = loaded_seq;
    *session = loaded;
    crate::remember_active(&session.provider, &session.base_url, &session.model);

    app.reset(session_title(session));
    app.set_thinking(options.thinking);
    app.set_stream(options.stream);
    seed_history(app, history);
    app.apply(Update::Info(format!(
        "Switched to session {} ({} messages).",
        crate::short_session_id(&session.id),
        history
            .iter()
            .filter(|message| message.role != "system")
            .count()
    )));

    if let Ok(cwd) = std::env::current_dir() {
        let cwd = cwd.canonicalize().unwrap_or(cwd);
        if cwd.to_string_lossy() != session.cwd {
            app.apply(Update::Warning(format!(
                "Session was created in {}; relative tool paths may not match.",
                session.cwd
            )));
        }
    }

    Ok(())
}

fn create_new_session(
    store: &mut Store,
    current: &Session,
    options: &SessionOptions,
    app: &mut App,
) -> Result<Session> {
    let system_prompt = system_prompt();
    let options_json = options.to_json();
    let cwd = std::env::current_dir()
        .map(|cwd| cwd.canonicalize().unwrap_or(cwd).display().to_string())
        .unwrap_or_else(|_| ".".to_string());
    let new_session = store.create_session(store::NewSession {
        provider: &current.provider,
        base_url: &current.base_url,
        model: &current.model,
        cwd: &cwd,
        system_prompt: &system_prompt,
        options_json: &options_json,
        context_window: current.context_window,
        // A fresh session has no active agent, so it starts unrestricted.
        permissions: &[],
    })?;
    app.apply(Update::Info(format!(
        "Created new session {}.",
        crate::short_session_id(&new_session.id)
    )));
    Ok(new_session)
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

    let mut dirty = false;
    let outcome = loop {
        tokio::select! {
            result = &mut turn => break result,
            _ = tokio::time::sleep(Duration::from_millis(33)) => {
                if drain_updates(updates, app) {
                    dirty = true;
                }
                loop {
                    match events.try_recv() {
                        Ok(event) => {
                            // Any event can change scroll position or input
                            // even when it returns no `Action`, so repaint.
                            dirty = true;
                            match app.handle_event(event) {
                                Some(Action::Quit) => {
                                    app.apply(Update::Busy(false));
                                    return Ok(true);
                                }
                                Some(Action::Interrupt) => {
                                    // User pressed ESC while a turn is in flight:
                                    // stop polling the turn future so it is
                                    // cancelled, then fall through to cleanup.
                                    app.apply(Update::Busy(false));
                                    app.apply(Update::Info("Interrupted.".to_string()));
                                    return Ok(false);
                                }
                                Some(Action::ToggleCollapse(index)) => {
                                    app.toggle_collapse(index);
                                    dirty = true;
                                }
                                _other => {}
                            }
                        }
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => {
                            app.apply(Update::Busy(false));
                            return Ok(true);
                        }
                    }
                }
                if dirty {
                    app.tick();
                    terminal.draw(app)?;
                    dirty = false;
                }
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

/// Runs `/compact` while keeping the TUI responsive and cancellable with
/// Ctrl-C. Returns `true` when the user quit.
#[allow(clippy::too_many_arguments)]
async fn run_ui_compact(
    client: &Client,
    session: &Session,
    api_key: &str,
    store: &mut Store,
    history: &mut Vec<ChatMessage>,
    next_seq: i64,
    updates_tx: &Sender<Update>,
    events: &Receiver<Event>,
    updates: &Receiver<Update>,
    app: &mut App,
    terminal: &mut Terminal,
) -> Result<bool> {
    app.apply(Update::Info(
        "Compacting older messages into a summary…".to_string(),
    ));
    app.apply(Update::Busy(true));
    app.tick();
    terminal.draw(app)?;

    let mut observer = TuiObserver {
        tx: updates_tx.clone(),
    };
    let task = compact_history(
        client,
        session,
        api_key,
        history,
        next_seq,
        store,
        &mut observer,
    );
    tokio::pin!(task);

    let quit = loop {
        tokio::select! {
            _ = &mut task => break false,
            _ = tokio::time::sleep(Duration::from_millis(33)) => {
                drain_updates(updates, app);
                let mut quit = false;
                loop {
                    match events.try_recv() {
                        Ok(event) => {
                            match app.handle_event(event) {
                                Some(Action::Quit) => {
                                    quit = true;
                                    break;
                                }
                                Some(Action::ToggleCollapse(index)) => {
                                    app.toggle_collapse(index);
                                }
                                _other => {}
                            }
                        }
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => {
                            quit = true;
                            break;
                        }
                    }
                }
                if quit {
                    break true;
                }
                app.tick();
                terminal.draw(app)?;
            }
        }
    };

    drain_updates(updates, app);
    app.apply(Update::Busy(false));
    app.tick();
    terminal.draw(app)?;
    Ok(quit)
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

fn set_stream(
    desired: bool,
    options: &mut SessionOptions,
    store: &mut Store,
    session: &Session,
    app: &mut App,
) -> Result<()> {
    options.stream = desired;
    store.update_options(&session.id, &options.to_json())?;
    app.set_stream(desired);
    app.apply(Update::Info(format!(
        "Streaming mode {}.",
        if desired { "ON" } else { "OFF" }
    )));
    Ok(())
}

/// Applies one slash command to the UI. Returns `true` when the caller should
/// run `/compact` (it needs the chat client and the live history).
fn handle_command(
    input: &str,
    options: &mut SessionOptions,
    store: &mut Store,
    session: &Session,
    app: &mut App,
    history_len: usize,
) -> Result<CommandOutcome> {
    let Some(command) = Command::parse(input) else {
        return Ok(CommandOutcome::None);
    };

    match command {
        Command::Compact => return Ok(CommandOutcome::Compact),
        Command::Rewind => open_rewind(store, &session.id, app),
        Command::Init => app.apply(Update::Info(
            "/init is not implemented yet.".to_string(),
        )),
        Command::History => {
            app.apply(Update::Info(format!(
                "{} messages in this session. Use ↑/↓, PgUp/PgDn, Shift-↑/↓, or Ctrl-Home/Ctrl-End to scroll. Ctrl-S or /sessions opens the session picker. Shift-Enter adds a newline to the input.",
                history_len
            )));
        }
        Command::Sessions => {
            open_session_picker(store, app);
        }
        Command::Skill(name) => {
            if name.is_empty() {
                app.apply(Update::Error(
                    "Usage: /skill:<skill-name> or /skill <skill-name>".to_string(),
                ));
            } else {
                match read_skill(&name) {
                    Ok(content) => {
                        app.apply(Update::Info(format!("\n=== Skill: {} ===\n{}", name, content)));
                    }
                    Err(error) => {
                        app.apply(Update::Error(format!(
                            "Could not read skill '{}': {}",
                            name, error
                        )));
                    }
                }
            }
        }
        Command::Agent(subcommand) => match subcommand {
            commands::AgentSubcommand::List => {
                match agent_store_list(app) {
                    Ok(()) => {}
                    Err(error) => app.apply(Update::Error(format!(
                        "Could not list agents: {:#}",
                        error
                    ))),
                }
            }
            commands::AgentSubcommand::Show(name) => {
                match agent_store_show(&name, app) {
                    Ok(()) => {}
                    Err(error) => app.apply(Update::Error(format!(
                        "Could not show agent '{}': {:#}",
                        name, error
                    ))),
                }
            }
            commands::AgentSubcommand::Activate(name) => {
                return Ok(CommandOutcome::AgentActivated(name));
            }
            commands::AgentSubcommand::Add(name) => match agent_store_contains(&name) {
                Ok(true) => app.apply(Update::Info(format!(
                    "Agent '{}' already exists. Use /agents edit <name> in the REPL to change it.",
                    name
                ))),
                Ok(false) => {
                    app.start_agent_form();
                    // Seed the name field with the name from the command line.
                    if let Some(form) = app.agent_form_mut() {
                        form.name = name.clone();
                        app.set_input(&name);
                    }
                }
                Err(error) => app.apply(Update::Error(format!(
                    "Could not check for an existing agent named '{}': {:#}",
                    name, error
                ))),
            },
            commands::AgentSubcommand::Remove(_name) => {
                app.apply(Update::Info(
                    "Agent removal is not yet available in the TUI. Use /agents remove <name> in the REPL."
                        .to_string(),
                ));
            }
            commands::AgentSubcommand::Edit(_name) => {
                app.apply(Update::Info(
                    "Agent editing is not yet available in the TUI. Use /agents edit <name> in the REPL."
                        .to_string(),
                ));
            }
            commands::AgentSubcommand::Unknown(usage) => {
                app.apply(Update::Error(format!(
                    "Unknown agent command '{}'. Try /help.",
                    usage
                )));
            }
        },
        Command::New => {
            app.apply(Update::Info("Starting a new conversation session...".to_string()));
            return Ok(CommandOutcome::New);
        }
        Command::Help => {
            app.apply(Update::Info(format!(
                "{}\n\nTUI: Enter send · Shift-Enter newline · ↑↓/PgUp/PgDn scroll · Shift-↑/↓ half page · Ctrl-Home/End top/bottom · Ctrl-S sessions · Ctrl-T thinking · Ctrl-C quit · type / for commands",
                help_text()
            )));
        }
        Command::Stream(ToggleArg::Toggle) => {
            set_stream(!options.stream, options, store, session, app)?;
        }
        Command::Stream(ToggleArg::On) => {
            set_stream(true, options, store, session, app)?;
        }
        Command::Stream(ToggleArg::Off) => {
            set_stream(false, options, store, session, app)?;
        }
        Command::Stream(ToggleArg::Invalid(value)) => {
            app.apply(Update::Error(format!(
                "Unknown value '{}'. Usage: /stream [on|off]",
                value
            )));
        }
        Command::Unknown(name) => {
            app.apply(Update::Error(format!(
                "Unknown command '{}'. Try /help.",
                name
            )));
        }
    }

    Ok(CommandOutcome::None)
}

/// Lists all agents in the TUI via an info update.
fn agent_store_list(app: &mut App) -> Result<()> {
    let agent_store = AgentStore::open()?;
    let agents = agent_store.list()?;
    if agents.is_empty() {
        app.apply(Update::Info(
            "No agents found. Create one with /agents add <name> in the REPL.".to_string(),
        ));
    } else {
        let mut text = "Agents:\n".to_string();
        for agent in &agents {
            let model = agent.model.as_deref().unwrap_or("-");
            let provider = agent.provider.as_deref().unwrap_or("-");
            text.push_str(&format!(
                "  {} — {} (model: {}, provider: {})\n",
                agent.name, agent.description, model, provider
            ));
        }
        app.apply(Update::Info(text));
    }
    Ok(())
}

/// Shows a single agent's details in the TUI via an info update.
fn agent_store_show(name: &str, app: &mut App) -> Result<()> {
    let agent_store = AgentStore::open()?;
    match agent_store.get(name)? {
        Some(agent) => {
            let text = format!(
                "\n=== Agent: {} ===\nDescription: {}\nSystem prompt:\n{}\nModel: {}\nProvider: {}\nCreated: {}\nUpdated: {}",
                agent.name,
                agent.description,
                agent.system_prompt,
                agent.model.as_deref().unwrap_or("<keep current>"),
                agent.provider.as_deref().unwrap_or("<keep current>"),
                agent.created_at,
                agent.updated_at
            );
            app.apply(Update::Info(text));
        }
        None => app.apply(Update::Info(format!("Agent '{}' not found.", name))),
    }
    Ok(())
}

/// Saves a newly created agent definition, refusing to overwrite an existing
/// one (the REPL has the same rule: `/agents edit` changes an agent).
fn agent_store_save(agent: &agents::Agent) -> Result<()> {
    let agent_store = AgentStore::open()?;
    if agent_store.get(&agent.name)?.is_some() {
        anyhow::bail!("an agent named '{}' already exists", agent.name);
    }
    agent_store.save(agent)
}

/// Returns whether an agent definition with this name already exists.
fn agent_store_contains(name: &str) -> Result<bool> {
    Ok(AgentStore::open()?.get(name)?.is_some())
}

/// Outcome of handling a slash command in the TUI.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CommandOutcome {
    None,
    Compact,
    New,
    /// Activate an agent; carries the agent name.
    AgentActivated(String),
}

/// Lists every stored user turn, including ones hidden by a compaction, and
/// opens the rewind picker. The picker's ids are the messages' `seq` values.
fn open_rewind(store: &Store, session_id: &str, app: &mut App) {
    match store.rewind_points(session_id) {
        Ok(points) if points.is_empty() => {
            app.apply(Update::Info(
                "No earlier messages to rewind to.".to_string(),
            ));
        }
        Ok(points) => {
            let items = points
                .into_iter()
                .enumerate()
                .map(|(index, point)| SessionChoice {
                    id: point.seq.to_string(),
                    title: point.preview,
                    detail: format!("turn {} · seq {}", index + 1, point.seq),
                })
                .collect();
            app.apply(Update::Rewind(items));
        }
        Err(error) => app.apply(Update::Error(format!(
            "Could not list rewind points: {:#}",
            error
        ))),
    }
}

/// Truncates the stored transcript and reloads the in-memory history from it,
/// so compaction state and `next_seq` stay consistent after a rewind.
fn rewind_chat(
    store: &mut Store,
    session: &mut Session,
    seq: i64,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
) -> Result<()> {
    store.rewind_session(&session.id, seq)?;
    let loaded = store.load_session(&session.id)?;
    let (rewound, seq_after) = history_from_session(&loaded.session, &loaded.messages)?;
    *session = loaded.session;
    *history = rewound;
    *next_seq = seq_after;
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
                if let Some(content) = message.content.as_deref().filter(|c| !c.trim().is_empty()) {
                    app.apply(Update::Assistant(content.to_string()));
                }
                if let Some(calls) = &message.tool_calls {
                    for call in calls {
                        app.apply(Update::ToolCall {
                            name: call.function.name.clone(),
                            arguments: crate::clip(&call.function.arguments, 400),
                        });
                    }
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
