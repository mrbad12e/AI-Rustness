//! What one submitted line turns into.
//!
//! A line that is not a command runs a turn. A line that *is* a command either
//! resolves to work this crate owns — a turn, a model request, a confirmation, a
//! session transition — or is pure UI that [`ChatSession::handle_command`] already
//! finished. This module performs the former; it is the dispatch the old
//! `run_chat` carried as one ~450-arm `match`.

use super::*;

/// Whether a submission ended the app or the loop should keep going.
pub(super) enum SubmissionResult {
    Continue,
    Quit,
}

/// Runs one submitted line: a confirmation, a slash command, or an ordinary turn.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_submission(
    chat: &mut ChatSession<'_>,
    state: &mut LoopState,
    text: String,
    client: &Client,
    cfg: &AgentsConfig,
    updates_tx: &Sender<Update>,
    events: &Receiver<Event>,
    updates: &Receiver<Update>,
    context_alert: &mut context::ContextAlert,
) -> Result<SubmissionResult> {
    // A `/memorize` plan is waiting for `y`; the input line answers it rather
    // than starting a turn.
    if let Some((plan, memory)) = state.pending_memorize.take() {
        return Ok(apply_memorize_confirmation(chat, &plan, &memory, &text));
    }
    if let Some((name, scope)) = state.pending_skill_remove.take() {
        return Ok(confirm_skill_remove(chat, &name, scope, &text));
    }
    if let Some((name, draft)) = state.pending_workflow_draft.take() {
        return Ok(confirm_workflow_draft(chat, &name, &draft, &text));
    }
    if let Some(name) = state.pending_workflow_remove.take() {
        return Ok(confirm_workflow_remove(chat, &name, &text));
    }
    if let Some(flow) = state.mcp_flow.take() {
        state.mcp_flow = advance_mcp_add_input(flow, &text, chat.app()).await;
        return Ok(SubmissionResult::Continue);
    }
    if let Some(flow) = state.provider_flow.take() {
        let previous_window = chat.row().context_window;
        state.provider_flow = chat.advance_provider_flow(flow, &text, client).await?;
        if chat.row().context_window != previous_window {
            *context_alert = context::ContextAlert::default();
        }
        return Ok(SubmissionResult::Continue);
    }

    if is_exit(&text) {
        return Ok(SubmissionResult::Quit);
    }
    if is_command(&text) {
        return run_command(
            chat,
            state,
            &text,
            client,
            cfg,
            updates_tx,
            events,
            updates,
            context_alert,
        )
        .await;
    }

    // A leading `@swarm-god` addresses the orchestrator persona itself: activate
    // it as this session's main agent so it has `subagent`, then send only the
    // goal as the turn. Generic `@agent` expansion would instead run it as a
    // child, where it has no `subagent` tool and ends up doing the exploration
    // itself.
    let text = if let Some(goal) = app::mentions::swarm_god_goal(&text) {
        if goal.is_empty() {
            chat.error("Usage: @swarm-god <goal>".to_string());
            return Ok(SubmissionResult::Continue);
        }
        if !run_agent_activation(chat, cfg, app::mentions::SWARM_GOD_AGENT, updates_tx).await {
            return Ok(SubmissionResult::Continue);
        }
        goal
    } else {
        text
    };

    // Text queued after this submission was collected (for example by a steer
    // whose turn had already ended) still belongs to this turn.
    let mut parts = vec![text];
    parts.append(&mut state.steer_queue);
    let prompt = parts.join("\n\n");
    run_turn(
        chat,
        state,
        Submission::Typed {
            text: &prompt,
            display: None,
        },
        client,
        updates_tx,
        events,
        updates,
        context_alert,
    )
    .await
}

/// A fresh turn, with the gauge refreshed and the thresholds checked afterwards.
async fn run_turn(
    chat: &mut ChatSession<'_>,
    state: &mut LoopState,
    submission: Submission<'_>,
    client: &Client,
    updates_tx: &Sender<Update>,
    events: &Receiver<Event>,
    updates: &Receiver<Update>,
    context_alert: &mut context::ContextAlert,
) -> Result<SubmissionResult> {
    // A fresh turn starts with a clear token: Esc only cancels the turn it is
    // pressed during.
    state.cancel.reset();
    let init = matches!(submission, Submission::Init);
    let quit = chat
        .run_turn(
            client,
            submission,
            &state.steering,
            &state.cancel,
            updates_tx,
            events,
            updates,
        )
        .await?;
    if matches!(quit, TurnOutcome::Quit) {
        return Ok(SubmissionResult::Quit);
    }
    if !init
        && chat
            .auto_compact_on_threshold(client, updates_tx, events, updates, context_alert)
            .await?
    {
        return Ok(SubmissionResult::Quit);
    }
    Ok(SubmissionResult::Continue)
}

