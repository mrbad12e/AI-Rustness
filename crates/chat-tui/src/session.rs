//! The conversation a running front end owns.
//!
//! Every arm of the command dispatch and most turn calls needed the same nine
//! things handed around together: the session row, its API key, the store, the
//! session options, the live history, the next sequence number, the screen and
//! the terminal. This type owns that set so a caller passes one `&mut ChatSession`
//! instead of nine parameters, and it owns the transitions between sessions
//! (switch, new, rewind, `/clear`, provider switch) so the reset they all share
//! happens once.

use anyhow::Result;
use chat::{
    CancelToken, ChatMessage, SessionOptions, Steering, history_from_session, initial_history,
    system_prompt,
};
use reqwest::Client;
use std::sync::mpsc::{Receiver, Sender};
use store::{LoadedSession, Session, Store};
use tui::{App, CommandEntry, Event, SessionChoice, Terminal, Todos, Update};

use crate::provider::show_models_picker;
use crate::turn::{
    Submission, TurnOutcome, run_ui_compact, run_ui_loop, run_ui_review, run_ui_turn,
};

/// The conversation a front end owns: the row it is talking to, everything that
/// changes with it, and the screen that shows it.
///
/// Fields are reachable from the sibling modules (`slash`, `clear`, `provider`,
/// `observer`) so a command arm can read the row it acts on without a getter
/// every time; the accessors below are for callers outside the crate.
pub(super) struct ChatSession<'a> {
    pub(super) store: &'a mut Store,
    pub(super) session: Session,
    pub(super) api_key: String,
    pub(super) options: SessionOptions,
    pub(super) history: Vec<ChatMessage>,
    pub(super) next_seq: i64,
    pub(super) app: App,
    pub(super) terminal: Terminal,
}

impl<'a> ChatSession<'a> {
    pub(super) fn new(
        store: &'a mut Store,
        session: Session,
        api_key: String,
        options: SessionOptions,
        history: Vec<ChatMessage>,
        next_seq: i64,
        app: App,
        terminal: Terminal,
    ) -> Self {
        Self {
            store,
            session,
            api_key,
            options,
            history,
            next_seq,
            app,
            terminal,
        }
    }
}

