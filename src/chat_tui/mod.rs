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
    CancelToken, ChatMessage, ChatObserver, SessionOptions, Steering, SubagentEvent, SubagentInfo,
    complete, history_from_session, initial_history, system_prompt,
};
use commands::{COMMANDS, Command, ToggleArg, help_text, is_command, is_exit};
use reqwest::Client;
use store::{LoadedSession, NewMessage, Session, Store};
use tokio::sync::oneshot;
use tui::{
    Action, App, CommandEntry, ContextLevel, ContextUsage, Event, EventReader, SessionChoice,
    Terminal, Todos, Update,
};

use crate::config::AgentsConfig;
use crate::models::fetch_models_timeout;
use crate::repl::{activate_agent, compact_history, run_once_with, window_suffix};

/// Bridge the `todo` crate's mutation listener to the TUI's update channel.
///
/// The listener runs inside whichever thread performs the mutation (a tool call
/// runs on a blocking worker), so it only sends a snapshot: the UI parses it and
/// repaints on its own thread, and a disconnected channel is ignored because
/// the alternative is a panic on a thread that is merely finishing a tool call.
fn publish_todos(updates_tx: Sender<Update>) {
    let tx = updates_tx;
    todo::todo_api().set_listener(Some(std::sync::Arc::new(move |snapshot| {
        if let Some(todos) = Todos::from_json(&snapshot.to_json()) {
            let _ = tx.send(Update::Todos(todos));
        }
    })));
}

/// How long a cancelled turn gets to reach its next tool boundary and write
/// its cancellation rows before the future is dropped.
const GRACE_PERIOD: std::time::Duration = std::time::Duration::from_secs(5);

struct TuiObserver {
    tx: Sender<Update>,
    /// The id of the sub-agent run whose events are currently being forwarded,
    /// if any. `DelegationObserver` is child-scoped, so every event between
    /// `subagent_started` and `subagent_finished` belongs to this child.
    current_child: Option<String>,
}

impl TuiObserver {
    fn send(&self, update: Update) {
        let _ = self.tx.send(update);
    }
}

impl ChatObserver for TuiObserver {
    fn attribution(&mut self, who: &str) {
        self.send(Update::Attribution(who.to_string()));
    }

    fn attribution_end(&mut self) {
        self.send(Update::AttributionEnd);
    }

    fn subagent_started(&mut self, child: &SubagentInfo) {
        self.current_child = Some(child.id.clone());
        self.send(Update::SubagentStarted(tui::SubagentRow {
            id: child.id.clone(),
            agent: child.agent.clone(),
            provider: child.provider.clone(),
            model: child.model.clone(),
            task: child.task.clone(),
            status: tui::SubagentStatus::Running,
            steps: 0,
            last: String::new(),
        }));
    }

    fn subagent_event(&mut self, event: &SubagentEvent) {
        let Some(id) = self.current_child.clone() else {
            return;
        };
        match event {
            SubagentEvent::ToolCall { tool, detail } => {
                self.send(Update::SubagentEvent {
                    id: id.clone(),
                    event: tui::SubagentEventView::ToolCall {
                        tool: tool.clone(),
                        detail: detail.clone(),
                    },
                });
            }
            SubagentEvent::Message { text } => {
                self.send(Update::SubagentEvent {
                    id: id.clone(),
                    event: tui::SubagentEventView::Message {
                        text: text.clone(),
                    },
                });
            }
            SubagentEvent::Warning { text } => {
                self.send(Update::SubagentEvent {
                    id: id.clone(),
                    event: tui::SubagentEventView::Warning {
                        text: text.clone(),
                    },
                });
            }
        }
    }

    fn subagent_finished(&mut self, _child: &SubagentInfo, steps: usize, stopped: Option<&str>) {
        let Some(id) = self.current_child.take() else {
            return;
        };
        self.send(Update::SubagentFinished {
            id,
            steps,
            stopped: stopped.map(str::to_string),
        });
    }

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

    fn steering(&mut self, text: &str) {
        self.send(Update::Steered {
            text: text.to_string(),
        });
    }
}

/// Asks the TUI for permission to run a tool.
///
/// The turn future polls this every 20 ms, so the UI event loop stays live and
/// `y`/`a`/`n` can answer the prompt. `asked` remembers the question currently
/// on screen so the panel appears once per *question* instead of on every poll —
/// a plain "already asked" flag raised the panel for the first `ask` of a turn
/// and then swallowed every later one, leaving the next tool to wait out the
/// 300 s approval timeout with nothing on screen.
pub(crate) struct TuiApprover {
    tx: Sender<Update>,
    answers: std::sync::mpsc::Receiver<permissions::Approval>,
    /// `(tool, summary)` of the prompt currently displayed, if any.
    asked: Option<(String, String)>,
}

impl TuiApprover {
    pub(crate) fn new(tx: Sender<Update>) -> (Self, std::sync::mpsc::Sender<permissions::Approval>) {
        let (answer_tx, answer_rx) = std::sync::mpsc::channel();
        (
            Self {
                tx,
                answers: answer_rx,
                asked: None,
            },
            answer_tx,
        )
    }
}