/// Performs the work a slash command asked for.
#[allow(clippy::too_many_arguments)]
async fn run_command(
    chat: &mut ChatSession<'_>,
    state: &mut LoopState,
    input: &str,
    client: &Client,
    cfg: &AgentsConfig,
    updates_tx: &Sender<Update>,
    events: &Receiver<Event>,
    updates: &Receiver<Update>,
    context_alert: &mut context::ContextAlert,
) -> Result<SubmissionResult> {
    match chat.handle_command(input)? {
        CommandOutcome::None => Ok(SubmissionResult::Continue),
        CommandOutcome::Init => {
            run_turn(
                chat,
                state,
                Submission::Init,
                client,
                updates_tx,
                events,
                updates,
                context_alert,
            )
            .await
        }
        CommandOutcome::Compact => {
            let quit = chat
                .run_compact(client, updates_tx, events, updates)
                .await?;
            if quit {
                return Ok(SubmissionResult::Quit);
            }
            // A manual compaction never immediately triggers a second one.
            chat.refresh_context_usage(context_alert);
            // The transcript just gained a compacted span; show a boundary row so
            // the reader can expand it to see what was folded.
            chat.push_compacted_boundary();
            Ok(SubmissionResult::Continue)
        }
        CommandOutcome::Memorize(task) => {
            // Two stages, because the TUI cannot block on stdin for a
            // confirmation: the plan is shown now and the `y` is taken from the
            // input line by the `pending_memorize` branch.
            let mut observer = TuiObserver::new(updates_tx.clone());
            let (row, key, history, store) = chat.model_views();
            match plan_memorize(client, row, key, store, history, &task, &mut observer).await {
                Ok((plan, orientation)) => {
                    let memory = store::MemoryStore::new(chat::launch_dir());
                    let lines = app::memorize::plan_lines(&plan, &orientation);
                    for line in lines {
                        chat.info(line);
                    }
                    let nothing_to_do = plan
                        .verdicts
                        .iter()
                        .all(|verdict| matches!(verdict, app::memorize::Verdict::Keep { .. }));
                    chat.info(if nothing_to_do {
                        "Nothing to change; memory was left as it is."
                    } else {
                        "Type 'y' to apply this plan, anything else to cancel."
                    });
                    if !nothing_to_do {
                        state.pending_memorize = Some((plan, memory));
                    }
                }
                Err(error) => chat.error(format!("Memorizing failed: {:#}", error)),
            }
            Ok(SubmissionResult::Continue)
        }
        CommandOutcome::Memory(action) => {
            run_memory_command(chat, action);
            Ok(SubmissionResult::Continue)
        }
        CommandOutcome::Dream => Ok(run_dream_command(chat, client, updates_tx).await),
        CommandOutcome::Clear => {
            run_clear_command(
                chat,
                state,
                client,
                updates_tx,
                events,
                updates,
                context_alert,
            )
            .await
        }
        CommandOutcome::New => {
            chat.start_new()?;
            state.steer_queue.clear();
            let _ = state.steering.drain();
            chat.refresh_context_usage(context_alert);
            chat.info(format!(
                "Started new session {}.",
                crate::short_session_id(&chat.row().id)
            ));
            Ok(SubmissionResult::Continue)
        }
        CommandOutcome::AgentActivated(name) => {
            let _ = run_agent_activation(chat, cfg, &name, updates_tx).await;
            Ok(SubmissionResult::Continue)
        }
        CommandOutcome::Doctor => {
            // A dead provider is the one slow check (bounded inside
            // `fetch_models_timeout`), so say the UI is working and repaint before
            // blocking the event loop on the network.
            chat.app().apply(Update::Busy(true));
            chat.repaint()?;
            let (row, key, store) = chat.row_key_store();
            let checks = app::doctor::run(client, store, row, key).await;
            chat.app().apply(Update::Busy(false));
            // One replacing block: a second `/doctor` should replace the previous
            // report instead of stacking another five rows.
            chat.app().apply(Update::InfoBlock(
                app::doctor::report_lines(&checks).join("\n"),
            ));
            Ok(SubmissionResult::Continue)
        }
        CommandOutcome::Embed(action) => {
            // Embedding is a network call per batch, so the UI has to say it is
            // working before the event loop blocks — the same shape `/doctor` uses.
            chat.app().apply(Update::Busy(true));
            chat.repaint()?;
            let (row, key, store) = chat.row_key_store();
            let lines = repl::run_embed(client, store, action).await;
            let _ = row;
            let _ = key;
            chat.app().apply(Update::Busy(false));
            // One replacing block: a second `/embed` should replace the report
            // instead of stacking another one under it.
            chat.app().apply(Update::InfoBlock(lines.join("\n")));
            Ok(SubmissionResult::Continue)
        }
        CommandOutcome::Export(request) => {
            let dir = PathBuf::from(chat::launch_dir());
            match app::transcript::export(
                chat.row(),
                chat.history(),
                request.format,
                request.path.as_deref(),
                &dir,
            ) {
                Ok(outcome) => chat.info(format!(
                    "Exported {} message(s) as {} to {} ({} chars).",
                    outcome.messages,
                    outcome.format.label(),
                    outcome.path.display(),
                    outcome.chars
                )),
                Err(error) => chat.error(format!("Could not export the transcript: {:#}", error)),
            }
            Ok(SubmissionResult::Continue)
        }
        CommandOutcome::Import(path) => {
            run_import(
                chat,
                &path,
                client,
                updates_tx,
                events,
                updates,
                context_alert,
            )
            .await
        }
        CommandOutcome::Review(path) => {
            let quit = chat
                .run_review(client, path.as_deref(), updates_tx, events, updates)
                .await?;
            Ok(if quit {
                SubmissionResult::Quit
            } else {
                SubmissionResult::Continue
            })
        }
        CommandOutcome::Loop(request) => {
            state.cancel.reset();
            let quit = chat
                .run_loop(
                    client,
                    request,
                    &state.steering,
                    &state.cancel,
                    updates_tx,
                    events,
                    updates,
                )
                .await?;
            if matches!(quit, TurnOutcome::Quit) {
                return Ok(SubmissionResult::Quit);
            }
            if chat
                .auto_compact_on_threshold(client, updates_tx, events, updates, context_alert)
                .await?
            {
                return Ok(SubmissionResult::Quit);
            }
            Ok(SubmissionResult::Continue)
        }
        CommandOutcome::WorkflowDraft { name, draft } => {
            chat.info(format!(
                "Workflow '{}' draft: {} included step(s), {} excluded. Type 'y' to save, anything else to cancel.",
                name,
                draft.included.len(),
                draft.excluded.len()
            ));
            state.pending_workflow_draft = Some((name, draft));
            Ok(SubmissionResult::Continue)
        }
        CommandOutcome::WorkflowEdit(workflow) => {
            state.pending_workflow_edit = Some(workflow);
            Ok(SubmissionResult::Continue)
        }
        CommandOutcome::WorkflowRemove(name) => {
            chat.info(format!(
                "Remove workflow '{}'? Type 'y' to confirm, anything else to cancel.",
                name
            ));
            state.pending_workflow_remove = Some(name);
            Ok(SubmissionResult::Continue)
        }
        CommandOutcome::WorkflowInvoke(invocation) => {
            run_workflow_invocation(
                chat,
                state,
                invocation,
                client,
                updates_tx,
                events,
                updates,
                context_alert,
            )
            .await
        }
        CommandOutcome::SkillAdd(name) => {
            state.pending_skill_add = Some(name);
            chat.app().open_skill_scopes();
            Ok(SubmissionResult::Continue)
        }
        CommandOutcome::SkillRemove(name, scope) => {
            state.pending_skill_remove = Some((name, scope));
            Ok(SubmissionResult::Continue)
        }
        CommandOutcome::SkillEdit(name, scope) => {
            state.pending_skill_edit = Some((name, scope));
            Ok(SubmissionResult::Continue)
        }
        CommandOutcome::SkillInvoke(invocation) => {
            run_skill_invocation(
                chat,
                state,
                invocation,
                client,
                updates_tx,
                events,
                updates,
                context_alert,
            )
            .await
        }
        CommandOutcome::Provider => {
            state.provider_flow = start_provider_flow(chat.app())?;
            Ok(SubmissionResult::Continue)
        }
        CommandOutcome::Models => {
            state.models_list = chat.show_models(client).await;
            Ok(SubmissionResult::Continue)
        }
        CommandOutcome::Mcp(action) => Ok(run_mcp_command(chat, state, action).await),
        CommandOutcome::Schedule(action) => {
            run_schedule_command(chat, client, &action).await;
            Ok(SubmissionResult::Continue)
        }
        CommandOutcome::Admin(action) => {
            run_admin_command(chat, &action);
            Ok(SubmissionResult::Continue)
        }
        CommandOutcome::Cost(action) => {
            let home = std::env::var_os("HOME").map(PathBuf::from);
            let id = chat.row().id.clone();
            match app::cost_report::report(
                chat.store(),
                &action,
                Some(&id),
                &chat::launch_dir(),
                home.as_deref(),
            ) {
                Ok(lines) => push_schedule_report(chat.app(), &lines),
                Err(error) => chat.error(format!("Could not report cost: {:#}", error)),
            }
            Ok(SubmissionResult::Continue)
        }
        CommandOutcome::Decide(n) => {
            run_decide(chat, n);
            Ok(SubmissionResult::Continue)
        }
    }
}
/// Applies a `/memorize` confirmation typed as `y`.
fn apply_memorize_confirmation(
    chat: &mut ChatSession<'_>,
    plan: &app::memorize::Plan,
    memory: &store::MemoryStore,
    text: &str,
) -> SubmissionResult {
    if text.trim().eq_ignore_ascii_case("y") {
        match apply_memorize(chat.store(), memory, plan) {
            Ok(applied) => {
                for line in app::memorize::report_lines(&applied) {
                    chat.info(line);
                }
            }
            Err(error) => chat.error(format!("Could not apply the memory plan: {:#}", error)),
        }
    } else {
        chat.info("Memory plan discarded; nothing was changed.");
    }
    SubmissionResult::Continue
}