impl ChatSession<'_> {
    // ── Borrowed views ──────────────────────────────────────────────────────
    //
    // These return the pieces a caller needs *without* `&mut self`, so a call
    // site never has to hold a second borrow next to a method that mutates.

    pub(super) fn row(&self) -> &Session {
        &self.session
    }

    pub(super) fn options(&self) -> &SessionOptions {
        &self.options
    }

    pub(super) fn history(&self) -> &[ChatMessage] {
        &self.history
    }

    pub(super) fn key(&self) -> &str {
        &self.api_key
    }

    /// The row, the key and the options together — the trio every chat and model
    /// request takes.
    /// The row, key, options and history together, for a turn call that also
    /// mutates the history.
    pub(super) fn store(&mut self) -> &mut Store {
        self.store
    }

    pub(super) fn app(&mut self) -> &mut App {
        &mut self.app
    }

    pub(super) fn terminal(&mut self) -> &mut Terminal {
        &mut self.terminal
    }

    /// Appends `content` as a user message and advances `next_seq`.
    pub(super) fn remember_active(&self) {
        crate::remember_active(
            &self.session.provider,
            &self.session.base_url,
            &self.session.model,
        );
    }

    pub(super) fn info(&mut self, text: impl Into<String>) {
        self.app.apply(Update::Info(text.into()));
    }

    pub(super) fn error(&mut self, text: impl Into<String>) {
        self.app.apply(Update::Error(text.into()));
    }

    pub(super) fn warning(&mut self, text: impl Into<String>) {
        self.app.apply(Update::Warning(text.into()));
    }

    // ── Transitions ─────────────────────────────────────────────────────────

    /// Open a stored session: reload its rows, rebuild the history from them,
    /// and reset everything scoped to the session that is being left.
    pub(super) fn switch(&mut self, target: &str) -> Result<()> {
        let config = crate::config::load_config().map_err(|error| anyhow::anyhow!("{}", error))?;
        let LoadedSession {
            session: loaded,
            messages,
        } = self.store.load_session(target)?;
        let provider = config.get(&loaded.provider).ok_or_else(|| {
            anyhow::anyhow!(
                "provider '{}' is not in ~/.agents/config.json",
                loaded.provider
            )
        })?;

        // Memory is re-read for the session being loaded: a switch re-applies the
        // process's current memory instead of dropping the generated block.
        let (launch_dir, memory, handoff) = crate::prompt_parts(self.store);
        let parts = chat::PromptParts {
            launch_dir: &launch_dir,
            memory: &memory,
            handoff: &handoff,
        };
        let (loaded_history, loaded_seq) = history_from_session(&loaded, &messages, &parts)?;

        self.api_key = provider.key.clone();
        self.options =
            SessionOptions::from_json(&loaded.options_json).with_retry_overrides_from_env();
        self.history = loaded_history;
        self.next_seq = loaded_seq;
        self.session = loaded;
        self.remember_active();
        self.adopt_screen();

        self.info(format!(
            "Switched to session {} ({} messages).",
            crate::short_session_id(&self.session.id),
            self.user_message_count()
        ));

        if let Ok(cwd) = std::env::current_dir() {
            let cwd = cwd.canonicalize().unwrap_or(cwd);
            if cwd.to_string_lossy() != self.session.cwd {
                self.warning(format!(
                    "Session was created in {}; relative tool paths may not match.",
                    self.session.cwd
                ));
            }
        }
        Ok(())
    }

    /// Start a fresh session on the current provider and model, and adopt it.
    ///
    /// The generated prompt parts are rebuilt afterwards, which is what carries a
    /// `/clear` handoff into the new session and simply re-reads what the last
    /// session left behind everywhere else.
    pub(super) fn start_new(&mut self) -> Result<()> {
        self.create_session()?;
        self.reload_options();
        // adopt_screen seeds the transcript from history, not from the session row.
        self.rebuild_history();
        self.adopt_screen();
        Ok(())
    }

    /// Change the request target without resetting the transcript or session state.
    pub(super) fn adopt_provider_model(
        &mut self,
        provider: &str,
        base_url: &str,
        dialect: chat::Dialect,
        model: &str,
        context_window: Option<usize>,
        api_key: String,
    ) -> Result<()> {
        self.store.switch_model(
            &mut self.session,
            provider,
            base_url,
            model,
            dialect.as_str(),
            context_window,
        )?;
        self.api_key = api_key;
        self.remember_active();
        self.app.set_title(crate::effort_ui::effort_session_title(
            &self.session,
            &self.options,
        ));
        self.sync_effort_status();
        self.update_context_gauge();
        Ok(())
    }

    /// Switches this session's model while staying on its provider.
    pub(super) fn switch_model(
        &mut self,
        model: &str,
        context_window: Option<usize>,
    ) -> Result<()> {
        let (provider, base_url, api_key) = (
            self.session.provider.clone(),
            self.session.base_url.clone(),
            self.api_key.clone(),
        );
        // A model switch stays on the same endpoint, so its protocol is unchanged.
        let dialect = chat::Dialect::parse(&self.session.dialect);
        self.adopt_provider_model(
            &provider,
            &base_url,
            dialect,
            model,
            context_window,
            api_key,
        )
    }

    /// Truncate the stored transcript and reload the history from it, so the
    /// compaction state and `next_seq` stay consistent.
    pub(super) fn rewind(&mut self, seq: i64) -> Result<()> {
        self.store.rewind_session(&self.session.id, seq)?;
        self.reload_from_store()
    }

    /// Reload the session row, history and sequence from the database.
    pub(super) fn reload_from_store(&mut self) -> Result<()> {
        let loaded = self.store.load_session(&self.session.id)?;
        let (launch_dir, memory, handoff) = crate::prompt_parts(self.store);
        let parts = chat::PromptParts {
            launch_dir: &launch_dir,
            memory: &memory,
            handoff: &handoff,
        };
        let (reloaded, seq_after) =
            history_from_session(&loaded.session, &loaded.messages, &parts)?;
        self.session = loaded.session;
        self.history = reloaded;
        self.next_seq = seq_after;
        Ok(())
    }

    /// Re-read the session's options, re-applying the retry overrides from the
    /// environment, and mirror the two flags the screen shows.
    pub(super) fn reload_options(&mut self) {
        self.options =
            SessionOptions::from_json(&self.session.options_json).with_retry_overrides_from_env();
        self.app.set_thinking(self.options.thinking);
        self.app.set_stream(self.options.stream);
        self.sync_effort_status();
    }

    pub(super) fn open_effort_picker(&mut self) {
        crate::effort_ui::open_effort_picker(self)
    }

    pub(super) fn set_effort(&mut self, level: &str) -> Result<()> {
        crate::effort_ui::set_effort(self, level)
    }

    /// Refreshes the compact status label for the saved level and this endpoint.
    pub(super) fn sync_effort_status(&mut self) {
        let label = self.options.effort.map(|level| {
            if !self.options.thinking {
                return format!("saved {level}");
            }
            let note = chat::effective_effort_note(
                chat::Dialect::parse(&self.session.dialect),
                &self.session.provider,
                &self.session.base_url,
                &self.session.model,
                self.options.reasoning_adapter,
                &self.options,
            );
            match note {
                Some(note) if note.contains("unavailable") => {
                    format!("{level} (switch only)")
                }
                Some(note) if note.starts_with("sent as ") => {
                    let effective = note
                        .strip_prefix("sent as ")
                        .and_then(|rest| rest.split(':').next())
                        .unwrap_or(&note);
                    format!("{level}→{effective}")
                }
                Some(_) => level.to_string(),
                None => level.to_string(),
            }
        });
        self.app.set_effort_status(label);
    }

    /// Rebuild the screen for whichever session this now is.
    ///
    /// The TODO list and background jobs are scoped by session id, so a
    /// transition must not leave the previous session's plan, or its jobs
    /// answering polls, in this one.
    fn adopt_screen(&mut self) {
        self.app.reset(crate::effort_ui::effort_session_title(
            &self.session,
            &self.options,
        ));
        self.app.set_thinking(self.options.thinking);
        self.app.set_stream(self.options.stream);
        self.sync_effort_status();
        reset_todos_for(&self.session, &mut self.app);
        reset_background_jobs_for(&self.session);
        // The working directory may differ between sessions, so the `@` palette's
        // file list is rebuilt rather than kept from the previous session.
        set_mention_entries(&mut self.app);
        seed_history(&mut self.app, &self.history);
        push_compacted_boundary(&self.store, &self.session, &mut self.app);
    }

    fn rebuild_history(&mut self) {
        let (launch_dir, memory, handoff) = crate::prompt_parts(self.store);
        self.history = initial_history(
            &self.session,
            &chat::PromptParts {
                launch_dir: &launch_dir,
                memory: &memory,
                handoff: &handoff,
            },
        );
    }

    /// Create the session row a fresh conversation needs, on the current
    /// provider and model, with the builder permission profile.
    fn create_session(&mut self) -> Result<()> {
        let cwd = std::env::current_dir()
            .map(|cwd| cwd.canonicalize().unwrap_or(cwd).display().to_string())
            .unwrap_or_else(|_| ".".to_string());
        let (provider, base_url, model, context_window) = (
            self.session.provider.clone(),
            self.session.base_url.clone(),
            self.session.model.clone(),
            self.session.context_window,
        );
        let options_json = self.options.to_json();
        self.session = self.store.create_session(store::NewSession {
            provider: &provider,
            base_url: &base_url,
            model: &model,
            cwd: &cwd,
            system_prompt: &system_prompt(),
            options_json: &options_json,
            context_window,
            // A fresh session gets the builder profile: project reads, asks before
            // writes, shell replacements denied, web tools allowed for the leader.
            permissions: &permissions::default_session_rules(&cwd),
            ..store::NewSession::default()
        })?;
        Ok(())
    }

    /// Fetches this session provider's models and opens the model picker; the
    /// caller keeps the list so a pick maps back to the model's context window.
    pub(super) async fn show_models(&mut self, client: &Client) -> Vec<(String, Option<usize>)> {
        let base_url = self.session.base_url.clone();
        let key = self.api_key.clone();
        show_models_picker(
            client,
            &self.session.provider,
            &base_url,
            &key,
            &mut self.app,
        )
        .await
    }

    /// Re-derives the screen from the current row and history after something
    /// outside this type changed the session (an activated agent, a `/new`).
    pub(super) fn reseed_screen(&mut self) {
        let title = crate::effort_ui::effort_session_title(&self.session, &self.options);
        self.app.reset(title);
        self.app.set_thinking(self.options.thinking);
        self.app.set_stream(self.options.stream);
        seed_history(&mut self.app, &self.history);
    }

    /// Repaints the screen immediately, so a step that blocks the event loop on
    /// the network shows the busy marker rather than a frozen screen.
    pub(super) fn repaint(&mut self) -> std::io::Result<()> {
        self.terminal.draw(&mut self.app)
    }

    /// The row, key and store together, for a call that reads the session and
    /// writes to the database — one borrow of each, so the compiler sees no
    /// overlap.
    pub(super) fn row_key_store(&mut self) -> (&Session, &str, &mut Store) {
        (&self.session, &self.api_key, &mut *self.store)
    }

    /// The session row and the store together, for a call that mutates the row
    /// and writes to the database in one step.
    pub(super) fn row_and_store(&mut self) -> (&mut Session, &mut Store) {
        let Self { session, store, .. } = self;
        (session, store)
    }

    /// The row, key, history and store together, for a model request that reads
    /// the session and writes to the database.
    pub(super) fn model_views(&mut self) -> (&Session, &str, &Vec<ChatMessage>, &mut Store) {
        let Self {
            session,
            api_key,
            history,
            store,
            ..
        } = self;
        (session, api_key, history, store)
    }

    /// Runs `/loop`: one ordinary turn per iteration, with the UI live between
    /// and during them.
    pub(super) async fn run_loop(
        &mut self,
        client: &Client,
        request: commands::LoopRequest,
        steering: &Steering,
        cancel: &CancelToken,
        updates_tx: &Sender<Update>,
        events: &Receiver<Event>,
        updates: &Receiver<Update>,
    ) -> Result<TurnOutcome> {
        run_ui_loop(
            client,
            &mut self.session,
            &self.api_key,
            &mut self.options,
            &mut self.history,
            &mut self.next_seq,
            &mut *self.store,
            request,
            steering,
            cancel,
            updates_tx,
            events,
            updates,
            &mut self.app,
            &mut self.terminal,
        )
        .await
    }

    /// Shows the compacted-context boundary for this session's current summary,
    /// replacing any boundary already on screen.
    pub(super) fn push_compacted_boundary(&mut self) {
        push_compacted_boundary(&mut *self.store, &self.session, &mut self.app);
    }

    /// Runs `/compact` against the live event loop, keeping it responsive and
    /// cancellable with Ctrl-C. Returns `true` when the user quit.
    pub(super) async fn run_compact(
        &mut self,
        client: &Client,
        updates_tx: &Sender<Update>,
        events: &Receiver<Event>,
        updates: &Receiver<Update>,
    ) -> Result<bool> {
        run_ui_compact(
            client,
            &self.session,
            &self.api_key,
            &mut *self.store,
            &mut self.history,
            self.next_seq,
            updates_tx,
            events,
            updates,
            &mut self.app,
            &mut self.terminal,
        )
        .await
    }

    /// Runs `/review` against the live event loop. Returns `true` when the user
    /// quit.
    pub(super) async fn run_review(
        &mut self,
        client: &Client,
        target: Option<&str>,
        updates_tx: &Sender<Update>,
        events: &Receiver<Event>,
        updates: &Receiver<Update>,
    ) -> Result<bool> {
        run_ui_review(
            client,
            &mut self.session,
            &self.api_key,
            &mut self.options,
            &mut self.history,
            &mut self.next_seq,
            &mut *self.store,
            target,
            updates_tx,
            events,
            updates,
            &mut self.app,
            &mut self.terminal,
        )
        .await
    }

    /// Messages the model actually sees, excluding the system prompt.
    pub(super) fn user_message_count(&self) -> usize {
        self.history
            .iter()
            .filter(|message| !message.is_system())
            .count()
    }

    /// Drop everything scoped to the session being left: its TODO plan and its
    /// background jobs.
    pub(super) fn reset_session_scoped_state(&mut self) {
        reset_todos_for(&self.session, &mut self.app);
        reset_background_jobs_for(&self.session);
    }

    /// Runs one turn against the live event loop, repainting and handling keys
    /// while the request is in flight.
    ///
    /// A method rather than a free function because the turn needs the row, the
    /// key, the options, the history, the sequence number, the store, the screen
    /// and the terminal — every piece this type already owns — and taking them
    /// one borrow at a time from a caller would mean nine parameters again.
    pub(super) async fn run_turn(
        &mut self,
        client: &Client,
        submission: Submission<'_>,
        steering: &Steering,
        cancel: &CancelToken,
        updates_tx: &Sender<Update>,
        events: &Receiver<Event>,
        updates: &Receiver<Update>,
    ) -> Result<TurnOutcome> {
        run_ui_turn(
            client,
            &mut self.session,
            &self.api_key,
            &mut self.options,
            &mut self.history,
            &mut self.next_seq,
            &mut *self.store,
            submission,
            steering,
            cancel,
            updates_tx,
            events,
            updates,
            &mut self.app,
            &mut self.terminal,
        )
        .await
    }

    /// Open the `/sessions` picker.
    pub(super) fn open_session_picker(&mut self) {
        // Only sessions the user started: sub-agent runs are evidence to resume
        // by id, not entries in the picker.
        match self.store.list_root_sessions(100) {
            Ok(sessions) if sessions.is_empty() => {
                self.info("No saved sessions yet.".to_string());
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
                self.app.apply(Update::Sessions(items));
            }
            Err(error) => self.error(format!("Could not list sessions: {:#}", error)),
        }
    }

    /// Lists every stored user turn, including ones hidden by a compaction, and
    /// opens the rewind picker. The picker's ids are the messages' `seq` values.
    pub(super) fn open_rewind(&mut self) {
        match self.store.rewind_points(&self.session.id) {
            Ok(points) if points.is_empty() => {
                self.info("No earlier messages to rewind to.".to_string());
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
                self.app.apply(Update::Rewind(items));
            }
            Err(error) => self.error(format!("Could not list rewind points: {:#}", error)),
        }
    }
}

