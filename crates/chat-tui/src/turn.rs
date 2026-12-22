use super::*;

#[derive(Default)]
pub(super) struct Polled {
    pub(super) submit: Option<String>,
    /// Transcript text selected on the last mouse release.
    pub(super) copy: Option<String>,
    /// Text the user submitted while a turn was running; it has already been
    /// cleared from the input. Delivered to the turn that is running.
    pub(super) steer: Option<String>,
    /// Text this call removed from the shared steering queue (the turn ended
    /// before reading it), so the caller owns it again.
    pub(super) steer_drained: Vec<String>,
    pub(super) pick_session: Option<String>,
    pub(super) pick_provider: Option<String>,
    pub(super) pick_provider_model: Option<String>,
    pub(super) cancel_provider: bool,
    pub(super) pick_model: Option<String>,
    pub(super) pick_effort: Option<String>,
    pub(super) pick_skill_scope: Option<commands::SkillScope>,
    pub(super) rewind: Option<i64>,
    pub(super) interrupt: bool,
    /// `Ctrl-B` asked for the running `bash` call to move to the background.
    pub(super) background: bool,
    pub(super) toggle_collapse: Option<usize>,
    pub(super) agent_form_done: bool,
    pub(super) kill_managed_job: Option<String>,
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
    if app.take_pending_new() {
        // Flush the old turn before resetting its screen. Leave subsequent
        // keyboard events for the new session.
        drain_updates(updates, app);
        polled.submit = Some("/new".to_string());
        return polled;
    }