fn confirm_skill_remove(
    chat: &mut ChatSession<'_>,
    name: &str,
    scope: commands::SkillScope,
    text: &str,
) -> SubmissionResult {
    if text.trim().eq_ignore_ascii_case("y") {
        let store = if scope == commands::SkillScope::Project {
            commands::SkillStore::for_project(
                std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
            )
        } else {
            match commands::SkillStore::default() {
                Ok(store) => store,
                Err(error) => {
                    chat.error(format!("Could not open skill store: {error:#}"));
                    return SubmissionResult::Continue;
                }
            }
        };
        match store.remove(name) {
            Ok(true) => chat.info(format!("Skill '{}' removed.", name)),
            Ok(false) => chat.warning(format!("Skill '{}' not found.", name)),
            Err(error) => chat.error(format!("Could not remove skill '{}': {:#}", name, error)),
        }
    } else {
        chat.info(format!("Skill '{}' kept.", name));
    }
    SubmissionResult::Continue
}

/// `/workflow add` confirmation: saves the draft through `store.save`, which
/// rejects an empty step list and duplicate names.
fn confirm_workflow_draft(
    chat: &mut ChatSession<'_>,
    name: &str,
    draft: &commands::WorkflowDraft,
    text: &str,
) -> SubmissionResult {
    if text.trim().eq_ignore_ascii_case("y") {
        let store = match commands::WorkflowStore::default() {
            Ok(store) => store,
            Err(error) => {
                chat.error(format!("Could not open workflow store: {error:#}"));
                return SubmissionResult::Continue;
            }
        };
        if draft.included.is_empty() {
            chat.error(format!("Workflow '{name}' has no steps; nothing saved."));
        } else {
            let workflow = commands::Workflow::new(name, "", draft.included.clone());
            match store.save(&workflow) {
                Ok(()) => chat.info(format!("Saved workflow '{name}'.")),
                Err(error) => chat.error(format!("Could not save workflow '{name}': {error:#}")),
            }
        }
    } else {
        chat.info(format!("Workflow '{name}' not saved."));
    }
    SubmissionResult::Continue
}

