//! Full-screen chat front end.
//!
//! This module is the bridge between the `tui` crate (terminal/keyboard) and
//! the `chat` crate (HTTP/tool loop). The chat loop runs concurrently with the
//! event loop so the UI stays responsive while a request is in flight.

use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::Duration;

use agents::AgentStore;
use anyhow::Result;
use chat::{
    CancelToken, ChatMessage, ChatObserver, Role, SessionOptions, Steering, SubagentEvent,
    SubagentInfo, complete,
};
use commands::{COMMANDS, ToggleArg, help_text, is_command, is_exit, subcommands};
use reqwest::Client;
use store::{NewMessage, Session, Store};
use tokio::sync::oneshot;
use tui::{
    Action, App, CommandEntry, ContextLevel, ContextUsage, Event, EventReader, Terminal, Todos,
    Update,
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

mod clear;
mod dispatch;
mod effort_ui;
mod mcp_flow;
mod observer;
mod provider;
mod session;
mod slash;
mod turn;

use clear::*;
use dispatch::*;
use effort_ui::*;
use mcp_flow::*;
use observer::*;
use provider::*;
use session::*;
use slash::*;
use turn::*;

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

#[cfg(test)]
#[path = "../test/compaction.rs"]
mod compaction_tests;

/// What the event loop carries between passes: the steering queue shared with a
/// running turn, the confirmations waiting for a `y`, and the repaint flag.
#[derive(Default)]
pub(crate) struct LoopState {
    /// Steering messages typed while a turn is running. They are delivered into
    /// that turn; failed turns hand their undelivered text back here.
    steering: Steering,
    /// One cancellation token for the whole app loop: reset before every turn,
    /// cancelled on Esc.
    cancel: CancelToken,
    /// An in-flight agent-form system-prompt generation.
    generation: Option<AgentGeneration>,
    pending_skill_remove: Option<(String, commands::SkillScope)>,
    pending_skill_edit: Option<(String, commands::SkillScope)>,
    /// `/skill add` waiting on the project/global picker.
    pending_skill_add: Option<String>,
    /// A `/workflow add` draft waiting for a `y` confirmation.
    pending_workflow_draft: Option<(String, commands::WorkflowDraft)>,
    /// A `/workflow edit` waiting for `$EDITOR`.
    pending_workflow_edit: Option<commands::Workflow>,
    /// A `/workflow remove` waiting for a `y` confirmation.
    pending_workflow_remove: Option<String>,
    /// A `/memorize` plan waiting for `y`. The handle is captured with the plan
    /// so applying it cannot pick up a different project.
    pending_memorize: Option<(app::memorize::Plan, store::MemoryStore)>,
    /// Text the user submitted while a turn was running, held until that turn
    /// ends or the next submission picks it up.
    steer_queue: Vec<String>,
    /// `/mcp add` asking for env values, then a confirmation.
    mcp_flow: Option<McpFlow>,
    provider_flow: Option<ProviderFlow>,
    /// The `(model, context window)` list behind the open `/models` picker, so
    /// a pick maps the chosen name back to its context window.
    models_list: Vec<(String, Option<usize>)>,
}

impl LoopState {
    /// Enter clears the input, so a submission collected here and text removed
    /// from the running turn's queue are always distinct.
    fn take_submission(&mut self, app: &mut App, polled: &Polled) -> Option<String> {
        polled.submit.clone().or_else(|| {
            // Only start a new turn from the queue when nothing is running;
            // otherwise the text belongs to the turn that will read it.
            if app.busy() || self.steer_queue.is_empty() {
                None
            } else {
                Some(std::mem::take(&mut self.steer_queue).join("\n\n"))
            }
        })
    }

    /// A turn is running, so Enter means "steer": the text is delivered to that
    /// turn rather than starting a second one.
    fn steer_while_busy(&mut self, text: &str, app: &mut App) -> bool {
        if is_exit(text) {
            return true;
        }
        if is_command(text) {
            app.apply(Update::Warning(
                "Commands cannot run while a turn is in progress. Press Esc to interrupt it first."
                    .to_string(),
            ));
            return false;
        }
        self.steer_queue.push(text.to_string());
        app.apply(Update::Info(if app.streaming_answer() {
            // Steering cannot rewrite an answer already being written, so be
            // honest about when it takes effect.
            "Steering: the model was already answering, so this message is read right after that answer.".to_string()
        } else {
            "Steering: this message is read at the model's next step. Esc interrupts the turn entirely.".to_string()
        }));
        false
    }

    /// Drives the agent form's AI system-prompt generation.
    ///
    /// The request runs as a concurrent task so the form stays responsive, and the
    /// result is picked up without blocking. Nobody asked for this request and it
    /// has no session to bill, so the token counts are dropped rather than
    /// attributed to whichever session happened to open the form.
    fn pump_generation(
        &mut self,
        client: &Client,
        session: &Session,
        api_key: String,
        app: &mut App,
    ) -> bool {
        if !app.agent_form_needs_generation() {
            // Not generating: drop any in-flight task (the user cancelled).
            if let Some(generation) = self.generation.take() {
                generation.task.abort();
            }
            return false;
        }

        if self.generation.is_none() {
            let Some(form) = app.agent_form().cloned() else {
                return false;
            };
            let client = client.clone();
            let session = session.clone();
            let (tx, rx) = oneshot::channel();
            let task = tokio::spawn(async move {
                let prompt = format!(
                    "You are a helpful assistant. Write a concise system prompt for an agent named \"{}\".\n\nDescription: {}\n\nReturn only the system prompt text, nothing else.",
                    form.name, form.description
                );
                let history = vec![ChatMessage::new(Role::USER, prompt)];
                let result = complete(
                    &client,
                    &session,
                    &api_key,
                    &history,
                    None,
                    &chat::CancelToken::default(),
                    &mut None,
                )
                .await;
                let _ = tx.send(result);
            });
            self.generation = Some(AgentGeneration { task, rx });
        }

        let Some(generation) = self.generation.as_mut() else {
            return false;
        };
        match generation.rx.try_recv() {
            Ok(Ok(prompt)) => {
                app.set_agent_generated_prompt(prompt);
            }
            Ok(Err(error)) => {
                if let Some(form) = app.agent_form_mut() {
                    form.generating = false;
                    form.error = Some(format!("AI generation failed: {error:#}"));
                }
            }
            // Still in flight, or the task vanished without sending: either way
            // the form must not spin on "Generating…" forever.
            Err(oneshot::error::TryRecvError::Closed) => {
                if let Some(form) = app.agent_form_mut() {
                    form.generating = false;
                    form.error = Some("AI generation was interrupted.".to_string());
                }
            }
            // Still in flight; nothing to draw yet.
            Err(oneshot::error::TryRecvError::Empty) => return false,
        }
        self.generation = None;
        true
    }

    /// Text a finished turn never read belongs to the next submission, prefilled
    /// into the input so one Enter sends it instead of losing what was typed.
    /// Returns the text that ended up in the input, if any.
    fn prefill_drained(&mut self, drained: Vec<String>, app: &mut App) -> Option<String> {
        let mut combined = None;
        for text in drained {
            let existing = app.input().to_string();
            let merged = if existing.trim().is_empty() {
                text
            } else {
                format!("{}\n{}", existing, text)
            };
            app.set_input(merged.clone());
            combined = Some(merged);
        }
        combined
    }
}

/// Starts the full-screen loop and runs it until the user quits.
///
/// The turn runs concurrently with the event loop, so the screen stays live while
/// a request is in flight. [`ChatSession`] owns the conversation and the screen;
/// this function owns the loop that drives them.
pub async fn run_chat(
    client: &Client,
    session: &Session,
    api_key: &str,
    cfg: &AgentsConfig,
    store: &mut Store,
    options: SessionOptions,
    history: Vec<ChatMessage>,
    next_seq: i64,
    background_subagents: bool,
) -> Result<()> {
    let mode = chat::TurnMode::interactive().with_background_subagents(background_subagents);
    chat::with_turn_mode(
        mode,
        run_chat_inner(
            client, session, api_key, cfg, store, options, history, next_seq,
        ),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_chat_inner(
    client: &Client,
    session: &Session,
    api_key: &str,
    cfg: &AgentsConfig,
    store: &mut Store,
    options: SessionOptions,
    history: Vec<ChatMessage>,
    next_seq: i64,
) -> Result<()> {
    let session = session.clone();
    let api_key = api_key.to_string();

    let terminal = Terminal::enter()?;
    let (reader, events) = EventReader::spawn()?;
    let (updates_tx, updates) = mpsc::channel::<Update>();

    let mut app = App::new(effort_session_title(&session, &options));
    configure_palette(&mut app);
    publish_todos(updates_tx.clone());
    publish_decisions(updates_tx.clone());
    let jobs_tx = updates_tx.clone();
    tools::set_background_job_listener(Some(std::sync::Arc::new(move |message| {
        let _ = jobs_tx.send(Update::Info(message));
    })));
    adopt_todos_for(&session, &mut app);
    seed_history(&mut app, &history);
    // A resumed session may already carry a compaction summary; show the span it
    // replaced, or the reader has no way to look at what was folded away.
    push_compacted_boundary(store, &session, &mut app);

    let mut chat = ChatSession::new(
        store, session, api_key, options, history, next_seq, app, terminal,
    );
    chat.sync_effort_status();
    let mut state = LoopState::default();
    let mut context_alert = context::ContextAlert::default();

    // Everything after the listener and session exist runs inside one async block so
    // every exit path (including startup failure and quit/error) unregisters the
    // listener and clears this session's active jobs in one place.
    let outcome: Result<()> = async {
        if chat
            .auto_compact_on_threshold(client, &updates_tx, &events, &updates, &mut context_alert)
            .await?
        {
            return Ok(());
        }

        let mut dirty = true;
        loop {
            let mut polled = poll_ui(&events, &updates, chat.app(), Some(&state.steering));
            if polled.quit {
                break;
            }
            dirty |= polled.changed;

            if let Some(text) = polled.copy.take() {
                if let Err(error) = chat.terminal().copy_text(&text) {
                    chat.warning(format!("Could not copy selection: {error}"));
                }
                dirty = true;
            }

            if let Some(text) =
                state.prefill_drained(std::mem::take(&mut polled.steer_drained), chat.app())
            {
                state.steer_queue.push(text);
            }

            if polled.interrupt {
                chat.app().apply(Update::Busy(false));
                chat.info("Interrupted.");
                dirty = true;
            }

            if let Some(id) = polled.kill_managed_job.take() {
                match tools::with_background_owner(Some(&chat.row().id), || {
                    tools::kill_background_job(&id)
                }) {
                    Ok(message) => chat.info(message),
                    Err(error) => chat.warning(error),
                }
                dirty = true;
            }

            if polled.background {
                // Only reachable out of a turn, which is the one case where there is
                // no `bash` call to move. Saying so beats swallowing the key: the user
                // pressed something and deserves to know why nothing happened.
                chat.info("Ctrl-B backgrounds a running bash call; nothing is running right now.");
                dirty = true;
            }

            if let Some(index) = polled.toggle_collapse {
                chat.app().toggle_collapse(index);
                dirty = true;
            }

            if let Some(target) = polled.pick_session.take() {
                dirty |= handle_session_pick(
                    &mut chat,
                    target,
                    client,
                    &updates_tx,
                    &events,
                    &updates,
                    &mut context_alert,
                )
                .await?;
            }

            if let Some(provider) = polled.pick_provider.take() {
                if let Some(flow) = state.provider_flow.take() {
                    state.provider_flow = chat
                        .advance_provider_picker(flow, &provider, client)
                        .await?;
                    dirty = true;
                }
            }

            if let Some(model) = polled.pick_provider_model.take() {
                if let Some(flow) = state.provider_flow.take() {
                    let previous_window = chat.row().context_window;
                    state.provider_flow =
                        chat.advance_provider_picker(flow, &model, client).await?;
                    if chat.row().context_window != previous_window {
                        context_alert = context::ContextAlert::default();
                    }
                    dirty = true;
                }
            }

            if polled.cancel_provider {
                state.provider_flow = None;
                chat.info("Provider selection cancelled.");
                dirty = true;
            }

            if let Some(model) = polled.pick_model.take() {
                dirty |=
                    handle_model_pick(&mut chat, model, &state.models_list, &mut context_alert);
                state.models_list.clear();
            }

            if let Some(effort) = polled.pick_effort.take() {
                dirty |= handle_effort_pick(&mut chat, effort);
            }

            if let Some(seq) = polled.rewind.take() {
                dirty |= handle_rewind(&mut chat, seq, &mut context_alert);
            }

            if let Some(scope) = polled.pick_skill_scope.take() {
                if let Some(name) = state.pending_skill_add.take() {
                    let scope = if scope == commands::SkillScope::Global {
                        "global"
                    } else {
                        "project"
                    };
                    create_skill(&mut chat, &name, scope, &reader);
                    dirty = true;
                }
            }

            if let Some((name, scope)) = state.pending_skill_edit.take() {
                run_editor(&name, scope, &mut chat, &reader);
                dirty = true;
            }

            if let Some(workflow) = state.pending_workflow_edit.take() {
                run_workflow_editor(workflow, &mut chat, &reader);
                dirty = true;
            }

            if let Some(text) = state.take_submission(chat.app(), &polled) {
                if chat.app().busy() {
                    if state.steer_while_busy(&text, chat.app()) {
                        break;
                    }
                    dirty = true;
                    continue;
                }
                match run_submission(
                    &mut chat,
                    &mut state,
                    text,
                    client,
                    cfg,
                    &updates_tx,
                    &events,
                    &updates,
                    &mut context_alert,
                )
                .await?
                {
                    SubmissionResult::Continue => dirty = true,
                    SubmissionResult::Quit => break,
                }
            }

            if polled.agent_form_done {
                // Save on the Done key press, so the confirmation is visible before
                // the form goes away.
                if let Some(agent) = chat.app().take_agent_form() {
                    match agent_store_save(&agent) {
                        Ok(()) => chat.info(format!(
                            "Agent '{}' created with {} permission rule(s).",
                            agent.name,
                            agent.permissions.len()
                        )),
                        Err(error) => chat.error(format!(
                            "Could not save agent '{}': {:#}",
                            agent.name, error
                        )),
                    }
                }
                dirty = true;
            }

            {
                let (session, api_key) = (chat.row().clone(), chat.key().to_string());
                let app = chat.app();
                dirty |= state.pump_generation(client, &session, api_key, app);
            }

            // A background shell finishes without any chat update, so the loop has to
            // poll for it; `tick` reports whether reaping one changed the screen.
            let model_jobs: Vec<_> = tools::list_background_jobs_for(&chat.row().id)
                .into_iter()
                .map(|job| tui::ManagedJobRow {
                    id: job.id,
                    kind: job.kind,
                    label: job.label,
                    command: job.command,
                    status: job.status,
                    log: job.log,
                })
                .collect();
            let app = chat.app();
            app.apply(Update::BackgroundJobs(model_jobs));
            dirty |= app.tick();

            // Only the open shells panel needs periodic repaints: a running job
            // can append output without sending an update. The shell count, form
            // edits and form generation results are already covered above.
            if chat.app().shell_picker().is_some() && chat.app().running_shells() > 0 {
                dirty = true;
            }

            if dirty {
                chat.repaint()?;
                dirty = false;
            }
            tokio::time::sleep(Duration::from_millis(33)).await;
        }
        Ok(())
    }
    .await;

    tools::set_background_job_listener(None);
    session::clear_background_jobs_for(chat.row());
    outcome
}
/// Builds the `/`-command and `@`-mention palettes from installed commands,
/// skills and agents.
fn configure_palette(app: &mut App) {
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
    set_skill_entries(app);
    set_mention_entries(app);
}

/// Adopts a session the user picked, then checks the context thresholds. Returns
/// `true` when the loop should stop.
async fn handle_session_pick(
    chat: &mut ChatSession<'_>,
    target: String,
    client: &Client,
    updates_tx: &Sender<Update>,
    events: &Receiver<Event>,
    updates: &Receiver<Update>,
    context_alert: &mut context::ContextAlert,
) -> Result<bool> {
    chat.app().close_picker();
    if chat.app().busy() {
        chat.warning("Wait for the current turn before switching sessions.");
        return Ok(false);
    }
    match chat.switch(&target) {
        Ok(()) => {
            *context_alert = context::ContextAlert::default();
            chat.auto_compact_on_threshold(client, updates_tx, events, updates, context_alert)
                .await
        }
        Err(error) => {
            chat.error(format!("Could not switch session: {:#}", error));
            Ok(false)
        }
    }
}

/// Adopts the model the user picked in the `/models` list, staying on the
/// current provider. The fetched list supplies the model's context window.
fn handle_model_pick(
    chat: &mut ChatSession<'_>,
    model: String,
    models: &[(String, Option<usize>)],
    context_alert: &mut context::ContextAlert,
) -> bool {
    chat.app().close_picker();
    if chat.app().busy() {
        chat.warning("Wait for the current turn before switching models.");
        return true;
    }
    let context_window = models
        .iter()
        .find(|(name, _)| name == &model)
        .and_then(|(_, window)| *window);
    match chat.switch_model(&model, context_window) {
        Ok(()) => {
            *context_alert = context::ContextAlert::default();
            chat.info(format!(
                "Switched to model '{}' (session {}).",
                chat.row().model,
                crate::short_session_id(&chat.row().id)
            ));
        }
        Err(error) => chat.error(format!("Could not switch model: {:#}", error)),
    }
    true
}

fn handle_effort_pick(chat: &mut ChatSession<'_>, effort: String) -> bool {
    chat.app.close_picker();
    if chat.app.busy() {
        chat.warning("Wait for the current turn before changing effort.");
        return true;
    }
    match chat.set_effort(&effort) {
        Ok(()) => chat
            .app
            .set_title(effort_session_title(&chat.session, &chat.options)),
        Err(error) => chat.error(format!("Could not set effort: {error:#}")),
    }
    true
}

/// Rewinds to a stored turn and reseeds the screen from the reloaded history.
fn handle_rewind(
    chat: &mut ChatSession<'_>,
    seq: i64,
    context_alert: &mut context::ContextAlert,
) -> bool {
    chat.app().close_picker();
    if chat.app().busy() {
        chat.warning("Wait for the current turn before rewinding.");
        return true;
    }
    match chat.rewind(seq) {
        Ok(()) => {
            // The old transcript no longer matches the history, so wipe it and
            // seed the restored messages from scratch.
            chat.reseed_after_rewind();
            // A rewind may have kept the compaction (it only clears the summary
            // when it goes back past the boundary), so re-derive the boundary row
            // for the span that still stands.
            chat.push_compacted_boundary();
            // Not a threshold crossing: reseed the gauge and the alert without
            // warning or auto-compacting.
            *context_alert = context::ContextAlert::default();
            chat.update_context_gauge();
            chat.info(format!(
                "Rewound to the selected turn; {} messages remain.",
                chat.user_message_count()
            ));
        }
        Err(error) => chat.error(format!("Could not rewind: {:#}", error)),
    }
    true
}

fn create_skill(chat: &mut ChatSession<'_>, name: &str, scope: &str, reader: &EventReader) {
    let store = if scope == "global" {
        match commands::SkillStore::default() {
            Ok(store) => store,
            Err(error) => {
                chat.error(format!("Could not open global skill store: {error:#}"));
                return;
            }
        }
    } else {
        commands::SkillStore::for_project(
            std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
        )
    };
    let content = format!(
        "---\nname: {name}\ndescription: \"\"\n---\n\n# {name}\n\nAdd your instructions here.\n"
    );
    match store.create(name, &content) {
        Ok(path) => match store.edit_command(name) {
            Ok((mut command, _)) => {
                reader.pause();
                let result = chat.terminal().run_external(&mut command);
                reader.resume();
                match result {
                    Ok(true) => chat.info(format!("Created {scope} skill at {}.", path.display())),
                    Ok(false) => chat.warning(format!(
                        "Created skill at {}, but the editor exited with an error.",
                        path.display()
                    )),
                    Err(error) => chat.error(format!(
                        "Created skill at {}, but could not run editor: {error}",
                        path.display()
                    )),
                }
            }
            Err(error) => chat.error(format!(
                "Created skill at {}, but could not open editor: {error:#}",
                path.display()
            )),
        },
        Err(error) => chat.error(format!("Could not create skill '{}': {error:#}", name)),
    }
}

/// Opens a skill's `SKILL.md` in the user's editor.
///
/// The editor needs raw mode off and stdin, so the background reader is paused
/// for the duration or it steals the editor's keystrokes.
fn run_editor(
    name: &str,
    scope: commands::SkillScope,
    chat: &mut ChatSession<'_>,
    reader: &EventReader,
) {
    let store = if scope == commands::SkillScope::Project {
        commands::SkillStore::for_project(
            std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
        )
    } else {
        match commands::SkillStore::default() {
            Ok(store) => store,
            Err(error) => {
                chat.error(format!("Could not open skill store: {error:#}"));
                return;
            }
        }
    };
    let outcome = match store.edit_command(name) {
        Ok((mut command, path)) => {
            // The editor needs raw mode off and stdin, so the background reader is
            // paused for the duration or it steals the editor's keystrokes.
            reader.pause();
            let result = chat.terminal().run_external(&mut command);
            reader.resume();
            match result {
                Ok(true) => format!("Edited {}.", path.display()),
                Ok(false) => format!(
                    "The editor exited with an error while editing {}.",
                    path.display()
                ),
                Err(error) => format!("Could not run the editor for skill '{}': {}", name, error),
            }
        }
        Err(error) => format!("Could not edit skill '{}': {:#}", name, error),
    };
    if outcome.starts_with("Could not") {
        chat.error(outcome);
    } else if outcome.starts_with("The editor") {
        chat.warning(outcome);
    } else {
        chat.info(outcome);
    }
}

/// Opens a saved workflow TOML in `$EDITOR`, then re-reads and re-validates it
/// in place. The editor needs raw mode off and stdin, so the background reader
/// is paused for the duration.
fn run_workflow_editor(
    workflow: commands::Workflow,
    chat: &mut ChatSession<'_>,
    reader: &EventReader,
) {
    let path = match commands::WorkflowStore::default()
        .and_then(|store| store.workflow_path(&workflow.name))
    {
        Ok(path) => path,
        Err(error) => {
            chat.error(format!(
                "Could not open workflow '{}': {error:#}",
                workflow.name
            ));
            return;
        }
    };
    let editor = commands::editor_command();
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(format!("{editor} \"$1\""))
        .arg("sh")
        .arg(&path);
    reader.pause();
    let result = chat.terminal().run_external(&mut command);
    reader.resume();
    let outcome = match result {
        Ok(true) => {
            match commands::WorkflowStore::default().and_then(|store| store.read(&workflow.name)) {
                Ok(_) => format!("Re-read and validated {}.", path.display()),
                Err(error) => {
                    let message = error.to_string();
                    if message.contains("does not match its filename") {
                        format!(
                            "{message}\n  Hint: the workflow name inside the file no longer matches the filename. The file was not moved or deleted — edit the name back, or rename the file to match, then try again."
                        )
                    } else {
                        format!("{message}")
                    }
                }
            }
        }
        Ok(false) => format!(
            "The editor exited with an error while editing {}.",
            path.display()
        ),
        Err(error) => format!(
            "Could not run the editor for workflow '{}': {}",
            workflow.name, error
        ),
    };
    if outcome.starts_with("Could not") {
        chat.error(outcome);
    } else if outcome.starts_with("The editor") {
        chat.warning(outcome);
    } else {
        chat.info(outcome);
    }
}
