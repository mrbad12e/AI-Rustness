use super::*;

#[derive(Default)]
pub(super) struct Polled {
    pub(super) submit: Option<String>,
    /// Text the user submitted while a turn was running; it has already been
    /// cleared from the input. Delivered to the turn that is running.
    pub(super) steer: Option<String>,
    /// Text this call removed from the shared steering queue (the turn ended
    /// before reading it), so the caller owns it again.
    pub(super) steer_drained: Vec<String>,
    pub(super) toggle_thinking: bool,
    pub(super) toggle_mouse_capture: bool,
    pub(super) open_sessions: bool,
    pub(super) pick_session: Option<String>,
    pub(super) rewind: Option<i64>,
    pub(super) interrupt: bool,
    pub(super) toggle_collapse: Option<usize>,
    pub(super) agent_form_done: bool,
    pub(super) quit: bool,
    /// Any key event or chat update changed what should be on screen.
    pub(super) changed: bool,
}

/// State for an in-flight agent-form system-prompt generation.
pub(super) struct AgentGeneration {
    /// The background task producing the generated system prompt.
    pub(super) task: tokio::task::JoinHandle<()>,
    /// Receiver for the result (or cancellation).
    pub(super) rx: oneshot::Receiver<anyhow::Result<String>>,
}

/// Drains pending keyboard and chat events without blocking.
pub(super) fn poll_ui(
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
pub(super) fn drain_updates(updates: &Receiver<Update>, app: &mut App) -> bool {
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

pub(super) fn flush_deltas(app: &mut App, assistant: &mut String, thinking: &mut String) {
    if !thinking.is_empty() {
        app.apply(Update::ThinkingDelta(std::mem::take(thinking)));
    }
    if !assistant.is_empty() {
        app.apply(Update::AssistantDelta(std::mem::take(assistant)));
    }
}

/// How a turn ended.
pub(super) enum TurnOutcome {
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
pub(super) async fn run_ui_turn(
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
pub(super) async fn run_ui_compact(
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
pub(super) async fn run_ui_review(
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