/// `/workflow remove` confirmation.
fn confirm_workflow_remove(chat: &mut ChatSession<'_>, name: &str, text: &str) -> SubmissionResult {
    if text.trim().eq_ignore_ascii_case("y") {
        let store = match commands::WorkflowStore::default() {
            Ok(store) => store,
            Err(error) => {
                chat.error(format!("Could not open workflow store: {error:#}"));
                return SubmissionResult::Continue;
            }
        };
        match store.remove(name) {
            Ok(true) => chat.info(format!("Removed workflow '{name}'.")),
            Ok(false) => chat.warning(format!("Workflow '{name}' not found.")),
            Err(error) => chat.error(format!("Could not remove workflow '{name}': {error:#}")),
        }
    } else {
        chat.info(format!("Workflow '{name}' kept."));
    }
    SubmissionResult::Continue
}

/// `/memory` list / path / edit / edit-file / remove.
fn run_memory_command(chat: &mut ChatSession<'_>, action: commands::MemoryAction) {
    let memory = store::MemoryStore::new(chat::launch_dir());
    match action {
        commands::MemoryAction::List => match memory_report(&memory) {
            Ok(lines) => {
                for line in lines {
                    chat.info(line);
                }
            }
            Err(error) => chat.error(format!("Could not read memory: {:#}", error)),
        },
        commands::MemoryAction::Path => {
            for scope in ["system", "project", "global"] {
                match store::memory_dir(scope, &chat::launch_dir()) {
                    Ok(dir) => chat.info(format!("{} memory: {}", scope, dir.display())),
                    Err(error) => chat.error(format!("{} memory: {:#}", scope, error)),
                }
            }
        }
        commands::MemoryAction::Edit(id, body) => {
            match edit_memory_by_prefix(&memory, &id, &body) {
                Ok(edited) => chat.info(format!(
                    "Edited memory {}. It applies on the next history build.",
                    short_id(&edited)
                )),
                Err(error) => chat.error(format!("Could not edit memory: {:#}", error)),
            }
        }
        commands::MemoryAction::EditFile(id) => {
            // The TUI has no editor integration, so it names the file path the
            // same way the REPL does.
            match memory.find(&id) {
                Ok(Some(memory)) => chat.info(format!(
                    "Edit {} in your editor, then it applies on the next turn.\n  {}",
                    short_id(&memory.id),
                    memory.path
                )),
                Ok(None) => chat.error(format!(
                    "no memory matches '{}'; run /memory to see the ids",
                    id
                )),
                Err(error) => chat.error(format!("Could not resolve memory: {:#}", error)),
            }
        }
        commands::MemoryAction::Remove(id) => match remove_memory_by_prefix(&memory, &id) {
            Ok(removed) => chat.info(format!(
                "Removed memory {}. It will not be injected into the next session.",
                short_id(&removed)
            )),
            Err(error) => chat.error(format!("Could not remove memory: {:#}", error)),
        },
    }
    let _ = chat.store();
}

