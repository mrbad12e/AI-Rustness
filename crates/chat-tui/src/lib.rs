//! Full-screen chat front end.
//!
//! This module is the bridge between the `tui` crate (terminal/keyboard) and
//! the `chat` crate (HTTP/tool loop). The chat loop runs concurrently with the
//! event loop so the UI stays responsive while a request is in flight.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::Duration;

use anyhow::Result;
use agents::AgentStore;
use chat::{
    CancelToken, ChatMessage, ChatObserver, SessionOptions, Steering, SubagentEvent, SubagentInfo,
    complete, history_from_session, initial_history, system_prompt,
};
use commands::{COMMANDS, Command, ToggleArg, help_text, is_command, is_exit, subcommands};
use reqwest::Client;
use store::{LoadedSession, NewMessage, Session, Store};
use tokio::sync::oneshot;
use tui::{
    Action, App, CommandEntry, ContextLevel, ContextUsage, Event, EventReader, SessionChoice,
    Terminal, Todos, Update,
};

use app::config::{self, AgentsConfig};
use app::dream;
use app::mcp_cmd::{AddFlow, AddStep, mcp_inspect, mcp_list, mcp_remove, mcp_search};
use app::memory::{edit_memory_by_prefix, memory_report, remove_memory_by_prefix, short_id};
use app::mentions;
use app::models::fetch_models_timeout;
use app::{clip, prompt_parts, remember_active, short_session_id};
use repl::{activate_agent, compact_history, run_once_report, window_suffix};
use repl::{apply_memorize, plan_memorize};

mod slash;
mod observer;
mod provider;
mod session;
mod turn;
mod mcp_flow;
mod clear;

use slash::*;
use observer::*;
use provider::*;
use session::*;
use turn::*;
use mcp_flow::*;
use clear::*;

/// Show a `/schedule` report in the transcript.
///
/// The lines come from `app::schedule`, which is the same formatter `--schedules`
/// prints, so the two cannot diverge. The first line becomes the block's title row
/// (the listing's header, or a run's outcome) and the rest are indented under it, so
/// a report reads as one unit rather than as N unrelated transcript rows.
///
/// `InfoBlock` is the *replacing* update — deliberately: repeated `/schedule list`
/// used to stack an equally tall report each time. A confirmation (`add`, `enable`,
/// `remove`) must not come through here, because replacing it would erase the
/// listing the user is comparing against; those are plain `Update::Info` and
/// therefore append.
pub fn push_schedule_report(app: &mut App, lines: &[String]) {
    let Some((head, rest)) = lines.split_first() else {
        return;
    };
    let mut text = head.clone();
    for line in rest {
        text.push('\n');
        if line.starts_with("    ") {
            text.push_str(line.trim_start());
        } else {
            text.push_str("  ");
            text.push_str(line);
        }
    }
    app.apply(Update::InfoBlock(text));
}

pub use observer::TuiApprover;

#[cfg(test)]
#[path = "../test/approver.rs"]
mod approver_tests;