/// Registers the installed skill names with the input palette so `/skill:<name>`
/// can be completed instead of typed from a long list of long names.
pub(super) fn set_skill_entries(app: &mut App) {
    let entries = match commands::SkillStore::default().and_then(|store| store.list()) {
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
pub(super) fn set_mention_entries(app: &mut App) {
    app.set_mentions(crate::mentions::palette_entries_here());
}

/// Load the TODO plan belonging to `session` (or start empty for a new session).
pub(super) fn reset_todos_for(session: &Session, app: &mut App) {
    todo::todo_api().set_ui_owner(Some(session.id.clone()));
    if let Some(path) = todo_path(&session.id) {
        if let Err(error) = todo::todo_api().load_persisted(path) {
            eprintln!(
                "warning: could not load TODO list for session {}: {error}",
                session.id
            );
            todo::todo_api().clear();
        }
    } else {
        todo::todo_api().clear();
    }
    app.set_todos(Todos::from_json(&todo::todo_api().snapshot_json()).unwrap_or_default());
}

/// Point the TODO pane at `session` and restore its saved list at startup.
pub(super) fn adopt_todos_for(session: &Session, app: &mut App) {
    reset_todos_for(session, app);
}

/// Drop the previous session's background jobs, scoped the same way as the TODO
/// list: a transition must not leave the old session's jobs answering polls in
/// the new one.
pub(super) fn reset_background_jobs_for(session: &Session) {
    tools::clear_background_session(&session.id);
}

/// TODO state is session data, kept independently of the SQLite transcript so
/// existing databases need no schema migration.
fn todo_path(session_id: &str) -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(
        std::path::PathBuf::from(home)
            .join(".agents/todos")
            .join(format!("{session_id}.json")),
    )
}

/// Point the TODO pane at `session` and refresh its saved list.

pub(super) fn seed_history(app: &mut App, history: &[ChatMessage]) {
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

/// First line of a folded message, clipped, for the expanded view.
fn stub(text: &str, max: usize) -> String {
    let flattened = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flattened.chars().count() <= max {
        return flattened;
    }
    let mut clipped: String = flattened.chars().take(max).collect();
    clipped.push('…');
    clipped
}

/// Inserts a compacted-context boundary row for the span the session's summary
/// covers, so the reader can expand it to see what compaction folded away.
///
/// The summary and the boundary are read from the session row, not from the
/// caller's `Session` value: `/compact` and the auto-compaction path both call
/// `store.save_compaction`, which takes the id rather than a `&mut Session`, so
/// the in-memory copy is stale at exactly the moment this runs.
///
/// A read failure is cosmetic only — it warns and leaves the transcript alone.
/// If the transcript already has a boundary it is replaced in place rather than
/// stacked: one summary covers one span, and the newest supersedes the older.
pub(crate) fn push_compacted_boundary(store: &Store, session: &Session, app: &mut App) {
    let (summary, compacted_until) = match store.compaction_state(&session.id) {
        Ok(Some(state)) => state,
        Ok(None) => return,
        Err(error) => {
            app.apply(Update::Warning(format!(
                "Could not read compaction state for session {}: {error}",
                crate::short_session_id(&session.id)
            )));
            return;
        }
    };
    if summary.is_empty() || compacted_until < 0 {
        return;
    }
    let folded = match store.compacted_messages(&session.id) {
        Ok(messages) => messages,
        Err(error) => {
            app.apply(Update::Warning(format!(
                "Could not read compacted context for session {}: {error}",
                crate::short_session_id(&session.id)
            )));
            return;
        }
    };
    // The expanded row is the *summary*, which is what the model was given and
    // therefore what the reader needs to check. The raw folded rows follow as
    // stubs: replaying the tool output here is what made the row unusable as a
    // summary, and the full text is still in the DB if it is ever needed.
    let mut body = format!("What the model was given instead of these turns:\n{summary}\n");
    let mut chars = body.chars().count();
    const MAX_CHARS: usize = 20_000;
    const STUB_CHARS: usize = 160;
    for message in &folded {
        let content = message.content.clone().unwrap_or_default();
        let line = match message.role.as_str() {
            "user" => format!("USER: {}\n", stub(&content, STUB_CHARS)),
            "assistant" => {
                if content.trim().is_empty() {
                    "ASSISTANT: [tool call only]\n".to_string()
                } else {
                    format!("ASSISTANT: {}\n", stub(&content, STUB_CHARS))
                }
            }
            "tool" => {
                let name = message.tool_name.as_deref().unwrap_or("tool");
                format!("TOOL ({name}): {}…\n", stub(&content, STUB_CHARS / 2))
            }
            other => format!("{other}: {}\n", stub(&content, STUB_CHARS)),
        };
        if chars + line.chars().count() > MAX_CHARS {
            body.push_str("… (truncated)\n");
            break;
        }
        body.push_str(&line);
        chars += line.chars().count();
    }
    let replace_index = app
        .entries_mut()
        .iter()
        .rposition(|entry| entry.compacted.is_some());
    if let Some(index) = replace_index {
        app.set_compacted(index, folded.len(), body);
        return;
    }
    app.push_compacted(folded.len(), body);
}