/// `/dream`: curate notes into memory, reporting through the chat observer so the
/// progress lands in the transcript instead of stdout.
async fn run_dream_command(
    chat: &mut ChatSession<'_>,
    client: &Client,
    updates_tx: &Sender<Update>,
) -> SubmissionResult {
    let mut observer = TuiObserver {
        tx: updates_tx.clone(),
        current_child: None,
    };
    let mut usage = None;
    let (row, key, launch_dir) = (
        chat.row().clone(),
        chat.key().to_string(),
        chat::launch_dir(),
    );
    let dreamed = crate::dream::run_dream(
        client,
        &row,
        &key,
        chat.store(),
        &launch_dir,
        0,
        &mut observer,
        &mut usage,
    )
    .await;
    repl::record_usage(
        chat.store(),
        &row,
        store::RequestKind::Dream,
        usage,
        &mut observer,
    );
    match dreamed {
        Ok(report) => {
            for line in crate::dream::report_lines(&report) {
                chat.info(line);
            }
        }
        Err(error) => chat.error(format!("Dreaming failed: {:#}", error)),
    }
    SubmissionResult::Continue
}

/// `/clear`: the model writes `HANDOFF.md` in an ordinary turn, then the session
/// resets — but only once the file has been read back and checked.
///
/// Verification, not trust: "the model said it wrote the file" is not evidence,
/// and resetting on an unusable handoff would destroy the session it describes.
#[allow(clippy::too_many_arguments)]
async fn run_clear_command(
    chat: &mut ChatSession<'_>,
    state: &mut LoopState,
    client: &Client,
    updates_tx: &Sender<Update>,
    events: &Receiver<Event>,
    updates: &Receiver<Update>,
    context_alert: &mut context::ContextAlert,
) -> Result<SubmissionResult> {
    let launch_dir = chat::launch_dir();
    let (existing, seeded) = match app::handoff::clear_prepare(&launch_dir) {
        Ok(parts) => parts,
        Err(error) => {
            chat.error(format!("Could not prepare HANDOFF.md: {:#}", error));
            return Ok(SubmissionResult::Continue);
        }
    };
    if seeded {
        chat.info(
            "Seeded HANDOFF.md with the section template; the model will fill it in with edits you approve.",
        );
    }

    let prompt = app::handoff::clear_prompt(&existing, seeded);
    state.cancel.reset();
    let quit = chat
        .run_turn(
            client,
            Submission::Composed {
                prompt: &prompt,
                display: "/clear — writing HANDOFF.md",
                images: &[],
            },
            &state.steering,
            &state.cancel,
            updates_tx,
            events,
            updates,
        )
        .await?;
    if matches!(quit, TurnOutcome::Quit) {
        return Ok(SubmissionResult::Quit);
    }

    match app::handoff::clear_finish(&launch_dir, &app::handoff::fact_sections(chat.history())) {
        Ok(outcome) => {
            chat.info(format!(
                "Handoff written to {} ({} chars{}).",
                outcome.path,
                outcome.chars,
                if outcome.facts_appended {
                    ", with the files and commands appended"
                } else {
                    ""
                }
            ));
            reset_after_clear(chat)?;
            chat.push_compacted_boundary();
            *context_alert = context::ContextAlert::default();
            chat.refresh_context_usage(context_alert);
        }
        Err(error) => {
            // A failed `/clear` must not leave the seeded skeleton behind: the next
            // session would inject a page of empty headings, which is the one thing
            // the file exists to prevent.
            match app::handoff::discard_unwritten(&launch_dir) {
                Ok(true) => chat.info(
                    "Removed the unwritten HANDOFF.md so it is not injected into the next session.",
                ),
                Ok(false) => {}
                Err(error) => chat.warning(format!("Could not remove HANDOFF.md: {:#}", error)),
            }
            chat.error(format!(
                "The handoff is not usable yet, so this session was kept: {:#}",
                error
            ))
        }
    }
    Ok(SubmissionResult::Continue)
}