    loop {
        match events.try_recv() {
            Ok(event) => {
                // Only repaint for events that can change the screen; pointer
                // motion and key releases would otherwise relayout the whole
                // transcript for nothing.
                polled.changed |= app.event_changes_screen(&event);
                match app.handle_event(event) {
                    Some(Action::Copy(text)) => {
                        polled.copy = Some(text);
                        break;
                    }
                    Some(Action::Submit(text)) => polled.submit = Some(text),
                    Some(Action::Steer(text)) => polled.steer = Some(text),
                    Some(Action::Quit) => {
                        polled.quit = true;
                        break;
                    }
                    Some(Action::Interrupt) => {
                        polled.interrupt = true;
                        break;
                    }
                    Some(Action::Background) => {
                        polled.background = true;
                        break;
                    }
                    Some(Action::ToggleCollapse(index)) => {
                        polled.toggle_collapse = Some(index);
                        break;
                    }
                    Some(Action::PickSession(id)) => {
                        polled.pick_session = Some(id);
                        break;
                    }
                    Some(Action::PickSkillScope(scope)) => {
                        polled.pick_skill_scope = match scope.as_str() {
                            "global" => Some(commands::SkillScope::Global),
                            _ => Some(commands::SkillScope::Project),
                        };
                        break;
                    }
                    Some(Action::PickProvider(provider)) => {
                        polled.pick_provider = Some(provider);
                        break;
                    }
                    Some(Action::PickProviderModel(model)) => {
                        polled.pick_provider_model = Some(model);
                        break;
                    }
                    Some(Action::CancelProvider) => {
                        polled.cancel_provider = true;
                        break;
                    }
                    Some(Action::PickModel(model)) => {
                        polled.pick_model = Some(model);
                        break;
                    }
                    Some(Action::PickEffort(effort)) => {
                        polled.pick_effort = Some(effort);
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
                    Some(Action::KillManagedJob(id)) => {
                        polled.kill_managed_job = Some(id);
                        break;
                    }
                    Some(Action::Permission(_)) | Some(Action::Admin(_)) => {}
                    // A decision modal only exists while a turn is running; if it
                    // is somehow open now, ignore it until a turn picks it up.
                    Some(Action::Decide(_))
                    | Some(Action::DecideFree(_))
                    | Some(Action::DecideMulti(_)) => {}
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
    /// The turn finished (or was interrupted) and was fully handled. The report
    /// is `None` when the future had to be dropped after the cancellation grace
    /// period, or when the turn itself returned an error.
    Ended(Option<chat::TurnReport>),
    /// The user quit the app.
    Quit,
}

/// What the turn loop should send for one submission.
///
/// Typed and composed prompts differ in who expands
/// `@`-mentions. A typed line is expanded by the turn, since the user may have
/// written `@src/main.rs` into it. A composed prompt (a `/skill` invocation) is
/// already assembled — the caller expanded the *task* and deliberately left the
/// skill file alone — so running the expander over it again would treat text
/// inside a `SKILL.md` as mentions.
pub(super) enum Submission<'a> {
    Init,
    /// Text the user typed. `display` overrides the transcript line, which
    /// `/loop` uses to show the user's task while sending a longer protocol.
    Typed {
        text: &'a str,
        display: Option<&'a str>,
    },
    /// A prompt the caller composed, sent verbatim. `images` are the pictures an
    /// `@image.png` in the *task* attached; they ride with the composed prompt
    /// because the mention was expanded before the skill wrapped it.
    Composed {
        prompt: &'a str,
        display: &'a str,
        images: &'a [repl::PendingImage],
    },
}

impl Submission<'_> {
    /// The line the transcript shows for this submission.
    fn display(&self) -> &str {
        match self {
            Submission::Init => "/init",
            Submission::Typed { text, display } => display.unwrap_or(text),
            Submission::Composed { display, .. } => display,
        }
    }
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
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_ui_turn(
    client: &Client,
    session: &mut Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    submission: Submission<'_>,
    steering: &Steering,
    cancel: &CancelToken,
    updates_tx: &Sender<Update>,
    events: &Receiver<Event>,
    updates: &Receiver<Update>,
    app: &mut App,
    terminal: &mut Terminal,
) -> Result<TurnOutcome> {
    let init = matches!(submission, Submission::Init);
    app.apply(Update::User(submission.display().to_string()));
    app.apply(Update::Busy(true));
    app.tick();
    terminal.draw(app)?;

    let mut observer = TuiObserver {
        tx: updates_tx.clone(),
        current_child: None,
    };
    let (mut approver, permission_tx, admin_tx) = TuiApprover::new(updates_tx.clone());
    // Answers `decision_ask` on this turn's thread; cleared at the end so a later
    // non-interactive run does not inherit it.
    let decision_responder = TuiDecisionResponder::new(updates_tx.clone());
    let decision_tx = decision_responder.1.clone();
    decision::decision_api().set_responder(Some(decision_responder.0.clone()));
    let owner_id = session.id.clone();
    let turn = async {
        match submission {
            Submission::Init => repl::init_project(
                client,
                session,
                api_key,
                options,
                history,
                next_seq,
                store,
                &mut observer,
                &mut approver,
                cancel,
            )
            .await
            .map(Some),
            Submission::Typed { text, .. } => run_once_report(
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
            )
            .await
            .map(Some),
            Submission::Composed { prompt, images, .. } => repl::submit_turn_with_images(
                client,
                session,
                api_key,
                options,
                history,
                next_seq,
                store,
                prompt,
                images,
                &mut observer,
                &mut approver,
                steering,
                cancel,
            )
            .await
            .map(Some),
        }
    };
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
                                Some(Action::Copy(text)) => {
                                    if let Err(error) = terminal.copy_text(&text) {
                                        app.apply(Update::Warning(format!(
                                            "Could not copy selection: {error}"
                                        )));
                                    }
                                    dirty = true;
                                }
                                Some(Action::Quit) => {
                                    app.apply(Update::Busy(false));
                                    return Ok(TurnOutcome::Quit);
                                }
                                Some(Action::Interrupt) => {
                                    // Esc cancels at a tool boundary rather than
                                    // dropping the future: the turn writes a
                                    // `cancelled before this tool ran` result for
                                    // every call it did not run, so the transcript
                                    // stays replayable.
                                    if !cancelling {
                                        cancelling = true;
                                        cancel.cancel();
                                        let message = if app.pending_new() {
                                            "/new: stopping the current turn before starting a new session…"
                                        } else {
                                            "Esc: cancelling at the next tool boundary…"
                                        };
                                        app.apply(Update::Info(message.to_string()));
                                        grace_deadline = Some(
                                            std::time::Instant::now() + GRACE_PERIOD,
                                        );
                                    }
                                }
                                Some(Action::Steer(_)) if init => {
                                    app.apply(Update::Info("/init does not take follow-up input while running. Esc cancels it.".to_string()));
                                }
                                Some(Action::Steer(text)) => {
                                    // Enter while busy steers the running turn
                                    // instead of starting a second one.
                                    if steering.push(&text) {
                                        app.apply(Update::Info(
                                            "Steering: this message is read at the model's next step. Esc interrupts the turn entirely."
                                                .to_string(),
                                        ));
                                    }
                                }
                                Some(Action::Background) => {
                                    // Not a cancel: the command keeps running and the
                                    // turn carries on, so the cancel token is
                                    // deliberately not touched here.
                                    if tools::request_hand_off() {
                                        app.apply(Update::Info(
                                            "Ctrl-B: moving the running command to the background; \
                                             the turn carries on without waiting for it."
                                                .to_string(),
                                        ));
                                    } else {
                                        app.apply(Update::Info(
                                            "Ctrl-B: nothing is running to put in the background \
                                             right now (it applies to a long bash call)."
                                                .to_string(),
                                        ));
                                    }
                                    dirty = true;
                                }
                                Some(Action::ToggleCollapse(index)) => {
                                    app.toggle_collapse(index);
                                    dirty = true;
                                }
                                Some(Action::KillManagedJob(id)) => {
                                    let owner = owner_id.clone();
                                    let result = tools::with_background_owner(Some(&owner), || {
                                        tools::kill_background_job(&id)
                                    });
                                    match result {
                                        Ok(report) => app.apply(Update::Info(report)),
                                        Err(error) => app.apply(Update::Warning(error)),
                                    }
                                    dirty = true;
                                }
                                Some(Action::Permission(answer)) => {
                                    let _ = permission_tx.send(answer);
                                }
                                Some(Action::Admin(reply)) => {
                                    let _ = admin_tx.send(reply);
                                }
                                Some(Action::Decide(n)) => {
                                    let _ = decision_tx.send(n);
                                    // Drop the modal as soon as the answer is on
                                    // its way, or it sits on screen while the tool
                                    // thread wakes and reads it.
                                    app.clear_decision_prompt();
                                    dirty = true;
                                }
                                Some(Action::DecideFree(text)) => {
                                    decision_responder.0.set_free_text(text);
                                    app.clear_decision_prompt();
                                    dirty = true;
                                }
                                Some(Action::DecideMulti(indices)) => {
                                    decision_responder.0.set_multi(indices);
                                    app.clear_decision_prompt();
                                    dirty = true;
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
                // Repaint only when something actually changed. The status line
                // no longer animates, so a forced frame every tick used to redraw
                // an identical screen ~30 times a second — which read as flicker
                // through the whole of a long tool call that emits nothing.
                // `tick` still polls for finished background shells, and reports
                // whether reaping one changed the screen.
                if app.tick() {
                    dirty = true;
                }
                if dirty {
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
                        return Ok(TurnOutcome::Ended(None));
                    }
                }
            }
        }
    };

    app.apply(Update::Busy(false));
    // Clear the responder so a later non-interactive run does not inherit it,
    // including on cancel/error.
    decision::decision_api().set_responder(None);
    app.clear_decision_prompt();
    drain_updates(updates, app);
    let report = match outcome {
        Ok(report) => report,
        Err(error) => {
            app.apply(Update::Error(format!("{:#}", error)));
            None
        }
    };
    app.tick();
    terminal.draw(app)?;
    Ok(TurnOutcome::Ended(report))
}

/// Runs `/loop` in the TUI: one ordinary [`run_ui_turn`] per iteration, with the
/// UI live between and during them.
///
/// Esc cancels the turn that is running (the same [`CancelToken`] path as a
/// normal turn); the loop then stops instead of starting the next iteration. The
/// run also stops on a provider failure, on `LOOP_DONE`, on a repeated no-op
/// answer, and at the iteration cap.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_ui_loop(
    client: &Client,
    session: &mut Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    request: commands::LoopRequest,
    steering: &Steering,
    cancel: &CancelToken,
    updates_tx: &Sender<Update>,
    events: &Receiver<Event>,
    updates: &Receiver<Update>,
    app: &mut App,
    terminal: &mut Terminal,
) -> Result<TurnOutcome> {
    let max = request.max_iterations;
    app.apply(Update::Info(format!(
        "Loop: running up to {} iteration(s); end a message with {} to finish early. Esc cancels the run.",
        max,
        commands::LOOP_DONE
    )));

    let mut previous_answer: Option<String> = None;
    let mut previous_ran_tools = false;
    let mut last_report: Option<chat::TurnReport> = None;
    for iteration in 1..=max {
        let text = if iteration == 1 {
            request.task.clone()
        } else {
            app.apply(Update::Info(format!(
                "Loop iteration {} of {}...",
                iteration, max
            )));
            commands::loop_continuation(iteration, max)
        };
        // The task is shown once, even though the first turn sends the same
        // text; continuation turns show their protocol message, which is short
        // and explains what the model was asked to do.
        let submission = Submission::Typed {
            text: &text,
            display: (iteration == 1).then_some(request.task.as_str()),
        };

        // A fresh token per iteration: Esc only cancels the turn it is pressed
        // during, and a completed iteration must not poison the next one.
        cancel.reset();
        let tools_before = repl::Transcript(history).tool_result_count();
        let outcome = run_ui_turn(
            client, session, api_key, options, history, next_seq, store, submission, steering,
            cancel, updates_tx, events, updates, app, terminal,
        )
        .await?;
        let report = match outcome {
            TurnOutcome::Ended(report) => report,
            TurnOutcome::Quit => return Ok(TurnOutcome::Quit),
        };
        let cancelled = cancel.is_cancelled();
        let failure = report.as_ref().and_then(|report| report.failure.clone());
        let tools_ran = repl::Transcript(history).tool_result_count() > tools_before;
        last_report = report;

        if cancelled {
            app.apply(Update::Info(
                "Loop stopped: the turn was cancelled.".to_string(),
            ));
            return Ok(TurnOutcome::Ended(last_report));
        }
        if let Some(failure) = failure {
            app.apply(Update::Error(format!(
                "Loop stopped after an error: {}",
                failure
            )));
            return Ok(TurnOutcome::Ended(last_report));
        }

        let answer = repl::Transcript(history)
            .last_assistant_answer()
            .unwrap_or_default();
        if commands::loop_is_done(&answer) {
            app.apply(Update::Info(format!(
                "Loop complete after {} iteration(s).",
                iteration
            )));
            return Ok(TurnOutcome::Ended(last_report));
        }
        // Both turns must be no-ops: a model that pauses once after real work
        // may still take the next step on the following turn.
        if !tools_ran
            && !previous_ran_tools
            && commands::loop_is_stuck(previous_answer.as_deref(), &answer)
        {
            app.apply(Update::Info(format!(
                "Loop stopped: the model repeated its answer without taking any action. The task did not report {}.",
                commands::LOOP_DONE
            )));
            return Ok(TurnOutcome::Ended(last_report));
        }
        previous_answer = Some(answer);
        previous_ran_tools = tools_ran;

        if iteration == max {
            app.apply(Update::Info(format!(
                "Loop stopped after the {} iteration cap; the task did not report {}.",
                max,
                commands::LOOP_DONE
            )));
        }
    }

    Ok(TurnOutcome::Ended(last_report))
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

    let mut dirty = false;
    let quit = loop {
        tokio::select! {
            _ = &mut task => break false,
            _ = tokio::time::sleep(Duration::from_millis(33)) => {
                // `drain_updates` reports what arrived; a collapse toggle and a
                // reaped shell change the screen too, so all three feed one flag.
                dirty |= drain_updates(updates, app);
                let mut quit = false;
                loop {
                    match events.try_recv() {
                        Ok(event) => {
                            dirty |= app.event_changes_screen(&event);
                            match app.handle_event(event) {
                                Some(Action::Copy(text)) => {
                                    if let Err(error) = terminal.copy_text(&text) {
                                        app.apply(Update::Warning(format!(
                                            "Could not copy selection: {error}"
                                        )));
                                    }
                                    dirty = true;
                                }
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
                dirty |= app.tick();
                if dirty {
                    terminal.draw(app)?;
                    dirty = false;
                }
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

    let expanded =
        crate::mentions::expand_with_installed_agents(target, std::path::Path::new(&cwd));
    if expanded
        .warnings
        .iter()
        .any(|w| w.contains("could not read"))
    {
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

    history.push(ChatMessage::new(Role::USER, review_prompt.clone()));
    store.append_message(&session.id, *next_seq, &NewMessage::user(&review_prompt))?;
    *next_seq += 1;

    let mut observer = TuiObserver {
        tx: updates_tx.clone(),
        current_child: None,
    };
    let (mut approver, permission_tx, admin_tx) = TuiApprover::new(updates_tx.clone());
    let decision_responder = TuiDecisionResponder::new(updates_tx.clone());
    let decision_tx = decision_responder.1.clone();
    decision::decision_api().set_responder(Some(decision_responder.0.clone()));
    // `/review` owns its input prompt, so nothing steers it mid-review.
    let steering = Steering::default();
    let cancel = CancelToken::default();
    let turn = repl::run_once_with(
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

    let mut dirty = false;
    let quit = loop {
        tokio::select! {
            result = &mut turn => {
                if let Err(error) = result {
                    app.apply(Update::Error(format!("{:#}", error)));
                }
                break false;
            }
            _ = tokio::time::sleep(Duration::from_millis(33)) => {
                dirty |= drain_updates(updates, app);
                let mut quit = false;
                loop {
                    match events.try_recv() {
                        Ok(event) => {
                            dirty |= app.event_changes_screen(&event);
                            match app.handle_event(event) {
                                Some(Action::Copy(text)) => {
                                    if let Err(error) = terminal.copy_text(&text) {
                                        app.apply(Update::Warning(format!(
                                            "Could not copy selection: {error}"
                                        )));
                                    }
                                    dirty = true;
                                }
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
                                Some(Action::Admin(reply)) => {
                                    let _ = admin_tx.send(reply);
                                }
                                Some(Action::Decide(n)) => {
                                    let _ = decision_tx.send(n);
                                    app.clear_decision_prompt();
                                }
                                Some(Action::DecideFree(text)) => {
                                    decision_responder.0.set_free_text(text);
                                    app.clear_decision_prompt();
                                }
                                Some(Action::DecideMulti(indices)) => {
                                    decision_responder.0.set_multi(indices);
                                    app.clear_decision_prompt();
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
                dirty |= app.tick();
                if dirty {
                    terminal.draw(app)?;
                    dirty = false;
                }
            }
        }
    };

    drain_updates(updates, app);
    // Clear the responder here too, not just in `run_ui_turn`: leaving it
    // installed keeps the process "interactive" for every later turn, and a
    // later `decision_ask` would raise its modal into a channel whose UI loop
    // has ended — waiting out the full default timeout instead of failing open.
    decision::decision_api().set_responder(None);
    app.clear_decision_prompt();
    app.apply(Update::Busy(false));
    app.tick();
    terminal.draw(app)?;
    Ok(quit)
}