#[cfg(test)]
#[path = "../test/schedule_report.rs"]
mod schedule_report_tests;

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
    app.set_subcommands(
        COMMANDS
            .iter()
            .filter_map(|spec| {
                let verbs: Vec<CommandEntry> = subcommands(spec.name)
                    .iter()
                    .map(|verb| CommandEntry {
                        name: verb.name.to_string(),
                        arguments: verb.arguments.to_string(),
                        description: verb.description.to_string(),
                    })
                    .collect();
                (!verbs.is_empty()).then(|| (spec.name.to_string(), verbs))
            })
            .collect(),
    );
    set_skill_entries(&mut app);
    set_mention_entries(&mut app);
    // Watch the model's TODO list so a plan is visible while it is worked on.
    publish_todos(updates_tx.clone());
    // Watch the model's decision list so pending questions are visible while
    // the turn waits on `decision_ask`.
    publish_decisions(updates_tx.clone());
    // The pane groups items by owner and marks this session's list as the main
    // one; a child's list appears as its own group instead of merging in.
    adopt_todos_for(&session, &mut app);
    seed_history(&mut app, &history);
    // A resumed session may already carry a compaction summary; show the span it
    // replaced, or the reader has no way to look at what was folded away.
    push_compacted_boundary(store, &session, &mut app);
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
    // `/mcp add` asks for env values and then a confirmation, using the chat
    // input; `None` means no add is in progress.
    let mut mcp_flow: Option<McpFlow> = None;
    let mut pending_skill_remove: Option<String> = None;
    let mut pending_skill_edit: Option<String> = None;
    // A `/memorize` plan waiting for the user to type `y`. The memory handle is
    // captured with the plan so applying it cannot pick up a different project.
    let mut pending_memorize: Option<(app::memorize::Plan, store::MemoryStore)> = None;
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
                        // A rewind may have kept the compaction (it only clears
                        // the summary when the rewind goes back past the
                        // boundary), so re-derive the boundary row for the span
                        // that still stands.
                        push_compacted_boundary(store, &session, &mut app);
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
            if let Some((plan, memory)) = pending_memorize.take() {
                if text.trim().eq_ignore_ascii_case("y") {
                    match apply_memorize(store, &memory, &plan) {
                        Ok(applied) => {
                            for line in app::memorize::report_lines(&applied) {
                                app.apply(Update::Info(line));
                            }
                        }
                        Err(error) => app.apply(Update::Error(format!(
                            "Could not apply the memory plan: {:#}",
                            error
                        ))),
                    }
                } else {
                    app.apply(Update::Info("Memory plan discarded; nothing was changed.".to_string()));
                }
            } else if let Some(name) = pending_skill_remove.take() {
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
            } else if let Some(flow) = mcp_flow.take() {
                mcp_flow = advance_mcp_add_input(flow, &text, &mut app).await;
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
                    // The chosen model may report a different context window,
                    // and the new session gets its own TODO list and jobs.
                    context_alert = context::ContextAlert::default();
                    reset_todos_for(&session, &mut app);
                    reset_background_jobs_for(&session);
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
                        // The transcript just gained a compacted span; show a
                        // boundary row so the reader can expand it to see what
                        // was folded. `session` reflects the compaction now.
                        push_compacted_boundary(store, &session, &mut app);
                    }
                    CommandOutcome::Memory(action) => {
                        let memory = store::MemoryStore::new(chat::launch_dir());
                        match action {
                            commands::MemoryAction::List => {
                                match memory_report(&memory) {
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
                                match edit_memory_by_prefix(&memory, &id, &body) {
                                    Ok(edited) => app.apply(Update::Info(format!(
                                        "Edited memory {}. It applies on the next history build.",
                                        short_id(&edited)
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
                                        short_id(&memory.id),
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
                                match remove_memory_by_prefix(&memory, &id) {
                                    Ok(removed) => app.apply(Update::Info(format!(
                                        "Removed memory {}. It will not be injected into the next session.",
                                        short_id(&removed)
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
                        let mut usage = None;
                        let dreamed = crate::dream::run_dream(
                            client,
                            &session,
                            &api_key,
                            store,
                            &chat::launch_dir(),
                            0,
                            &mut observer,
                            &mut usage,
                        )
                        .await;
                        repl::record_usage(
                            store,
                            &session,
                            store::RequestKind::Dream,
                            usage,
                            &mut observer,
                        );
                        match dreamed {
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
                    CommandOutcome::Clear => {
                        // The handoff is written by the model in an ordinary
                        // turn: `str_replace` there is gated by this session's
                        // `ask_tool("str_replace")` rule, so the user approves each
                        // section edit in the permission panel. That is the whole
                        // safety story — a single blind whole-file write of the only
                        // record of a session is exactly where a mistake is
                        // unrecoverable — so the reset below happens only after the
                        // file has been read back and checked.
                        let launch_dir = chat::launch_dir();
                        match app::handoff::clear_prepare(&launch_dir) {
                            Ok((existing, seeded)) => {
                                if seeded {
                                    app.apply(Update::Info(
                                        "Seeded HANDOFF.md with the section template; the model \
                                         will fill it in with edits you approve."
                                            .to_string(),
                                    ));
                                }
                                let prompt = app::handoff::clear_prompt(&existing, seeded);
                                cancel.reset();
                                let quit = run_ui_turn(
                                    client,
                                    &mut session,
                                    &api_key,
                                    &options,
                                    &mut history,
                                    &mut next_seq,
                                    store,
                                    Submission::Composed {
                                        prompt: &prompt,
                                        display: "/clear — writing HANDOFF.md",
                                    },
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
                                // Verification, not trust: "the model said it
                                // wrote the file" is not evidence, and resetting
                                // on an unusable handoff would destroy the session
                                // it describes.
                                match app::handoff::clear_finish(
                                    &launch_dir,
                                    &app::handoff::fact_sections(&history),
                                ) {
                                    Ok(outcome) => {
                                        app.apply(Update::Info(format!(
                                            "Handoff written to {} ({} chars{}).",
                                            outcome.path,
                                            outcome.chars,
                                            if outcome.facts_appended {
                                                ", with the files and commands appended"
                                            } else {
                                                ""
                                            }
                                        )));
                                        reset_after_clear(
                                            store,
                                            &mut session,
                                            &mut app,
                                            &mut api_key,
                                            &mut options,
                                            &mut history,
                                            &mut next_seq,
                                        )?;
                                        push_compacted_boundary(store, &session, &mut app);
                                        context_alert = context::ContextAlert::default();
                                        refresh_context_usage(
                                            &mut app,
                                            &history,
                                            &mut context_alert,
                                            session_context_window(&session),
                                        );
                                    }
                                    Err(error) => app.apply(Update::Error(format!(
                                        "The handoff is not usable yet, so this session was kept: \
                                         {:#}",
                                        error
                                    ))),
                                }
                            }
                            Err(error) => app.apply(Update::Error(format!(
                                "Could not prepare HANDOFF.md: {:#}",
                                error
                            ))),
                        }
                        dirty = true;
                    }
                    CommandOutcome::Memorize(task) => {
                        // Two stages, because the TUI cannot block on stdin for a
                        // confirmation: the plan is shown now, and the `y` is taken
                        // from the input line by the `pending_memorize` branch.
                        let mut observer = TuiObserver {
                            tx: updates_tx.clone(),
                            current_child: None,
                        };
                        match plan_memorize(
                            client,
                            &session,
                            &api_key,
                            store,
                            &history,
                            &task,
                            &mut observer,
                        )
                        .await
                        {
                            Ok((plan, orientation)) => {
                                let memory = store::MemoryStore::new(chat::launch_dir());
                                let lines = app::memorize::plan_lines(&plan, &orientation);
                                if plan
                                    .verdicts
                                    .iter()
                                    .all(|verdict| matches!(
                                        verdict,
                                        app::memorize::Verdict::Keep { .. }
                                    ))
                                {
                                    for line in lines {
                                        app.apply(Update::Info(line));
                                    }
                                    app.apply(Update::Info(
                                        "Nothing to change; memory was left as it is.".to_string(),
                                    ));
                                } else {
                                    for line in lines {
                                        app.apply(Update::Info(line));
                                    }
                                    app.apply(Update::Info(
                                        "Type 'y' to apply this plan, anything else to cancel."
                                            .to_string(),
                                    ));
                                    pending_memorize = Some((plan, memory));
                                }
                            }
                            Err(error) => app.apply(Update::Error(format!(
                                "Memorizing failed: {:#}",
                                error
                            ))),
                        }
                        dirty = true;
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
                        options = SessionOptions::from_json(&session.options_json).with_retry_overrides_from_env();
                        // A new session gets a new TODO owner; do not carry the
                        // previous plan into it.
                        reset_todos_for(&session, &mut app);
                        reset_background_jobs_for(&session);
                        let (launch_dir, memory, handoff) = crate::prompt_parts(store);
                        history = initial_history(
                            &session,
                            &chat::PromptParts {
                                launch_dir: &launch_dir,
                                memory: &memory,
                                handoff: &handoff,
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
                        let previous_session_id = session.id.clone();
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
                                // Activating an agent either starts a fresh
                                // session or keeps this one, whose history may
                                // still carry a compaction summary: the new
                                // transcript has to show its span again.
                                push_compacted_boundary(store, &session, &mut app);
                                // An agent with a different provider/model
                                // starts a new session, which also gets its own
                                // TODO owner.
                                if session.id != previous_session_id {
                                    reset_todos_for(&session, &mut app);
                                    reset_background_jobs_for(&session);
                                }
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
                    CommandOutcome::Doctor => {
                        // A dead provider is the one slow check (bounded inside
                        // `fetch_models_timeout`), so say the UI is working and
                        // repaint before blocking the event loop on the network.
                        app.apply(Update::Busy(true));
                        terminal.draw(&mut app)?;
                        let checks =
                            app::doctor::run(client, store, &session, &api_key).await;
                        app.apply(Update::Busy(false));
                        // One replacing block: a second `/doctor` should replace
                        // the previous report instead of stacking another five
                        // rows above the conversation.
                        app.apply(Update::InfoBlock(
                            app::doctor::report_lines(&checks).join("\n"),
                        ));
                        dirty = true;
                    }
                    CommandOutcome::Export(request) => {
                        let dir = PathBuf::from(chat::launch_dir());
                        match app::transcript::export(
                            &session,
                            &history,
                            request.format,
                            request.path.as_deref(),
                            &dir,
                        ) {
                            Ok(outcome) => app.apply(Update::Info(format!(
                                "Exported {} message(s) as {} to {} ({} chars).",
                                outcome.messages,
                                outcome.format.label(),
                                outcome.path.display(),
                                outcome.chars
                            ))),
                            Err(error) => app.apply(Update::Error(format!(
                                "Could not export the transcript: {:#}",
                                error
                            ))),
                        }
                        dirty = true;
                    }
                    CommandOutcome::Import(path) => {
                        match app::transcript::import(
                            store,
                            &session,
                            &options.to_json(),
                            &path,
                        ) {
                            Ok(outcome) => {
                                for warning in &outcome.warnings {
                                    app.apply(Update::Warning(warning.clone()));
                                }
                                // Adopt through `switch_session`, the same path
                                // the picker uses: it reloads the stored rows,
                                // rebuilds the history, resets the TODOs and the
                                // background jobs, and reseeds the screen, so an
                                // imported session is indistinguishable from one
                                // opened from `/sessions`.
                                match switch_session(
                                    store,
                                    &outcome.session.id,
                                    &mut app,
                                    &mut session,
                                    &mut api_key,
                                    &mut options,
                                    &mut history,
                                    &mut next_seq,
                                ) {
                                    Ok(()) => {
                                        context_alert = context::ContextAlert::default();
                                        app.apply(Update::Info(format!(
                                            "Imported {} message(s) into session {}.",
                                            outcome.messages,
                                            short_session_id(&session.id)
                                        )));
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
                                        "Imported the transcript but could not open the new session: {:#}",
                                        error
                                    ))),
                                }
                            }
                            Err(error) => app.apply(Update::Error(format!(
                                "Could not import {}: {:#}",
                                path.display(),
                                error
                            ))),
                        }
                        dirty = true;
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
                    CommandOutcome::Loop(request) => {
                        let quit = run_ui_loop(
                            client,
                            &mut session,
                            &api_key,
                            &options,
                            &mut history,
                            &mut next_seq,
                            store,
                            request,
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
                    CommandOutcome::SkillRemove(name) => {
                        pending_skill_remove = Some(name);
                    }
                    CommandOutcome::SkillEdit(name) => {
                        pending_skill_edit = Some(name);
                    }
                    CommandOutcome::SkillInvoke(invocation) => {
                        // A skill invocation is an ordinary turn with a composed
                        // prompt, so it goes through the same live loop as a
                        // typed message: streaming, Esc, and the permission
                        // panel all behave identically. The task's `@`-mentions
                        // are expanded here, the skill file is not.
                        //
                        // `expand_and_activate` rather than the plain expander:
                        // a skill task may name `@mcp:<name>`, and that has to
                        // reach the session's rules before the turn starts or the
                        // server's tools would ask one call at a time.
                        let cwd = std::env::current_dir().unwrap_or_default();
                        let expanded = crate::mentions::expand_and_activate(
                            &invocation.task,
                            &cwd,
                            &mut session,
                            store,
                        )
                        .await;
                        for warning in &expanded.warnings {
                            app.apply(Update::Warning(warning.clone()));
                        }
                        let invocation = invocation.with_task(expanded.text);
                        app.apply(Update::Info(format!(
                            "Running skill '{}' from {}.",
                            invocation.name,
                            invocation.path.display()
                        )));
                        // The prompt is built before the borrow of `invocation`
                        // the loop does not need to outlive it.
                        let prompt = invocation.prompt();
                        cancel.reset();
                        let quit = run_ui_turn(
                            client,
                            &mut session,
                            &api_key,
                            &options,
                            &mut history,
                            &mut next_seq,
                            store,
                            Submission::Composed {
                                prompt: &prompt,
                                display: &invocation.display(),
                            },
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
                    CommandOutcome::None => {}
                    CommandOutcome::Mcp(action) => {
                        // The TUI runs read-only MCP commands inline and reports
                        // results as info; `add` needs interactive env prompts,
                        // so it instructs the user to run it from the REPL.
                        use commands::McpAction;
                        match action {
                            McpAction::Search(_)
                            | McpAction::Inspect(_)
                            | McpAction::List => {
                                // The app loop is already async, so awaiting is
                                // the only correct option: a nested runtime's
                                // `block_on` panics ("Cannot start a runtime from
                                // within a runtime") and left `/mcp` doing nothing.
                                let result = match action {
                                    McpAction::Search(term) => mcp_search(&term).await,
                                    McpAction::Inspect(name) => mcp_inspect(&name).await,
                                    McpAction::List => mcp_list(),
                                    _ => unreachable!(),
                                };
                                match result {
                                    // One block that supersedes the previous one:
                                    // running `/mcp search foo` a few times used
                                    // to stack an equally tall report each time
                                    // and push the conversation off screen.
                                    Ok(text) => {
                                        app.apply(Update::InfoBlock(text.trim_end().to_string()))
                                    }
                                    Err(error) => {
                                        app.apply(Update::Error(format!("mcp error: {error}")));
                                    }
                                }
                            }
                            McpAction::Add { name, global } => {
                                // The env questions and the confirmation run
                                // through the chat input; the turn loop
                                // consumes the submitted lines.
                                let scope = if global {
                                    app::mcp_cmd::Scope::Global
                                } else {
                                    app::mcp_cmd::Scope::Project
                                };
                                mcp_flow = start_mcp_add(&name, scope, &mut app).await;
                            }
                            McpAction::Remove(name) => match mcp_remove(&name) {
                                Ok(text) => app.apply(Update::Info(text)),
                                Err(error) => {
                                    app.apply(Update::Error(format!("mcp error: {error}")))
                                }
                            },
                            McpAction::Unknown(message) => app.apply(Update::Info(message)),
                        }
                    }
                    CommandOutcome::Schedule(action) => {
                        // `run` is the only verb that needs the model, and it goes
                        // through `repl::schedule::run_named` — the same function
                        // `--run-schedules` and the REPL use — so a manual run and
                        // a due run are one operation with one safety story.
                        //
                        // Reports (`list`, `log`, a run's outcome) go through
                        // `InfoBlock`, which *replaces* the previous block, so a
                        // repeated `/schedule list` does not stack an equally tall
                        // report each time. A confirmation (`add`, `enable`,
                        // `remove`) goes through `Info`, which appends: replacing it
                        // would wipe the listing the user is comparing against, and
                        // `/schedule log` right after `/schedule run` used to
                        // disappear that way.
                        match repl::schedule::handle(store, &action, &chat::launch_dir()) {
                            Ok(repl::schedule::Action::Lines(lines)) => {
                                push_schedule_report(&mut app, &lines);
                            }
                            Ok(repl::schedule::Action::Run(name)) => {
                                // A job can take minutes (a dream pass is one model
                                // request, an apply job is a whole turn), and this
                                // arm owns `store` for as long as it awaits, so the
                                // event loop cannot run. Say so before blocking:
                                // the status line's busy marker is the only feedback
                                // available until it returns.
                                app.apply(Update::Info(format!(
                                    "Running '{}' (this waits for the model)…",
                                    name
                                )));
                                app.apply(Update::Busy(true));
                                terminal.draw(&mut app)?;
                                let result = repl::schedule::run_named(
                                    client,
                                    store,
                                    &name,
                                    &api_key,
                                )
                                .await;
                                app.apply(Update::Busy(false));
                                match result {
                                    Ok(lines) => push_schedule_report(&mut app, &lines),
                                    Err(error) => app.apply(Update::Error(format!(
                                        "Running '{}' failed: {:#}",
                                        name, error
                                    ))),
                                }
                            }
                            Err(error) => {
                                app.apply(Update::Error(format!("{:#}", error)))
                            }
                        }
                        dirty = true;
                    }
                    CommandOutcome::Decide(n) => {
                        // Phase 2 answers through the same path the panel uses:
                        // `answer_by_number` stores the answer and `ask_and_wait`
                        // delivers it to the waiting tool. Bare `/decide` (n == 0)
                        // shows the pending question in the transcript.
                        let api = decision::decision_api();
                        match (api.newest_pending(), n) {
                            (Ok(Some(pending)), 0) => {
                                // One line per option: joined on a single line, a
                                // long question wrapped the labels out of sight and
                                // the numbers a user must type were unreadable.
                                let mut lines = format!("Pending: {}", pending.question);
                                if !pending.context.is_empty() {
                                    lines.push_str(&format!("\n  {}", pending.context));
                                }
                                for label in decision::DecisionApi::option_labels(&pending) {
                                    lines.push_str(&format!("\n  {label}"));
                                }
                                lines.push_str("\nAnswer it with /decide <n>.");
                                app.apply(Update::Info(lines));
                            }
                            (Ok(None), 0) => app.apply(Update::Info("No pending decision.".to_string())),
                            (Ok(Some(pending)), n) => match api.answer_by_number(n) {
                                Ok(decision) => app.apply(Update::Info(format!(
                                    "Decided: {}",
                                    decision
                                        .answer
                                        .and_then(|i| decision.options.get(i))
                                        .cloned()
                                        .unwrap_or_default()
                                ))),
                                Err(error) => app.apply(Update::Error(format!(
                                    "Could not decide {}: {error:#}",
                                    pending.id.short()
                                ))),
                            },
                            (Ok(None), _) => {
                                app.apply(Update::Info("No pending decision.".to_string()))
                            }
                            (Err(error), _) => app.apply(Update::Error(format!(
                                "Could not read decisions: {error:#}"
                            ))),
                        }
                    }
                CommandOutcome::Cost(action) => {
                        // A report, so `InfoBlock`: a repeated `/cost` must replace
                        // the previous block rather than stack an equally tall one,
                        // exactly like `/schedule list`.
                        let home = std::env::var_os("HOME").map(PathBuf::from);
                        match app::cost_report::report(
                            store,
                            &action,
                            Some(&session.id),
                            &chat::launch_dir(),
                            home.as_deref(),
                        ) {
                            Ok(lines) => push_schedule_report(&mut app, &lines),
                            Err(error) => app.apply(Update::Error(format!(
                                "Could not report cost: {:#}",
                                error
                            ))),
                        }
                        dirty = true;
                    }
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
                    Submission::Typed {
                        text: &prompt,
                        display: None,
                    },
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
                    let result = complete(
                        &client,
                        &session,
                        &api_key,
                        &history,
                        &chat::CancelToken::default(),
                        // Nobody asked for this request and it has no session to
                        // bill, so the counts are dropped rather than attributed
                        // to whichever session happened to open the form.
                        &mut None,
                    )
                    .await;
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