/// Applies an activated agent to the current session and reseeds the screen.
///
/// Returns whether the agent was applied, so an entry point such as `@swarm-god`
/// can stop locally instead of running the goal under the previous prompt.
async fn run_agent_activation(
    chat: &mut ChatSession<'_>,
    cfg: &AgentsConfig,
    name: &str,
    updates_tx: &Sender<Update>,
) -> bool {
    let previous = chat.row().id.clone();
    let mut observer = TuiObserver::new(updates_tx.clone());
    // Destructured for one call: `activate_agent` needs six mutable pieces at
    // once, and holding them past the call would block every later step.
    let activated = {
        let ChatSession {
            session,
            api_key,
            options,
            history,
            next_seq,
            store,
            ..
        } = chat;
        activate_agent(
            name,
            session,
            history,
            next_seq,
            api_key,
            options,
            cfg,
            store,
            &mut observer,
        )
    };
    match activated {
        Ok(true) => {
            chat.reload_options();
            chat.reseed_screen();
            // Activating an agent either starts a fresh session or keeps this one,
            // whose history may still carry a compaction summary: the new
            // transcript has to show its span again.
            chat.push_compacted_boundary();
            // An agent with a different provider/model starts a new session, which
            // also gets its own TODO owner.
            if chat.row().id != previous {
                chat.reset_session_scoped_state();
            }
            // A new session may have a different window; reseed without warning.
            chat.update_context_gauge();
            true
        }
        Ok(false) => false,
        Err(error) => {
            chat.error(format!("Could not activate agent '{}': {:#}", name, error));
            false
        }
    }
}

/// `/import`: write the transcript into a new session, then adopt it through the
/// same path the picker uses, so an import is indistinguishable from opening a
/// stored session.
#[allow(clippy::too_many_arguments)]
async fn run_import(
    chat: &mut ChatSession<'_>,
    path: &std::path::Path,
    client: &Client,
    updates_tx: &Sender<Update>,
    events: &Receiver<Event>,
    updates: &Receiver<Update>,
    context_alert: &mut context::ContextAlert,
) -> Result<SubmissionResult> {
    let options_json = chat.options().to_json();
    let imported = {
        let (session, store) = chat.row_and_store();
        app::transcript::import(store, session, &options_json, path)
    };
    match imported {
        Ok(outcome) => {
            for warning in &outcome.warnings {
                chat.app().apply(Update::Warning(warning.clone()));
            }
            match chat.switch(&outcome.session.id) {
                Ok(()) => {
                    *context_alert = context::ContextAlert::default();
                    chat.info(format!(
                        "Imported {} message(s) into session {}.",
                        outcome.messages,
                        crate::short_session_id(&chat.row().id)
                    ));
                    if chat
                        .auto_compact_on_threshold(
                            client,
                            updates_tx,
                            events,
                            updates,
                            context_alert,
                        )
                        .await?
                    {
                        return Ok(SubmissionResult::Quit);
                    }
                }
                Err(error) => chat.error(format!(
                    "Imported the transcript but could not open the new session: {:#}",
                    error
                )),
            }
        }
        Err(error) => chat.error(format!("Could not import {}: {:#}", path.display(), error)),
    }
    Ok(SubmissionResult::Continue)
}