impl permissions::Approver for TuiApprover {
    fn poll(
        &mut self,
        request: &permissions::ApprovalRequest<'_>,
    ) -> Option<permissions::Approval> {
        if let Some(answer) = self.answers.try_recv().ok() {
            // The panel that produced this answer is gone; the next question
            // (this one again, after a denial, or a different tool in the same
            // turn) has to raise a fresh one.
            self.asked = None;
            return Some(answer);
        }

        let question = (request.tool.to_string(), request.summary());
        if self.asked.as_ref() != Some(&question) {
            self.asked = Some(question.clone());
            let _ = self.tx.send(Update::Permission {
                tool: question.0,
                summary: question.1,
                grant: request.grant_summary(),
            });
        }
        None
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
    /// Text the user submitted while a turn was running; it has already been
    /// cleared from the input. Delivered to the turn that is running.
    steer: Option<String>,
    /// Text this call removed from the shared steering queue (the turn ended
    /// before reading it), so the caller owns it again.
    steer_drained: Vec<String>,
    toggle_thinking: bool,
    toggle_mouse_capture: bool,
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
fn poll_ui(
    events: &Receiver<Event>,
    updates: &Receiver<Update>,
    app: &mut App,
    steering: Option<&Steering>,
) -> Polled {
    let mut polled = Polled::default();

    loop {
        match events.try_recv() {
            Ok(event) => {
                // Only repaint for events that can change the screen; pointer
                // motion and key releases would otherwise relayout the whole
                // transcript for nothing.
                polled.changed |= app.event_changes_screen(&event);
                match app.handle_event(event) {
                    Some(Action::Submit(text)) => polled.submit = Some(text),
                    Some(Action::Steer(text)) => polled.steer = Some(text),
                    Some(Action::Quit) => {
                        polled.quit = true;
                        break;
                    }
                    Some(Action::ToggleThinking) => polled.toggle_thinking = true,
                    Some(Action::ToggleMouseCapture) => {
                        polled.toggle_mouse_capture = true;
                        break;
                    }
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
                    // No turn is running here, so there is nothing to answer.
                    Some(Action::Permission(_)) => {}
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

    // Anything the turn did not get to read is the caller's again: it must be
    // delivered to the next turn instead of lingering in the queue.
    if let Some(steering) = steering {
        polled.steer_drained = steering.drain();
        if !polled.steer_drained.is_empty() {
            polled.changed = true;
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
    set_skill_entries(&mut app);
    set_mention_entries(&mut app);
    // Watch the model's TODO list so a plan is visible while it is worked on.
    publish_todos(updates_tx.clone());
    app.set_todos(
        Todos::from_json(&todo::todo_api().snapshot_json()).unwrap_or_default(),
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
    let mut provider_flow: Option<ProviderFlow> = None;
    let mut pending_skill_remove: Option<String> = None;
    let mut pending_skill_edit: Option<String> = None;
    // Steering messages typed while a turn is running. They are delivered into
    // that turn; failed turns hand their undelivered text back here.
    let mut steer_queue: Vec<String> = Vec::new();
    // Shared with the running turn so Enter can hand it new instructions. It is
    // created before the loop because `poll_ui` drains whatever a turn left
    // behind (for example when it was cancelled or interrupted).
    let steering = Steering::default();
    // One cancellation token for the whole app loop. It is reset before every
    // turn and cancelled on Esc.
    let cancel = CancelToken::default();
    loop {
        let polled = poll_ui(&events, &updates, &mut app, Some(&steering));
        if polled.quit {
            break;
        }
        if polled.changed {
            dirty = true;
        }

        // Text the user submitted while a turn was running: it was cleared from
        // the input and queued for the turn that is running.
        let cleared_input = polled.steer;

        for text in polled.steer_drained {
            // The turn ended before reading it (for example the user pressed
            // Esc, or the request finished first). Prefill the input so the
            // words are visible and one Enter sends them, instead of losing
            // what the user typed.
            let existing = app.input().to_string();
            let combined = if existing.trim().is_empty() {
                text
            } else {
                format!("{}\n{}", existing, text)
            };
            app.set_input(combined);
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

        if polled.toggle_mouse_capture {
            // Ctrl-G has already flipped `App::mouse_capture`; the helper keeps
            // the terminal and the status line in step with it.
            apply_mouse_capture(&mut app, &mut terminal);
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

        if let Some(name) = pending_skill_edit.take() {
            match commands::edit_skill_command(&name) {
                Ok((mut command, path)) => {
                    // The editor needs the terminal (raw mode off) and stdin, so
                    // stop the background reader from stealing its keystrokes.
                    reader.pause();
                    let result = terminal.run_external(&mut command);
                    reader.resume();
                    match result {
                        Ok(true) => app.apply(Update::Info(format!("Edited {}.", path.display()))),
                        Ok(false) => app.apply(Update::Warning(format!(
                            "The editor exited with an error while editing {}.",
                            path.display()
                        ))),
                        Err(error) => app.apply(Update::Error(format!(
                            "Could not run the editor for skill '{}': {}",
                            name, error
                        ))),
                    }
                }
                Err(error) => app.apply(Update::Error(format!(
                    "Could not edit skill '{}': {:#}",
                    name, error
                ))),
            }
            dirty = true;
        }

        // Enter clears the input, so a submission collected here and text
        // removed from the running turn's queue are always distinct.
        let submission = polled.submit.or_else(|| {
            // Only start a new turn from the queue when nothing is running;
            // otherwise the text belongs to the turn that will read it.
            if app.busy() || steer_queue.is_empty() {
                None
            } else {
                Some(std::mem::take(&mut steer_queue).join("\n\n"))
            }
        });
        if let Some(text) = cleared_input {
            steer_queue.push(text);
            dirty = true;
        }
        if let Some(text) = submission {
            if app.busy() {
                // A turn is running, so this Enter means "steer". Delivering the
                // message to that turn keeps its work; only once the model has
                // started answering is it cut short, because waiting for a tool
                // boundary could otherwise mean never.
                if is_exit(&text) {
                    break;
                }
                if is_command(&text) {
                    app.apply(Update::Warning(
                        "Commands cannot run while a turn is in progress. Press Esc to interrupt it first."
                            .to_string(),
                    ));
                    dirty = true;
                    continue;
                }
                steer_queue.push(text);
                app.apply(Update::Info(if app.streaming_answer() {
                    // Steering cannot rewrite an answer that is already being
                    // written, so be honest about when it takes effect.
                    "Steering: the model was already answering, so this message is read right after that answer."
                } else {
                    "Steering: this message is read at the model's next step. Esc interrupts the turn entirely."
                }
                .to_string()));
                dirty = true;
                continue;
            }
            if let Some(name) = pending_skill_remove.take() {
                if text.trim().eq_ignore_ascii_case("y") {
                    match commands::remove_skill(&name) {
                        Ok(true) => app.apply(Update::Info(format!("Skill '{}' removed.", name))),
                        Ok(false) => {
                            app.apply(Update::Warning(format!("Skill '{}' not found.", name)))
                        }
                        Err(error) => app.apply(Update::Error(format!(
                            "Could not remove skill '{}': {:#}",
                            name, error
                        ))),
                    }
                } else {
                    app.apply(Update::Info(format!("Skill '{}' kept.", name)));
                }
            } else if let Some(flow) = provider_flow.take() {
                let previous_session_id = session.id.clone();
                provider_flow = advance_provider_flow(
                    flow,
                    &text,
                    client,
                    &mut session,
                    &mut api_key,
                    &options,
                    &mut history,
                    &mut next_seq,
                    store,
                    &mut app,
                )
                .await?;
                if session.id != previous_session_id {
                    // The chosen model may report a different context window.
                    context_alert = context::ContextAlert::default();
                }
            } else if is_exit(&text) {
                break;
            } else if is_command(&text) {
                let outcome = handle_command(
                    &text,
                    &mut options,
                    store,
                    &session,
                    &mut app,
                    history.len(),
                    &mut terminal,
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
                    CommandOutcome::Memory(action) => {
                        let memory = store::MemoryStore::new(chat::launch_dir());
                        match action {
                            commands::MemoryAction::List => {
                                match crate::repl::memory_report(&memory) {
                                    Ok(lines) => {
                                        for line in lines {
                                            app.apply(Update::Info(line));
                                        }
                                    }
                                    Err(error) => app.apply(Update::Error(format!(
                                        "Could not read memory: {:#}",
                                        error
                                    ))),
                                }
                            }
                            commands::MemoryAction::Path => {
                                for scope in ["project", "global"] {
                                    match store::memory_dir(scope, &chat::launch_dir()) {
                                        Ok(dir) => app.apply(Update::Info(format!(
                                            "{} memory: {}",
                                            scope,
                                            dir.display()
                                        ))),
                                        Err(error) => app.apply(Update::Error(format!(
                                            "{} memory: {:#}",
                                            scope, error
                                        ))),
                                    }
                                }
                            }
                            commands::MemoryAction::Edit(id, body) => {
                                match crate::repl::edit_memory_by_prefix(&memory, &id, &body) {
                                    Ok(edited) => app.apply(Update::Info(format!(
                                        "Edited memory {}. It applies on the next history build.",
                                        crate::repl::short_id(&edited)
                                    ))),
                                    Err(error) => app.apply(Update::Error(format!(
                                        "Could not edit memory: {:#}",
                                        error
                                    ))),
                                }
                            }
                            commands::MemoryAction::EditFile(id) => {
                                // The TUI has no editor integration, so it names the
                                // file path the same way the REPL does.
                                match memory.find(&id) {
                                    Ok(Some(memory)) => app.apply(Update::Info(format!(
                                        "Edit {} in your editor, then it applies on the next turn.\n  {}",
                                        crate::repl::short_id(&memory.id),
                                        memory.path
                                    ))),
                                    Ok(None) => app.apply(Update::Error(format!(
                                        "no memory matches '{}'; run /memory to see the ids",
                                        id
                                    ))),
                                    Err(error) => app.apply(Update::Error(format!(
                                        "Could not resolve memory: {:#}",
                                        error
                                    ))),
                                }
                            }
                            commands::MemoryAction::Remove(id) => {
                                match crate::repl::remove_memory_by_prefix(&memory, &id) {
                                    Ok(removed) => app.apply(Update::Info(format!(
                                        "Removed memory {}. It will not be injected into the next session.",
                                        crate::repl::short_id(&removed)
                                    ))),
                                    Err(error) => app.apply(Update::Error(format!(
                                        "Could not remove memory: {:#}",
                                        error
                                    ))),
                                }
                            }
                        }
                    }
                    CommandOutcome::Dream => {
                        // The pass reports progress through the same observer the chat
                        // turn uses, so its "reviewing N notes" line lands in the
                        // transcript instead of stdout.
                        let mut observer = TuiObserver {
                            tx: updates_tx.clone(),
                            current_child: None,
                        };
                        match crate::dream::run_dream(
                            client,
                            &session,
                            &api_key,
                            store,
                            &chat::launch_dir(),
                            0,
                            &mut observer,
                        )
                        .await
                        {
                            Ok(report) => {
                                for line in crate::dream::report_lines(&report) {
                                    app.apply(Update::Info(line));
                                }
                            }
                            Err(error) => app.apply(Update::Error(format!(
                                "Dreaming failed: {:#}",
                                error
                            ))),
                        }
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
                        let (launch_dir, memory) = crate::prompt_parts(store);
                        history = initial_history(
                            &session,
                            &chat::PromptParts {
                                launch_dir: &launch_dir,
                                memory: &memory,
                            },
                        );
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
                                current_child: None,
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
                    CommandOutcome::Provider => {
                        provider_flow = start_provider_flow(&mut app)?;
                    }
                    CommandOutcome::Models => {
                        show_models_tui(client, &session, &api_key, &mut app).await;
                    }
                    CommandOutcome::Review(path) => {
                        let quit = run_ui_review(
                            client,
                            &mut session,
                            &api_key,
                            &mut options,
                            &mut history,
                            &mut next_seq,
                            store,
                            path.as_deref(),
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
                    CommandOutcome::SkillRemove(name) => {
                        pending_skill_remove = Some(name);
                    }
                    CommandOutcome::SkillEdit(name) => {
                        pending_skill_edit = Some(name);
                    }
                    CommandOutcome::None => {}
                }
            } else {
                // Text queued after this submission was collected (for example
                // by a steer whose turn had already ended) still belongs to
                // this turn.
                let mut parts = vec![text];
                parts.append(&mut steer_queue);
                let prompt = parts.join("\n\n");
                // A fresh turn starts with a clear token: Esc only cancels the
                // turn it is pressed during.
                cancel.reset();
                let quit = run_ui_turn(
                    client,
                    &mut session,
                    &api_key,
                    &options,
                    &mut history,
                    &mut next_seq,
                    store,
                    &prompt,
                    &steering,
                    &cancel,
                    &updates_tx,
                    &events,
                    &updates,
                    &mut app,
                    &mut terminal,
                )
                .await?;
                if matches!(quit, TurnOutcome::Quit) {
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
                dirty = true;
            }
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

/// Registers the installed skill names with the input palette so `/skill:<name>`
/// can be completed instead of typed from a long list of long names.
fn set_skill_entries(app: &mut App) {
    let entries = match commands::list_skills() {
        Ok(skills) => skills
            .into_iter()
            .map(|skill| CommandEntry {
                name: skill.name,
                arguments: String::new(),
                description: skill.description,
            })
            .collect(),
        Err(_) => Vec::new(),
    };
    app.set_skills(entries);
}

/// Seeds the `@` palette with every installed agent plus a bounded walk of the
/// current project, so `@reviewer` and `@src/ma` can be picked instead of typed.
/// Called at startup and after a session switch, like `set_skill_entries`.
fn set_mention_entries(app: &mut App) {
    app.set_mentions(crate::mentions::palette_entries_here());
}

fn open_session_picker(store: &Store, app: &mut App) {
    // Only sessions the user started: sub-agent runs are evidence to resume by
    // id, not entries in the picker.
    match store.list_root_sessions(100) {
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
    // Memory is re-read for the session being loaded: a switch re-applies the
    // process's current memory instead of dropping the generated block.
    let (launch_dir, memory) = crate::prompt_parts(store);
    let parts = chat::PromptParts {
        launch_dir: &launch_dir,
        memory: &memory,
    };
    let (loaded_history, loaded_seq) = history_from_session(&loaded, &messages, &parts)?;

    *api_key = provider.key.clone();
    *options = SessionOptions::from_json(&loaded.options_json);
    *history = loaded_history;
    *next_seq = loaded_seq;
    *session = loaded;
    crate::remember_active(&session.provider, &session.base_url, &session.model);

    app.reset(session_title(session));
    app.set_thinking(options.thinking);
    app.set_stream(options.stream);
    // The working directory may differ between sessions, so the `@` palette's
    // file list is rebuilt rather than kept from the previous session.
    set_mention_entries(app);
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
        // A fresh session gets the builder profile: project reads, asks before
        // writes, shell replacements denied, web tools allowed for the leader.
        permissions: &permissions::default_session_rules(&cwd),
        ..store::NewSession::default()
    })?;
    app.apply(Update::Info(format!(
        "Created new session {}.",
        crate::short_session_id(&new_session.id)
    )));
    Ok(new_session)
}

/// How a turn ended.
enum TurnOutcome {
    /// The turn finished (or was interrupted) and was fully handled.
    Ended,
    /// The user quit the app.
    Quit,
}

/// Runs one turn while the UI keeps repainting and handling keys.
///
/// A single [`CancelToken`] lives for the whole app loop: it is reset before
/// every turn and cancelled on Esc. When the user presses Esc mid-turn the
/// token is set and the turn is given a bounded grace period (`GRACE_PERIOD`)
/// to reach its next tool boundary, write `[tool error: …] cancelled before
/// this tool ran` for the calls it did not run, and finish cleanly. If it does
/// not stop in time, the future is dropped as before and the user is told a
/// tool did not stop.
async fn run_ui_turn(
    client: &Client,
    session: &mut Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    text: &str,
    steering: &Steering,
    cancel: &CancelToken,
    updates_tx: &Sender<Update>,
    events: &Receiver<Event>,
    updates: &Receiver<Update>,
    app: &mut App,
    terminal: &mut Terminal,
) -> Result<TurnOutcome> {
    app.apply(Update::User(text.to_string()));
    app.apply(Update::Busy(true));
    app.tick();
    terminal.draw(app)?;

    let mut observer = TuiObserver {
        tx: updates_tx.clone(),
        current_child: None,
    };
    let (mut approver, permission_tx) = TuiApprover::new(updates_tx.clone());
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
        &mut approver,
        steering,
        cancel,
    );
    tokio::pin!(turn);

    let mut dirty = false;
    let mut cancelling = false;
    let mut grace_deadline: Option<std::time::Instant> = None;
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
                            // even when it returns no `Action`, so repaint —
                            // but not for one that provably cannot.
                            dirty |= app.event_changes_screen(&event);
                            match app.handle_event(event) {
                                Some(Action::Quit) => {
                                    app.apply(Update::Busy(false));
                                    return Ok(TurnOutcome::Quit);
                                }
                                Some(Action::Interrupt) => {
                                    // User pressed Esc while a turn is in flight.
                                    // Request cancellation instead of dropping
                                    // the future immediately: the turn stops at
                                    // its next tool boundary and writes a
                                    // normal `[tool error: …] cancelled before
                                    // this tool ran` result for every tool
                                    // call it did not run, so the transcript
                                    // stays replayable.
                                    if !cancelling {
                                        cancelling = true;
                                        cancel.cancel();
                                        app.apply(Update::Info(
                                            "Esc: cancelling at the next tool boundary…".to_string(),
                                        ));
                                        grace_deadline = Some(
                                            std::time::Instant::now() + GRACE_PERIOD,
                                        );
                                    }
                                }
                                Some(Action::Steer(text)) => {
                                    // Enter while busy: hand the text to the
                                    // running turn so the model reads it at the
                                    // next step instead of after the answer.
                                    if steering.push(&text) {
                                        app.apply(Update::Info(
                                            "Steering: this message is read at the model's next step. Esc interrupts the turn entirely."
                                                .to_string(),
                                        ));
                                    }
                                }
                                Some(Action::ToggleCollapse(index)) => {
                                    app.toggle_collapse(index);
                                    dirty = true;
                                }
                                Some(Action::Permission(answer)) => {
                                    let _ = permission_tx.send(answer);
                                }
                                _other => {}
                            }
                        }
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => {
                            app.apply(Update::Busy(false));
                            return Ok(TurnOutcome::Quit);
                        }
                    }
                }
                if dirty {
                    app.tick();
                    terminal.draw(app)?;
                    dirty = false;
                }
                // While cancelling, give the turn the grace period, then drop
                // it if it still has not stopped.
                if cancelling {
                    if let Some(deadline) = grace_deadline
                        && std::time::Instant::now() >= deadline
                    {
                        app.apply(Update::Busy(false));
                        app.apply(Update::Info(
                            "A tool did not stop in time; the turn was dropped.".to_string(),
                        ));
                        return Ok(TurnOutcome::Ended);
                    }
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
    Ok(TurnOutcome::Ended)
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
        current_child: None,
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

/// Runs `/review` while keeping the TUI responsive and cancellable with
/// Ctrl-C. Returns `true` when the user quit.
#[allow(clippy::too_many_arguments)]
async fn run_ui_review(
    client: &Client,
    session: &mut Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    target: Option<&str>,
    updates_tx: &Sender<Update>,
    events: &Receiver<Event>,
    updates: &Receiver<Update>,
    app: &mut App,
    terminal: &mut Terminal,
) -> Result<bool> {
    let target = target.unwrap_or(".");
    let cwd = std::env::current_dir()
        .map(|d| d.to_string_lossy().to_string())
        .unwrap_or_else(|_| ".".to_string());

    let expanded = crate::mentions::expand_with_installed_agents(target, std::path::Path::new(&cwd));
    if expanded.warnings.iter().any(|w| w.contains("could not read")) {
        for warning in &expanded.warnings {
            app.apply(Update::Warning(warning.clone()));
        }
        return Ok(false);
    }

    let file_block = if expanded.text.trim_end().ends_with(target) {
        format!("<path>{}</path>", target)
    } else {
        expanded.text
    };

    let review_prompt = format!(
        "Please review the following code from path `{}` in this project.\n\n\
         For each issue you find, report:\n\
         1. File and line (if known)\n\
         2. Severity: minor / major / critical\n\
         3. A clear description of the problem\n\
         4. A suggested fix\n\n\
         Be concise and focus on correctness, bugs, security, and maintainability.\
         Do not just praise the code; look for real issues.\n\n{}",
        target, file_block
    );

    app.apply(Update::Info(format!("Reviewing {}…", target)));
    app.apply(Update::Busy(true));
    app.tick();
    terminal.draw(app)?;

    history.push(ChatMessage {
        role: "user".to_string(),
        content: Some(review_prompt.clone()),
        tool_call_id: None,
        tool_calls: None,
    });
    store.append_message(&session.id, *next_seq, &NewMessage::user(&review_prompt))?;
    *next_seq += 1;

    let mut observer = TuiObserver {
        tx: updates_tx.clone(),
        current_child: None,
    };
    let (mut approver, permission_tx) = TuiApprover::new(updates_tx.clone());
    // `/review` owns its input prompt, so nothing steers it mid-review.
    let steering = Steering::default();
    let cancel = CancelToken::default();
    let turn = crate::repl::run_once_with(
        client,
        session,
        api_key,
        options,
        history,
        next_seq,
        store,
        &review_prompt,
        &mut observer,
        &mut approver,
        &steering,
        &cancel,
    );
    tokio::pin!(turn);

    let quit = loop {
        tokio::select! {
            result = &mut turn => {
                if let Err(error) = result {
                    app.apply(Update::Error(format!("{:#}", error)));
                }
                break false;
            }
            _ = tokio::time::sleep(Duration::from_millis(33)) => {
                if drain_updates(updates, app) {
                    terminal.draw(app)?;
                }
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
                                Some(Action::Permission(answer)) => {
                                    let _ = permission_tx.send(answer);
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

/// Reconciles the terminal's mouse reporting with the app's flag and says what
/// changed.
///
/// Ctrl-G and `/mouse` both end up here, so the app flag, the terminal mode, and
/// the message can never disagree: the flag is the single source of truth and the
/// terminal is only ever told what the app already believes.
fn apply_mouse_capture(app: &mut App, terminal: &mut Terminal) {
    let enabled = app.mouse_capture();
    match terminal.set_mouse_capture(enabled) {
        Ok(()) => app.apply(Update::Info(if enabled {
            "Mouse capture ON: wheel scroll and click-to-collapse work; Ctrl-G or /mouse off releases the mouse for text selection.".to_string()
        } else {
            // The bypass matters: most terminals select natively while a
            // modifier is held, which is the option that never collides with an
            // editor binding. Inside tmux the harness's requests are proxied and
            // tmux keeps the drag for its own copy-mode, so Shift is required
            // there — hence the explicit caveat rather than a bare "Shift+drag".
            "Mouse capture OFF: drag to select and copy with the terminal; inside tmux hold Shift (tmux keeps the drag). /mouse on or Ctrl-G restores wheel/click handling.".to_string()
        })),
        Err(error) => {
            // Keep the UI flag in sync if the terminal rejected the change.
            app.set_mouse_capture(!enabled);
            app.apply(Update::Error(format!(
                "Could not change mouse capture: {}",
                error
            )));
        }
    }
}

/// Resolves a `/mouse [on|off]` argument against the current state and applies
/// it.
fn set_mouse_capture(request: ToggleArg, app: &mut App, terminal: &mut Terminal) {
    let desired = match request {
        ToggleArg::Toggle => !app.mouse_capture(),
        ToggleArg::On => true,
        ToggleArg::Off => false,
        ToggleArg::Invalid(value) => {
            app.apply(Update::Error(format!(
                "Unknown value '{}'. Usage: /mouse [on|off]",
                value
            )));
            return;
        }
    };
    app.set_mouse_capture(desired);
    apply_mouse_capture(app, terminal);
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
    terminal: &mut Terminal,
) -> Result<CommandOutcome> {
    let Some(command) = Command::parse(input) else {
        return Ok(CommandOutcome::None);
    };

    match command {
        Command::Compact => return Ok(CommandOutcome::Compact),
        Command::Dream => return Ok(CommandOutcome::Dream),
        Command::Memory(action) => return Ok(CommandOutcome::Memory(action)),
        Command::Rewind => open_rewind(store, &session.id, app),
        Command::Init => {
            match crate::repl::init_project() {
                Ok(path) => app.apply(Update::Info(format!(
                    "Project instructions initialized at {}. Edit that file to describe the project for coding agents.",
                    path.display()
                ))),
                Err(error) => app.apply(Update::Error(format!(
                    "Could not initialize project: {}",
                    error
                ))),
            }
        }
        Command::Review(path) => return Ok(CommandOutcome::Review(path)),
        Command::History => {
            app.apply(Update::Info(format!(
                "{} messages in this session. Use ↑/↓, PgUp/PgDn, Shift-↑/↓, or Ctrl-Home/Ctrl-End to scroll. Ctrl-S or /sessions opens the session picker. Shift-Enter adds a newline to the input.",
                history_len
            )));
        }
        Command::Sessions => {
            open_session_picker(store, app);
        }
        Command::Skill(subcommand) => match commands::skill_report(&subcommand) {
            commands::SkillReport::Info(text) => app.apply(Update::Info(text)),
            commands::SkillReport::Error(text) => app.apply(Update::Error(text)),
            commands::SkillReport::Edit(name) => return Ok(CommandOutcome::SkillEdit(name)),
            commands::SkillReport::Remove(name) => {
                app.apply(Update::Info(format!(
                    "Remove skill '{}' and its directory? Type 'y' to confirm, anything else to cancel.",
                    name
                )));
                return Ok(CommandOutcome::SkillRemove(name));
            }
        },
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
                "{}\n\nTUI: Enter send · Shift-Enter newline · ↑↓/PgUp/PgDn scroll · Shift-↑/↓ half page · Ctrl-Home/End top/bottom · Ctrl-S sessions · Ctrl-T thinking · Ctrl-C quit · type / for commands\nMouse: /mouse off (or Ctrl-G) releases capture so drag selects and copies; Shift+drag always bypasses capture, including inside tmux",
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
        Command::Mouse(request) => set_mouse_capture(request, app, terminal),
        Command::Provider => return Ok(CommandOutcome::Provider),
        Command::Models => return Ok(CommandOutcome::Models),
        Command::Unknown(name) => {
            app.apply(Update::Error(format!(
                "Unknown command '{}'. Try /help.",
                name
            )));
        }
    }

    Ok(CommandOutcome::None)
}

/// Interactive state for `/provider` in the TUI. The steps reuse the plain chat
/// input instead of adding another modal screen to the `tui` crate.
enum ProviderFlow {
    /// Choose a saved provider by index, or `N` to add one.
    ChooseProvider(Vec<(String, String, String)>),
    AddName,
    AddBaseUrl { name: String },
    AddKey { name: String, base_url: String },
    /// Choose a model from the selected provider's `/models` response.
    ChooseModel {
        provider: String,
        base_url: String,
        api_key: String,
        models: Vec<(String, Option<usize>)>,
    },
}

/// Starts `/provider`: lists the saved providers, or prompts for the first one.
fn start_provider_flow(app: &mut App) -> Result<Option<ProviderFlow>> {
    let cfg = match crate::config::load_config() {
        Ok(cfg) => cfg,
        Err(error) => {
            app.apply(Update::Error(format!(
                "Could not load ~/.agents/config.json: {}",
                error
            )));
            return Ok(None);
        }
    };

    if cfg.is_empty() {
        app.apply(Update::Info(
            "No saved providers found. Provider name (type 'cancel' to abort):".to_string(),
        ));
        return Ok(Some(ProviderFlow::AddName));
    }

    // HashMap order is unspecified; sort so indices stay stable.
    let mut providers: Vec<(String, String, String)> = cfg
        .into_iter()
        .map(|(name, provider)| (name, provider.base_url, provider.key))
        .collect();
    providers.sort_by(|left, right| left.0.cmp(&right.0));

    let mut text = String::from("Available providers:\n");
    for (index, (name, _, _)) in providers.iter().enumerate() {
        text.push_str(&format!("  [{}] {}\n", index, name));
    }
    text.push_str("  [N] Add another provider\n\nType an index or N (type 'cancel' to abort):");
    app.apply(Update::Info(text));
    Ok(Some(ProviderFlow::ChooseProvider(providers)))
}

/// Consumes one line of input for the active `/provider` flow.
#[allow(clippy::too_many_arguments)]
async fn advance_provider_flow(
    flow: ProviderFlow,
    input: &str,
    client: &Client,
    session: &mut Session,
    api_key: &mut String,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    app: &mut App,
) -> Result<Option<ProviderFlow>> {
    let text = input.trim();

    if text.eq_ignore_ascii_case("cancel") || text == "/cancel" {
        app.apply(Update::Info("Provider selection cancelled.".to_string()));
        return Ok(None);
    }

    // An empty API key is valid; every other step cancels on a blank line.
    if text.is_empty() && !matches!(&flow, ProviderFlow::AddKey { .. }) {
        app.apply(Update::Info("Provider selection cancelled.".to_string()));
        return Ok(None);
    }

    match flow {
        ProviderFlow::ChooseProvider(providers) => {
            if text.eq_ignore_ascii_case("n") || text.eq_ignore_ascii_case("new") {
                app.apply(Update::Info(
                    "Provider name (type 'cancel' to abort):".to_string(),
                ));
                return Ok(Some(ProviderFlow::AddName));
            }

            match text.parse::<usize>() {
                Ok(index) => match providers.get(index) {
                    Some((name, base_url, key)) => {
                        fetch_models_flow(client, name, base_url, key, app).await
                    }
                    None => {
                        app.apply(Update::Error(format!(
                            "Invalid provider index {}.",
                            index
                        )));
                        Ok(Some(ProviderFlow::ChooseProvider(providers)))
                    }
                },
                Err(_) => {
                    app.apply(Update::Error(format!(
                        "Invalid option '{}'; enter an index or N.",
                        text
                    )));
                    Ok(Some(ProviderFlow::ChooseProvider(providers)))
                }
            }
        }
        ProviderFlow::AddName => {
            app.apply(Update::Info(format!(
                "Base URL for provider '{}':",
                text
            )));
            Ok(Some(ProviderFlow::AddBaseUrl {
                name: text.to_string(),
            }))
        }
        ProviderFlow::AddBaseUrl { name } => {
            app.apply(Update::Info(format!(
                "API key for provider '{}' ('-' for none, 'cancel' to abort):",
                name
            )));
            Ok(Some(ProviderFlow::AddKey {
                name,
                base_url: text.to_string(),
            }))
        }
        ProviderFlow::AddKey { name, base_url } => {
            let key = if text == "-" { "" } else { text };
            match crate::config::save_provider_config(&name, &base_url, key) {
                Ok(path) => app.apply(Update::Info(format!(
                    "Saved provider '{}' to {}.",
                    name,
                    path.display()
                ))),
                Err(error) => {
                    app.apply(Update::Error(format!(
                        "Could not save provider '{}': {}",
                        name, error
                    )));
                    return Ok(None);
                }
            }
            fetch_models_flow(client, &name, &base_url, key, app).await
        }
        ProviderFlow::ChooseModel {
            provider,
            base_url,
            api_key: key,
            models,
        } => {
            let index: usize = text.parse().unwrap_or(0);
            let Some((model, context_window)) = models.get(index).cloned() else {
                app.apply(Update::Error(format!(
                    "Invalid model index {}.",
                    index
                )));
                return Ok(Some(ProviderFlow::ChooseModel {
                    provider,
                    base_url,
                    api_key: key,
                    models,
                }));
            };

            let new_session = store.create_session(store::NewSession {
                provider: &provider,
                base_url: &base_url,
                model: &model,
                cwd: &session.cwd,
                system_prompt: &session.system_prompt,
                options_json: &options.to_json(),
                context_window: context_window.map_or(0, |window| window as i64),
                // Keep the current tool policy across the switch.
                permissions: &session.permissions,
                ..store::NewSession::default()
            })?;
            *api_key = key;
            *session = new_session;
            let (launch_dir, memory) = crate::prompt_parts(store);
            *history = initial_history(
                session,
                &chat::PromptParts {
                    launch_dir: &launch_dir,
                    memory: &memory,
                },
            );
            *next_seq = 1;
            crate::remember_active(&session.provider, &session.base_url, &session.model);
            app.reset(session_title(session));
            app.set_thinking(options.thinking);
            app.set_stream(options.stream);
            seed_history(app, history);
            let _ = update_context_gauge(app, history, session_context_window(session));
            app.apply(Update::Info(format!(
                "Switched to provider '{}', model '{}' (new session {}).",
                session.provider,
                session.model,
                crate::short_session_id(&session.id)
            )));
            Ok(None)
        }
    }
}

/// Fetches a provider's models and starts the model-selection step.
async fn fetch_models_flow(
    client: &Client,
    provider: &str,
    base_url: &str,
    api_key: &str,
    app: &mut App,
) -> Result<Option<ProviderFlow>> {
    match fetch_models_timeout(client, base_url, api_key).await {
        Ok(response) if response.data.is_empty() => {
            app.apply(Update::Warning(format!(
                "Provider '{}' reports no models.",
                provider
            )));
            Ok(None)
        }
        Ok(response) => {
            let mut text = format!("Available models for provider '{}':\n", provider);
            let mut models = Vec::with_capacity(response.data.len());
            for (index, model) in response.data.into_iter().enumerate() {
                let window = model.context_window();
                text.push_str(&format!(
                    "  [{}] {}{}\n",
                    index,
                    model.id,
                    window_suffix(window)
                ));
                models.push((model.id, window));
            }
            text.push_str("\nChoose model index to chat (default 0, 'cancel' to abort):");
            app.apply(Update::Info(text));
            Ok(Some(ProviderFlow::ChooseModel {
                provider: provider.to_string(),
                base_url: base_url.to_string(),
                api_key: api_key.to_string(),
                models,
            }))
        }
        Err(error) => {
            app.apply(Update::Error(format!(
                "Could not fetch models for provider '{}': {}",
                provider, error
            )));
            Ok(None)
        }
    }
}

/// Lists the current session provider's models without changing the session.
async fn show_models_tui(client: &Client, session: &Session, api_key: &str, app: &mut App) {
    match fetch_models_timeout(client, &session.base_url, api_key).await {
        Ok(response) if response.data.is_empty() => app.apply(Update::Warning(format!(
            "Provider '{}' reports no models.",
            session.provider
        ))),
        Ok(response) => {
            let mut text = format!("Available models for provider '{}':\n", session.provider);
            for (index, model) in response.data.iter().enumerate() {
                text.push_str(&format!(
                    "  [{}] {}{}\n",
                    index,
                    model.id,
                    window_suffix(model.context_window())
                ));
            }
            app.apply(Update::Info(text));
        }
        Err(error) => app.apply(Update::Error(format!(
            "Could not fetch models for provider '{}': {}",
            session.provider, error
        ))),
    }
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
    /// Curate notes into memory; the caller owns the model request.
    Dream,
    /// Show or prune curated memory; the caller owns the store.
    Memory(commands::MemoryAction),
    New,
    /// Activate an agent; carries the agent name.
    AgentActivated(String),
    /// Show the provider menu and switch when the user picks one.
    Provider,
    /// List the current provider's models.
    Models,
    /// Review code at the given path; carries the path (or None for cwd).
    Review(Option<String>),
    /// `/skill:<name> remove` is waiting for a `y` confirmation.
    SkillRemove(String),
    /// Open a skill's `SKILL.md` in `$EDITOR`; the caller owns the terminal.
    SkillEdit(String),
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
    let (launch_dir, memory) = crate::prompt_parts(store);
    let parts = chat::PromptParts {
        launch_dir: &launch_dir,
        memory: &memory,
    };
    let (rewound, seq_after) =
        history_from_session(&loaded.session, &loaded.messages, &parts)?;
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