/// A skill invocation is an ordinary turn with a composed prompt, so it goes
/// through the same live loop as a typed message.
///
/// `expand_and_activate` rather than the plain expander: a skill task may name
/// `@mcp:<name>`, and that has to reach the session's rules before the turn
/// starts or the server's tools would ask one call at a time. The skill file
/// itself is never re-expanded, so a sample containing `@media` is not a mention.
#[allow(clippy::too_many_arguments)]
async fn run_skill_invocation(
    chat: &mut ChatSession<'_>,
    state: &mut LoopState,
    invocation: commands::SkillInvocation,
    client: &Client,
    updates_tx: &Sender<Update>,
    events: &Receiver<Event>,
    updates: &Receiver<Update>,
    context_alert: &mut context::ContextAlert,
) -> Result<SubmissionResult> {
    let cwd = std::env::current_dir().unwrap_or_default();
    let expanded = {
        let (session, store) = chat.row_and_store();
        crate::mentions::expand_and_activate(&invocation.task, &cwd, session, store).await
    };
    for warning in &expanded.warnings {
        chat.app().apply(Update::Warning(warning.clone()));
    }
    // A skill task may name `@image.png`; the same reader the typed path uses, so
    // the composed prompt does not keep an `[image attached: …]` line with no
    // picture behind it.
    let (images, image_warnings) = repl::read_pending_images(&expanded.images);
    for warning in image_warnings {
        chat.app().apply(Update::Warning(warning));
    }
    let invocation = invocation.with_task(expanded.text);
    chat.info(format!(
        "Running skill '{}' from {}.",
        invocation.name,
        invocation.path.display()
    ));
    let prompt = invocation.prompt();
    let display = invocation.display().to_string();
    state.cancel.reset();
    let quit = chat
        .run_turn(
            client,
            Submission::Composed {
                prompt: &prompt,
                display: &display,
                images: &images,
            },
            &state.steering,
            &state.cancel,
            updates_tx,
            events,
            updates,
        )
        .await?;
    if matches!(quit, TurnOutcome::Quit) {
        return Ok(SubmissionResult::Quit);
    }
    if chat
        .auto_compact_on_threshold(client, updates_tx, events, updates, context_alert)
        .await?
    {
        return Ok(SubmissionResult::Quit);
    }
    Ok(SubmissionResult::Continue)
}

/// `/workflow invoke`: attach the recipe as reviewed context and run one
/// ordinary turn. The task is `@`-expanded; the recipe steps are not.
#[allow(clippy::too_many_arguments)]
async fn run_workflow_invocation(
    chat: &mut ChatSession<'_>,
    state: &mut LoopState,
    invocation: commands::WorkflowInvocation,
    client: &Client,
    updates_tx: &Sender<Update>,
    events: &Receiver<Event>,
    updates: &Receiver<Update>,
    context_alert: &mut context::ContextAlert,
) -> Result<SubmissionResult> {
    let cwd = std::env::current_dir().unwrap_or_default();
    let expanded = {
        let (session, store) = chat.row_and_store();
        crate::mentions::expand_and_activate(&invocation.task, &cwd, session, store).await
    };
    for warning in &expanded.warnings {
        chat.app().apply(Update::Warning(warning.clone()));
    }
    let (images, image_warnings) = repl::read_pending_images(&expanded.images);
    for warning in image_warnings {
        chat.app().apply(Update::Warning(warning));
    }
    let invocation = invocation.with_task(expanded.text);
    chat.info(format!(
        "Running workflow recipe '{}' with {} step(s). This is a recipe, not deterministic replay: each command runs through the ordinary turn, subject to this session's policy, approvals, and sandboxing.",
        invocation.workflow.name,
        invocation.workflow.steps.len(),
    ));
    let prompt = invocation.prompt();
    let display = invocation.display().to_string();
    state.cancel.reset();
    let quit = chat
        .run_turn(
            client,
            Submission::Composed {
                prompt: &prompt,
                display: &display,
                images: &images,
            },
            &state.steering,
            &state.cancel,
            updates_tx,
            events,
            updates,
        )
        .await?;
    if matches!(quit, TurnOutcome::Quit) {
        return Ok(SubmissionResult::Quit);
    }
    if chat
        .auto_compact_on_threshold(client, updates_tx, events, updates, context_alert)
        .await?
    {
        return Ok(SubmissionResult::Quit);
    }
    Ok(SubmissionResult::Continue)
}

/// `/mcp`: read-only commands run inline and report as one replacing block; `add`
/// needs interactive env prompts, so it walks the flow through the chat input.
async fn run_mcp_command(
    chat: &mut ChatSession<'_>,
    state: &mut LoopState,
    action: commands::McpAction,
) -> SubmissionResult {
    use commands::McpAction;
    match action {
        McpAction::Search(_) | McpAction::Inspect(_) | McpAction::List => {
            // The app loop is already async, so awaiting is the only correct
            // option: a nested runtime's `block_on` panics ("Cannot start a
            // runtime from within a runtime") and left `/mcp` doing nothing.
            let result = match action {
                McpAction::Search(term) => mcp_search(&term).await,
                McpAction::Inspect(name) => mcp_inspect(&name).await,
                McpAction::List => mcp_list(),
                _ => unreachable!(),
            };
            // One block that supersedes the previous one: running `/mcp search foo`
            // a few times used to stack an equally tall report each time and push
            // the conversation off screen.
            match result {
                Ok(text) => chat
                    .app()
                    .apply(Update::InfoBlock(text.trim_end().to_string())),
                Err(error) => chat.error(format!("mcp error: {error}")),
            }
        }
        McpAction::Add { name, global } => {
            let scope = if global {
                app::mcp_cmd::Scope::Global
            } else {
                app::mcp_cmd::Scope::Project
            };
            state.mcp_flow = start_mcp_add(&name, scope, chat.app()).await;
        }
        McpAction::Remove(name) => match mcp_remove(&name) {
            Ok(text) => chat.info(text),
            Err(error) => chat.error(format!("mcp error: {error}")),
        },
        McpAction::Unknown(message) => chat.info(message),
    }
    SubmissionResult::Continue
}

/// `/admin [status|history]`: the settings in effect and the audit trail.
///
/// Rendered as one replacing block like `/schedule` and `/cost`, because a
/// repeated report used to stack and bury the conversation.
fn run_admin_command(chat: &mut super::ChatSession<'_>, action: &commands::AdminAction) {
    if let commands::AdminAction::Unknown(message) = action {
        chat.error(message.clone());
        return;
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let loaded = app::admin::load(home.as_deref());
    let report = match action {
        commands::AdminAction::History => app::admin::Report::History,
        _ => app::admin::Report::Status,
    };
    let id = chat.row().id.clone();
    match app::admin::report(
        chat.store(),
        &loaded.settings,
        &loaded.path,
        Some(&id),
        &report,
    ) {
        Ok(mut lines) => {
            lines.extend(loaded.warnings.iter().map(|warning| format!("! {warning}")));
            push_schedule_report(chat.app(), &lines);
        }
        Err(error) => chat.error(format!("Could not report administration: {:#}", error)),
    }
}

/// `/schedule`: `run` is the only verb that needs the model, and it goes through
/// the same function `--run-schedules` and the REPL use.
///
/// Reports go through `InfoBlock`, which *replaces* the previous block, so a
/// repeated `/schedule list` does not stack an equally tall report. A
/// confirmation goes through `Info`, which appends: replacing it would wipe the
/// listing the user is comparing against.
async fn run_schedule_command(
    chat: &mut ChatSession<'_>,
    client: &Client,
    action: &commands::ScheduleAction,
) {
    match repl::schedule::handle(chat.store(), action, &chat::launch_dir()) {
        Ok(repl::schedule::Action::Lines(lines)) => push_schedule_report(chat.app(), &lines),
        Ok(repl::schedule::Action::Run(name)) => {
            // A job can take minutes and this arm owns `chat.store()` for as long as it
            // awaits, so the event loop cannot run. Say so before blocking: the
            // status line's busy marker is the only feedback available.
            chat.info(format!("Running '{}' (this waits for the model)…", name));
            chat.app().apply(Update::Busy(true));
            let _ = chat.repaint();
            let key = chat.key().to_string();
            let result = repl::schedule::run_named(client, chat.store(), &name, &key).await;
            chat.app().apply(Update::Busy(false));
            match result {
                Ok(lines) => push_schedule_report(chat.app(), &lines),
                Err(error) => chat.error(format!("Running '{}' failed: {:#}", name, error)),
            }
        }
        Err(error) => chat.error(format!("{:#}", error)),
    }
}

/// `/decide <n>`: answer the pending decision through the same path the panel
/// uses. A bare `/decide` shows the pending question in the transcript.
fn run_decide(chat: &mut ChatSession<'_>, n: usize) {
    let api = decision::decision_api();
    match (api.newest_pending(), n) {
        (Ok(Some(pending)), 0) => {
            // One line per option: joined on a single line, a long question
            // wrapped the labels out of sight and the numbers a user must type
            // were unreadable.
            let mut lines = format!("Pending: {}", pending.question);
            if !pending.context.is_empty() {
                lines.push_str(&format!("\n  {}", pending.context));
            }
            for label in decision::DecisionApi::option_labels(&pending) {
                lines.push_str(&format!("\n  {label}"));
            }
            lines.push_str("\nAnswer it with /decide <n>.");
            chat.info(lines);
        }
        (Ok(None), _) => chat.info("No pending decision."),
        (Ok(Some(pending)), n) => match api.answer_by_number(n) {
            Ok(decision) => chat.info(format!(
                "Decided: {}",
                decision
                    .answer
                    .and_then(|i| decision.options.get(i))
                    .cloned()
                    .unwrap_or_default()
            )),
            Err(error) => chat.error(format!(
                "Could not decide {}: {error:#}",
                pending.id.short()
            )),
        },
        (Err(error), _) => chat.error(format!("Could not read decisions: {error:#}")),
    }
}
