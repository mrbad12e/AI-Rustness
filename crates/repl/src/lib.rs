//! Interactive REPL: reads prompts, dispatches slash commands, and drives one
//! chat turn at a time. All conversation logic lives in the `chat` crate.

use agents::{Agent, AgentStore};
use anyhow::Result;
use chat::{
    CancelToken, ChatMessage, ChatObserver, PrintObserver, Role, SessionOptions, Steering,
    initial_history, run_turn,
};
use commands::{
    Handled, WorkflowInvocation, WorkflowStore, handle, is_command, is_exit, print_history,
};
use permissions::{Approval, ApprovalRequest, Approver, DenyApprover};
use reqwest::Client;
use store::{NewMessage, NewSession, Session, Store};

use app::config::{self, AgentsConfig, load_config};
use app::dream;
use app::mcp_cmd::{mcp_add, mcp_inspect, mcp_list, mcp_remove, mcp_search};
use app::memory::{edit_memory_by_prefix, memory_report, remove_memory_by_prefix, short_id};
use app::mentions::{self, expand_with_installed_agents};
use app::models::{fetch_models_timeout, models_page};
use app::prompt::{prompt, prompt_or_eof};
use app::{prompt_parts, remember_active, short_session_id};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

mod agent_cli;
mod knowledge;
mod loop_run;
mod project;
mod provider;
mod review;
pub mod schedule;
mod session;
mod skill;
mod turn;
mod usage;
mod workflow;

pub use agent_cli::*;
pub use knowledge::*;
pub use loop_run::*;
pub use project::*;
use provider::*;
use review::*;
pub use session::*;
use skill::*;
use turn::{StdinApprover, StdinDecisionResponder};
pub use usage::record_usage;

#[cfg(test)]
#[path = "../test/agent_activation.rs"]
mod agent_activation_tests;

async fn handle_mcp(action: commands::McpAction) -> Result<String, String> {
    match action {
        commands::McpAction::Search(term) => mcp_search(&term).await,
        commands::McpAction::Inspect(name) => mcp_inspect(&name).await,
        commands::McpAction::Add { name, global } => {
            let scope = if global {
                app::mcp_cmd::Scope::Global
            } else {
                app::mcp_cmd::Scope::Project
            };
            mcp_add(&name, scope).await
        }
        commands::McpAction::List => mcp_list(),
        commands::McpAction::Remove(name) => mcp_remove(&name),
        commands::McpAction::Unknown(message) => Err(message),
    }
}

/// The skill invocation in a one-line prompt, or `None` when the prompt is
/// ordinary text.
///
/// Only `/skill` reaches this: every other `/`-command keeps its existing
/// meaning in `--prompt` (a literal message), and widening that here would make
/// `--prompt "/help"` a different program from today's.
fn skill_invocation_from_line(text: &str) -> Option<commands::SkillInvocation> {
    let global = commands::SkillStore::default().ok()?;
    let project = commands::SkillStore::for_project(std::env::current_dir().ok()?);
    match commands::Command::parse(text) {
        Some(commands::Command::Skill(commands::SkillSubcommand::Invoke(name, task))) => {
            match commands::SkillStore::resolve_invocation_scoped(&project, &global, &name, &task) {
                Ok(invocation) => Some(invocation),
                Err(message) => {
                    eprintln!("{}", message);
                    None
                }
            }
        }
        Some(commands::Command::Skill(_)) => {
            eprintln!(
                "--prompt: only /skill:<name> <task> runs a skill; use the interactive session for management."
            );
            None
        }
        _ => None,
    }
}

/// Appends one user message and runs the tool loop with plain stdout output.
/// Shared by the REPL and the `--prompt` one-shot mode.
///
/// A `--prompt` naming a single `/skill:<name> <task>` line is run as that skill
/// invocation, so a skill is usable from a script or a schedule and not only
/// from the interactive loop. The spelling is strict on purpose: one command
/// line only, because `--prompt` sends everything else as ordinary text and
/// quietly changing that for some inputs would be worse than not supporting it.
#[allow(clippy::too_many_arguments)]
pub async fn run_once(
    client: &Client,
    session: &mut Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    text: &str,
) -> Result<()> {
    // `--prompt` cannot activate the swarm-god persona and drive its delegation
    // interactively. Refuse locally instead of letting generic `@agent` expansion
    // run the orchestrator as a child that cannot delegate.
    if mentions::swarm_god_goal(text).is_some() {
        eprintln!("`@swarm-god` refused: --prompt is unattended; use the interactive session.");
        return Ok(());
    }

    // `--prompt` never reads stdin, so an `ask` verdict fails closed here, and
    // `decision_ask` must fail *open*: with no responder and no listener
    // installed the process is not interactive, so the tool returns its
    // "no human is available" line instead of blocking for the default timeout.
    // Clearing both is what guarantees that for every one-shot caller
    // (`--prompt`, a schedule), even after an earlier turn in
    // the same process installed a responder.
    decision::decision_api().set_responder(None);
    decision::decision_api().set_listener(None);
    let mut approver = DenyApprover;
    let cancel = CancelToken::default();
    if let Some(invocation) = skill_invocation_from_line(text) {
        return run_skill(
            client,
            session,
            api_key,
            options,
            history,
            next_seq,
            store,
            invocation,
            &mut PrintObserver::default(),
            &mut approver,
            &cancel,
        )
        .await;
    }
    run_once_with(
        client,
        session,
        api_key,
        options,
        history,
        next_seq,
        store,
        text,
        &mut PrintObserver::default(),
        &mut approver,
        &Steering::default(),
        &cancel,
    )
    .await
}

/// Same as [`run_once`], but reports output through a custom observer (used by
/// the TUI so nothing writes to stdout behind the alternate screen).
#[allow(clippy::too_many_arguments)]
pub async fn run_once_with(
    client: &Client,
    session: &mut Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    text: &str,
    observer: &mut dyn ChatObserver,
    approver: &mut dyn Approver,
    steering: &Steering,
    cancel: &CancelToken,
) -> Result<()> {
    run_once_report(
        client, session, api_key, options, history, next_seq, store, text, observer, approver,
        steering, cancel,
    )
    .await
    .map(|_| ())
}

/// Same as [`run_once_with`], but hands back the [`chat::TurnReport`].
///
/// A normal interactive turn only needs the transcript; `/loop` also needs to
/// know whether the turn was cancelled, failed, and how many tool calls it ran,
/// so it can stop instead of spending its remaining iterations on the same
/// error.
#[allow(clippy::too_many_arguments)]
pub async fn run_once_report(
    client: &Client,
    session: &mut Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    text: &str,
    observer: &mut dyn ChatObserver,
    approver: &mut dyn Approver,
    steering: &Steering,
    cancel: &CancelToken,
) -> Result<chat::TurnReport> {
    // Resolve `@<name>` against the installed agents, not just the filesystem:
    // this is the path every normal turn takes, so using the plain expander here
    // made `@explorer` warn "no file, directory, or agent" even though the agent
    // existed and the `@` palette offered it.
    //
    // `@mcp:<name>` goes through the same call: it connects the server, attaches
    // what it listed, and adds the per-tool allow rules to the session (see
    // `mentions::expand_and_activate`). Session-scoped, so nothing is restored.
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let expanded = crate::mentions::expand_and_activate(text, &cwd, session, store).await;
    for warning in &expanded.warnings {
        observer.warning(warning);
    }

    // `@skill:<name> <task>` is an invocation, not a prompt: the expander removed
    // the token and handed back the skill, so the turn runs under its instructions.
    // Composing here rather than in each front end is what keeps the TUI and the
    // REPL on the same behaviour — this is the one path every typed turn takes.
    // A skill mention is expanded once: the block wraps the already-expanded task,
    // so text inside a `SKILL.md` is never re-read as a mention.
    //
    // Precedence: if a message names both a skill and a workflow, the skill wins
    // and the workflow mention is ignored with a warning. A mention is expanded
    // once (both tokens already removed from `text`), so the turn runs under the
    // skill's instructions and the workflow's name is only reported, never silently
    // executed alongside it.
    let composed;
    let text = if let Some(skill) = expanded.skills.first() {
        if !expanded.workflows.is_empty() {
            observer.warning(&format!(
                "workflow '{}' ignored: this turn already runs under skill '{}'",
                expanded.workflows.join(", "),
                skill.name
            ));
        }
        composed = skill.prompt(&expanded.text);
        observer.info(&format!(
            "Running skill '{}' from {}",
            skill.name, skill.path
        ));
        composed.as_str()
    } else if let Some(name) = expanded.workflows.first() {
        // `@workflow:<name> <task>` is a recipe prompt, not deterministic replay:
        // the task is context only and the steps are executed through ordinary
        // model tools under this session's rules. Load the workflow here (the
        // front end owns the store and the launch directory) and compose the
        // prompt; if the workflow vanished between the palette and this turn,
        // warn and fall through to the plain expanded text so the turn still runs.
        let workflow = WorkflowStore::default()
            .and_then(|store| store.read(name))
            .ok();
        match workflow {
            Some(workflow) => {
                let invocation = WorkflowInvocation {
                    workflow,
                    task: expanded.text.clone(),
                };
                composed = invocation.prompt();
                observer.info(&format!(
                    "Running workflow recipe '{}' ({} step(s)); the steps are context, not a deterministic replay.",
                    invocation.workflow.name,
                    invocation.workflow.steps.len(),
                ));
                composed.as_str()
            }
            None => {
                observer.warning(&format!(
                    "could not load workflow '{name}'; running the turn without it"
                ));
                expanded.text.as_str()
            }
        }
    } else {
        expanded.text.as_str()
    };

    // The bytes are read here, once, and stored with the message: a resume
    // replays rows, not `@` mentions, so a moved or deleted source file must not
    // take the picture with it. A mention that was already refused (too large) is
    // absent from `images`; a read that fails now is named rather than silently
    // leaving `[image attached: …]` in the transcript.
    let images = load_pending_images(&expanded.images, observer);

    submit_turn_with_images(
        client, session, api_key, options, history, next_seq, store, text, &images, observer,
        approver, steering, cancel,
    )
    .await
}

/// One image read from disk, waiting to be attached to the user message.
///
/// The bytes are here rather than in `mentions` because reading a file is the
/// caller's job: that crate stays unable to touch a session or a database.
pub struct PendingImage {
    pub mime: String,
    pub name: String,
    pub data: Vec<u8>,
}

/// Reads the bytes behind mention images, naming any that cannot be read.
///
/// One reader for every path that can attach an image — a typed turn, a `/skill`
/// invocation, a composed prompt — so the caps, the warnings and the caption
/// cannot drift between them.
pub fn load_pending_images(
    images: &[app::mentions::ImageRef],
    observer: &mut dyn ChatObserver,
) -> Vec<PendingImage> {
    let (pending, warnings) = read_pending_images(images);
    for warning in warnings {
        observer.warning(&warning);
    }
    pending
}

/// The same read, with its warnings returned instead of reported.
///
/// The TUI has no `ChatObserver` at this point in a skill invocation — it reports
/// through `Update` — so the split lets both front ends share one reader.
pub fn read_pending_images(images: &[app::mentions::ImageRef]) -> (Vec<PendingImage>, Vec<String>) {
    let mut pending = Vec::with_capacity(images.len());
    let mut warnings = Vec::new();
    for image in images {
        match fs::read(&image.path) {
            Ok(data) => pending.push(PendingImage {
                mime: image.mime.clone(),
                name: image.display.clone(),
                data,
            }),
            Err(error) => warnings.push(format!(
                "could not read image '{}': {}",
                image.display, error
            )),
        }
    }
    (pending, warnings)
}

/// Appends an already-composed user message and runs the turn over it.
///
/// Split out of [`run_once_report`] because a `/skill` invocation hands over a
/// finished prompt: the skill's `SKILL.md`, the task, and the expanded
/// attachments are assembled by the caller, and running the `@` expander over
/// the result would treat text inside the skill file as mentions.
#[allow(clippy::too_many_arguments)]
pub async fn submit_turn(
    client: &Client,
    session: &mut Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    text: &str,
    observer: &mut dyn ChatObserver,
    approver: &mut dyn Approver,
    steering: &Steering,
    cancel: &CancelToken,
) -> Result<chat::TurnReport> {
    submit_turn_with_images(
        client,
        session,
        api_key,
        options,
        history,
        next_seq,
        store,
        text,
        &[],
        observer,
        approver,
        steering,
        cancel,
    )
    .await
}

/// [`submit_turn`] with images attached to the user message.
///
/// The images are stored before the row is written, so a replay finds the same
/// picture the model saw. A store failure degrades to a text-only turn with a
/// warning rather than dropping the user's message: an in-memory database (a test)
/// has nowhere to put bytes, and that must not look like a failed turn.
#[allow(clippy::too_many_arguments)]
pub async fn submit_turn_with_images(
    client: &Client,
    session: &mut Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    text: &str,
    images: &[PendingImage],
    observer: &mut dyn ChatObserver,
    approver: &mut dyn Approver,
    steering: &Steering,
    cancel: &CancelToken,
) -> Result<chat::TurnReport> {
    if images.is_empty() {
        history.push(ChatMessage::new(Role::USER, text.to_string()));
        store.append_message(&session.id, *next_seq, &NewMessage::user(text))?;
    } else {
        let mut message = ChatMessage::new(Role::USER, text.to_string());
        let mut stored: Vec<store::AssetRef> = Vec::with_capacity(images.len());
        for image in images {
            message.push_image(&image.mime, &image.data);
            match store.put_asset(&image.data, &image.mime, &image.name) {
                Ok(asset) => stored.push(asset),
                Err(error) => observer.warning(&format!(
                    "could not keep image '{}', so it will not survive a resume: {:#}",
                    image.name, error
                )),
            }
        }
        history.push(message);
        store.append_message_with_assets(
            &session.id,
            *next_seq,
            &NewMessage::user(text),
            &stored,
        )?;
    }
    *next_seq += 1;

    run_turn(
        client, session, api_key, options, history, next_seq, store, observer, approver, steering,
        cancel,
    )
    .await
}

/// The embedding endpoint for this run, or `None` when semantic search is off.
///
/// Reads the project config plus the provider table and installs the result for the
/// `semantic_search` tool as a side effect, so `/embed` and the tool always agree
/// about which endpoint they are talking to — a mismatch there would fill the index
/// with vectors no query could ever match. `app` owns the installation because
/// `repl` does not depend on `tools` and the tool's process-wide handle belongs to
/// the crate that defines it.
pub fn embedding_config(store: &Store) -> Option<app::semantic::EmbeddingConfig> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match app::semantic::install(Path::new(&chat::launch_dir()), home.as_deref()) {
        Ok(config) => {
            let _ = store;
            config
        }
        Err(error) => {
            eprintln!("warning: {error:#}");
            None
        }
    }
}

/// The storage spelling of a `/embed` kind.
pub fn embedding_kind(kind: commands::EmbedKind) -> store::EmbeddingKind {
    match kind {
        commands::EmbedKind::Transcript => store::EmbeddingKind::Message,
        commands::EmbedKind::Notes => store::EmbeddingKind::Note,
        commands::EmbedKind::Memory => store::EmbeddingKind::Memory,
    }
}

/// Runs `/embed` and returns the lines to show, so the REPL and the TUI cannot
/// disagree about what indexing reports.
///
/// The kinds are processed in [`commands::EmbedKind::ALL`] order rather than the order
/// they were typed, so `all` finishes the cheap half (notes, memory) before the
/// transcript even when the user wrote `transcript notes memory`. A failing kind does
/// not stop the next: a transcript pass over a large database is far more likely to
/// hit a rate limit than the notes pass before it, and reporting four lines where the
/// first is an error is more useful than reporting one.
pub async fn run_embed(
    client: &Client,
    store: &mut Store,
    action: commands::EmbedAction,
) -> Vec<String> {
    let config = match embedding_config(store) {
        Some(config) => config,
        // Not configured is the default, so it reads as a fact plus the reason the
        // keyword tools still work — not as an error.
        None => return app::semantic::status_lines(store, None),
    };
    let (kinds, rebuild) = match action {
        commands::EmbedAction::Status => {
            return app::semantic::status_lines(store, Some(&config));
        }
        commands::EmbedAction::Index { kinds, rebuild } => (kinds, rebuild),
    };
    if kinds.is_empty() {
        return vec![
            "Usage: /embed [notes|memory|transcript|all] [--rebuild] — a bare /embed shows \
             what is indexed and whether the layer is configured."
                .to_string(),
        ];
    }
    let mut lines = Vec::new();
    // Re-derived in the canonical order rather than trusting the request: the parser
    // already sorts, but a second front end (or a future caller) must not be able to
    // index the transcript before the cheap half, and filtering `ALL` also removes
    // duplicates, which would be a second bill for one corpus.
    let ordered: Vec<commands::EmbedKind> = commands::EmbedKind::ALL
        .into_iter()
        .filter(|kind| kinds.contains(kind))
        .collect();
    let memories = store::MemoryStore::new(chat::launch_dir());
    for kind in ordered {
        let store_kind = embedding_kind(kind);
        if rebuild {
            match store.clear_embeddings(Some(store_kind)) {
                Ok(removed) => lines.push(format!(
                    "Dropped {removed} stored {} vector(s); they are being rebuilt now.",
                    kind.as_str()
                )),
                Err(error) => lines.push(format!(
                    "Could not drop the {} vectors: {}",
                    kind.as_str(),
                    error
                )),
            }
        }
        match app::semantic::index_kind(client, store, &config, store_kind, Some(&memories)).await {
            Ok(report) => lines.push(report.describe()),
            Err(error) => lines.push(format!("Could not index {}: {:#}", kind.as_str(), error)),
        }
    }
    if rebuild {
        // Rebuilding one kind leaves the others, which is deliberate: a model change
        // needs every kind refreshed, so `/embed all --rebuild` is the one command
        // that does it.
        lines.push(
            "Rebuild finished. Vectors from two models are not comparable, so a changed \
             embedding model needs `/embed all --rebuild` to refresh every corpus."
                .to_string(),
        );
    }
    lines
}

/// The chat side of a REPL session: the live session, the transcript, and the
/// pieces a command needs that `commands::CommandContext` does not carry.
///
/// `CommandContext` holds the stored options, the store, the session row and the
/// history; a command that also talks to a provider needs the client, the API
/// key, the append cursor and an observer too. Those four travelled alongside it
/// on every arm of `run_chat`, so they live here and each arm became a method.
struct ReplContext<'a> {
    client: &'a Client,
    api_key: &'a mut String,
    store: &'a mut Store,
    session: &'a mut Session,
    options: &'a mut SessionOptions,
    history: &'a mut Vec<ChatMessage>,
    next_seq: &'a mut i64,
    /// `WorkflowStore` is just a `PathBuf`, so cloning it into `ReplContext` is
    /// cheap and lets the workflow methods access it without borrowing back into
    /// `cx` (which holds `&mut options`, `&mut store`, etc. and would conflict
    /// with `ctx`'s own borrows).
    workflows: commands::WorkflowStore,
}

impl<'a> ReplContext<'a> {
    fn observer(&self) -> PrintObserver {
        PrintObserver::default()
    }

    /// Appends one message and runs the tool loop, asking permissions on stdin.
    async fn submit(&mut self, text: &str) -> Result<()> {
        let mut observer = self.observer();
        let mut approver = StdinApprover;
        decision::decision_api().set_responder(Some(Arc::new(StdinDecisionResponder)));
        let cancel = CancelToken::default();
        submit_turn(
            self.client,
            self.session,
            self.api_key,
            self.options,
            self.history,
            self.next_seq,
            self.store,
            text,
            &mut observer,
            &mut approver,
            &Steering::default(),
            &cancel,
        )
        .await?;
        Ok(())
    }

    /// A fresh session with the current provider, model and options, the default
    /// builder rules, and the transcript rebuilt from the stored prompt parts.
    ///
    /// Shared by `/new` and `/clear`: both end the session and keep going, and
    /// they differ only in what they leave behind.
    fn start_session(&mut self) -> Result<()> {
        let system_prompt = chat::system_prompt();
        let current = self.session.clone();
        let new_session = self.store.create_session(NewSession {
            provider: &current.provider,
            base_url: &current.base_url,
            model: &current.model,
            // `/new` and `/clear` keep the same endpoint, so they keep its
            // protocol: the row is the authority, even if the provider entry has
            // since been edited or removed.
            dialect: &current.dialect,
            cwd: &current.cwd,
            system_prompt: &system_prompt,
            options_json: &self.options.to_json(),
            context_window: current.context_window,
            // A fresh session gets the builder profile: project reads, asks before
            // writes, shell replacements denied, web tools allowed.
            permissions: &permissions::default_session_rules(&current.cwd),
            // A user session has no parent and no agent persona.
            ..NewSession::default()
        })?;
        let options_json = new_session.options_json.clone();
        *self.options = SessionOptions::from_json(&options_json).with_retry_overrides_from_env();
        let model = new_session.model.clone();
        println!(
            "\nStarted new session {} (resume with --resume {}).",
            new_session.id,
            short_session_id(&new_session.id)
        );
        *self.session = new_session;
        // The handoff was just written (for `/clear`), so this rebuild is what
        // carries the work into the fresh session.
        let (launch_dir, global_instructions, memory, handoff) = crate::prompt_parts(self.store);
        *self.history = initial_history(
            self.session,
            &chat::PromptParts {
                launch_dir: &launch_dir,
                global_instructions: &global_instructions,
                memory: &memory,
                handoff: &handoff,
            },
        );
        *self.next_seq = 1;
        println!("{}", self.banner(&model));
        Ok(())
    }

    /// The `Chatting with model …` line, printed at start-up and after a swap.
    fn banner(&self, model: &str) -> String {
        format!(
            "Chatting with model '{}' (session {}, thinking: {}, stream: {}, native tools: ON). Type /help for commands, /quit to exit.",
            model,
            self.session.id,
            if self.options.thinking { "ON" } else { "OFF" },
            if self.options.stream { "ON" } else { "OFF" }
        )
    }

    /// `/memory` and its sub-verbs: reads and rewrites of the Markdown memory
    /// files, none of them a chat turn.
    fn memory_action(&self, action: commands::MemoryAction) -> Result<()> {
        let mut observer = self.observer();
        match action {
            commands::MemoryAction::List => {
                let memory = store::MemoryStore::new(chat::launch_dir());
                for line in memory_report(&memory)? {
                    observer.info(&line);
                }
            }
            commands::MemoryAction::Path => {
                for scope in ["system", "project", "global"] {
                    match store::memory_dir(scope, &chat::launch_dir()) {
                        Ok(dir) => observer.info(&format!("{} memory: {}", scope, dir.display())),
                        Err(error) => observer.error(&format!("{} memory: {:#}", scope, error)),
                    }
                }
            }
            commands::MemoryAction::Edit(id, body) => {
                let memory = store::MemoryStore::new(chat::launch_dir());
                match edit_memory_by_prefix(&memory, &id, &body) {
                    Ok(edited) => observer.info(&format!("Edited memory {}.", short_id(&edited))),
                    Err(error) => observer.error(&format!("Could not edit memory: {:#}", error)),
                }
            }
            commands::MemoryAction::EditFile(id) => {
                // The REPL has no editor loop, so it names the file: editing
                // memory does not require a command, only an editor.
                let memory = store::MemoryStore::new(chat::launch_dir());
                match memory.find(&id) {
                    Ok(Some(entry)) => observer.info(&format!(
                        "Edit {} in your editor, then it applies on the next turn.\n  {}",
                        short_id(&entry.id),
                        entry.path
                    )),
                    Ok(None) => observer.error(&format!(
                        "no memory matches '{}'; run /memory to see the ids",
                        id
                    )),
                    Err(error) => observer.error(&format!("Could not resolve memory: {:#}", error)),
                }
            }
            commands::MemoryAction::Remove(id) => {
                let memory = store::MemoryStore::new(chat::launch_dir());
                match remove_memory_by_prefix(&memory, &id) {
                    Ok(removed) => {
                        observer.info(&format!("Removed memory {}.", short_id(&removed)))
                    }
                    Err(error) => observer.error(&format!("Could not remove memory: {:#}", error)),
                }
            }
        }
        Ok(())
    }

    /// `/clear`: seed `HANDOFF.md`, let the model revise it through approved
    /// edits, then start a fresh session carrying the written handoff.
    async fn clear(&mut self) -> Result<()> {
        let mut observer = self.observer();
        let launch_dir = chat::launch_dir();
        // 1. Seed the skeleton so the model's edits have unambiguous targets, then
        //    let the model revise it in an ordinary turn: `str_replace` there is
        //    gated by this session's `ask_tool("str_replace")` rule, so every
        //    section edit is approved by the user. That is the safety property —
        //    the file is the only record of the session, and a single blind
        //    whole-file write is what would lose it.
        let (existing, seeded) = match app::handoff::clear_prepare(&launch_dir) {
            Ok(prepared) => prepared,
            Err(error) => {
                observer.error(&format!("Could not prepare HANDOFF.md: {:#}", error));
                return Ok(());
            }
        };
        if seeded {
            observer.info(
                "Seeded HANDOFF.md with the section template; the model will fill it in with \
                 reviewed edits.",
            );
        }
        let prompt = app::handoff::clear_prompt(&existing, seeded);
        self.submit(&prompt).await?;
        // 2. Read the file back. "The model said it wrote it" is not evidence, and
        //    resetting on an unverified handoff would destroy the session it
        //    describes.
        match app::handoff::clear_finish(&launch_dir, &app::handoff::fact_sections(self.history)) {
            Ok(outcome) => {
                observer.info(&format!(
                    "Handoff written to {} ({} chars{}).",
                    outcome.path,
                    outcome.chars,
                    if outcome.facts_appended {
                        ", with the files and commands appended"
                    } else {
                        ""
                    }
                ));
                // 3. Only now is the old context expendable.
                self.start_session()?;
            }
            Err(error) => {
                // A failed `/clear` must not leave the seeded skeleton behind: the
                // next session would inject a page of empty headings, which is the
                // one thing the file exists to prevent.
                match app::handoff::discard_unwritten(&launch_dir) {
                    Ok(true) => observer.info(
                        "Removed the unwritten HANDOFF.md so it is not injected into the next session.",
                    ),
                    Ok(false) => {}
                    Err(error) => {
                        observer.warning(&format!("Could not remove HANDOFF.md: {:#}", error))
                    }
                }
                observer.error(&format!(
                    "The handoff is not usable yet, so this session was kept: {:#}",
                    error
                ))
            }
        }
        Ok(())
    }

    /// `/decide`: with an argument, answers the newest pending decision by its
    /// 1-based number; without one, shows what is waiting.
    fn decide(&self, n: usize) {
        let api = decision::decision_api();
        match (api.newest_pending(), n) {
            // Bare `/decide` (and a non-numeric argument) shows what is waiting,
            // with the numbering `/decide <n>` accepts.
            (Ok(Some(pending)), 0) => {
                println!("Pending: {}", pending.question);
                for label in decision::DecisionApi::option_labels(&pending) {
                    println!("  {label}");
                }
                println!("Answer it with /decide <n>.");
            }
            (Ok(Some(pending)), n) => match api.answer_by_number(n) {
                Ok(decision) => {
                    let chosen = decision
                        .answer
                        .and_then(|i| decision.options.get(i))
                        .cloned()
                        .unwrap_or_default();
                    println!("Decided: {chosen}");
                }
                Err(error) => println!("Could not decide {}: {error:#}", pending.id.short()),
            },
            (Ok(None), _) => println!("No pending decision."),
            (Err(error), _) => println!("Could not read decisions: {error:#}"),
        }
    }

    /// `/doctor`. The model probe is the only slow step and `run` bounds it; the
    /// local checks are already complete when it starts.
    async fn doctor(&mut self) {
        let checks = app::doctor::run(self.client, self.store, self.session, self.api_key).await;
        let mut observer = self.observer();
        for line in app::doctor::report_lines(&checks) {
            observer.info(&line);
        }
        // The semantic layer is reported separately: it is off unless configured, and
        // the freshness of each kind is what says whether a `/embed` is due.
        for line in app::semantic::status_lines(self.store, embedding_config(self.store).as_ref()) {
            observer.info(&line);
        }
    }

    /// `/embed [<kind>…] [--rebuild]`: index the optional semantic search layer.
    ///
    /// A bare `/embed` reports rather than indexes: embedding is billed per token, and
    /// the bare command is the one a curious user types first.
    async fn embed(&mut self, action: commands::EmbedAction) -> Result<()> {
        let mut observer = self.observer();
        for line in run_embed(self.client, self.store, action).await {
            observer.info(&line);
        }
        Ok(())
    }

    /// `/export [json|markdown] [<path>]`: writes the live history to a file.
    fn export(&self, request: commands::ExportRequest) -> Result<()> {
        let mut observer = self.observer();
        let dir = PathBuf::from(chat::launch_dir());
        match app::transcript::export(
            self.session,
            self.history,
            request.format,
            request.path.as_deref(),
            &dir,
        ) {
            Ok(outcome) => observer.info(&format!(
                "Exported {} message(s) as {} to {} ({} chars).",
                outcome.messages,
                outcome.format.label(),
                outcome.path.display(),
                outcome.chars
            )),
            Err(error) => observer.error(&format!("Could not export the transcript: {:#}", error)),
        }
        Ok(())
    }

    /// `/import <path>`: reads an export into a new session and adopts it the way
    /// `/new` adopts a fresh one, so the next turn replays the stored prompt.
    fn import(&mut self, path: &std::path::Path) -> Result<()> {
        let mut observer = self.observer();
        let outcome = match app::transcript::import(
            self.store,
            self.session,
            &self.options.to_json(),
            path,
        ) {
            Ok(outcome) => outcome,
            Err(error) => {
                observer.error(&format!("Could not import {}: {:#}", path.display(), error));
                return Ok(());
            }
        };
        for warning in &outcome.warnings {
            observer.warning(warning);
        }
        let loaded = self.store.load_session(&outcome.session.id)?;
        let (launch_dir, global_instructions, memory, handoff) = crate::prompt_parts(self.store);
        let parts = chat::PromptParts {
            launch_dir: &launch_dir,
            global_instructions: &global_instructions,
            memory: &memory,
            handoff: &handoff,
        };
        let (loaded_history, loaded_seq) =
            chat::history_from_session(&loaded.session, &loaded.messages, &parts)?;
        *self.session = loaded.session;
        *self.history = loaded_history;
        *self.next_seq = loaded_seq;
        println!(
            "Imported {} message(s) into new session {} (resume with --resume {}).",
            outcome.messages,
            self.session.id,
            short_session_id(&self.session.id)
        );
        Ok(())
    }

    /// `/admin [status|history]`: the settings in effect and the audit trail.
    fn admin(&self, action: commands::AdminAction) -> Result<()> {
        if let commands::AdminAction::Unknown(message) = action {
            println!("{message}");
            return Ok(());
        }
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let loaded = app::admin::load(home.as_deref());
        let report = match action {
            commands::AdminAction::History => app::admin::Report::History,
            _ => app::admin::Report::Status,
        };
        for line in app::admin::report(
            self.store,
            &loaded.settings,
            &loaded.path,
            Some(&self.session.id),
            &report,
        )? {
            println!("{line}");
        }
        for warning in &loaded.warnings {
            println!("! {warning}");
        }
        Ok(())
    }

    /// `/cost [total|prices]`: what this session (or the whole database) spent.
    fn cost(&self, action: commands::CostAction) -> Result<()> {
        let mut observer = self.observer();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        match app::cost_report::report(
            self.store,
            &action,
            Some(&self.session.id),
            &chat::launch_dir(),
            home.as_deref(),
        ) {
            Ok(lines) => {
                for line in lines {
                    observer.info(&line);
                }
            }
            Err(error) => observer.error(&format!("Could not report cost: {:#}", error)),
        }
        Ok(())
    }

    /// `/schedule`: everything except `run` needs no model request.
    async fn schedule(&mut self, action: commands::ScheduleAction) -> Result<()> {
        let mut observer = self.observer();
        // `run` is the one verb that needs the chat client, so it is separated here
        // rather than inside the command layer: the TUI reaches the same `run_named`,
        // which is what keeps a manual run and a due run the same operation.
        match crate::schedule::handle(self.store, &action, &chat::launch_dir()) {
            Ok(crate::schedule::Action::Lines(lines)) => {
                for line in lines {
                    observer.info(&line);
                }
            }
            Ok(crate::schedule::Action::Run(name)) => {
                match crate::schedule::run_named(self.client, self.store, &name, self.api_key).await
                {
                    Ok(lines) => {
                        for line in lines {
                            observer.info(&line);
                        }
                    }
                    Err(error) => observer.error(&format!("Running '{name}' failed: {error:#}")),
                }
            }
            Err(error) => observer.error(&format!("{error:#}")),
        }
        Ok(())
    }

    /// `/dream`: one memory-curating pass, reported on stdout.
    async fn dream(&mut self) -> Result<()> {
        let mut observer = self.observer();
        let mut usage = None;
        let dreamed = crate::dream::run_dream(
            self.client,
            self.session,
            self.api_key,
            self.store,
            &chat::launch_dir(),
            0,
            &mut observer,
            &mut usage,
        )
        .await;
        record_usage(
            self.store,
            self.session,
            store::RequestKind::Dream,
            usage,
            &mut observer,
        );
        match dreamed {
            Ok(report) => {
                for line in crate::dream::report_lines(&report) {
                    observer.info(&line);
                }
            }
            Err(error) => observer.error(&format!("Dreaming failed: {:#}", error)),
        }
        Ok(())
    }

    /// `/memorize`: plan the pass, show it, apply it only on a `y` from stdin.
    async fn memorize(&mut self, task: &str) -> Result<()> {
        let mut observer = self.observer();
        // The confirmation is asked on stdin, for the same reason `/skill remove`
        // asks: these are file rewrites on memory the user may have written by
        // hand, and `.agents/` is git-ignored so there is no diff to fall back on.
        //
        // The plan is printed from the collect side of the callback and the answer
        // is read on stdin directly, so the observer is not borrowed while
        // `run_memorize` holds it.
        let mut show_plan = |lines: &[String]| -> Result<()> {
            for line in lines {
                println!("{line}");
            }
            Ok(())
        };
        match run_memorize(
            self.client,
            self.session,
            self.api_key,
            self.store,
            self.history,
            task,
            &mut observer,
            &mut show_plan,
            &mut || {
                print!("Apply this plan? [y/N]: ");
                io::stdout().flush()?;
                let mut answer = String::new();
                io::stdin().read_line(&mut answer)?;
                Ok(matches!(
                    answer.trim().to_ascii_lowercase().as_str(),
                    "y" | "yes"
                ))
            },
        )
        .await
        {
            Ok(_) => {}
            Err(error) => observer.error(&format!("Memorizing failed: {:#}", error)),
        }
        Ok(())
    }

    /// `/compact`: folds the older messages into a summary.
    async fn compact(&mut self) -> Result<()> {
        let mut observer = self.observer();
        compact_history(
            self.client,
            self.session,
            self.api_key,
            self.history,
            *self.next_seq,
            self.store,
            &mut observer,
        )
        .await
    }

    /// `/review [path]`: a severity-graded prompt over the `@path` machinery.
    async fn review(&mut self, path: Option<&str>) -> Result<()> {
        decision::decision_api().set_responder(Some(Arc::new(StdinDecisionResponder)));
        let mut observer = self.observer();
        let mut approver = StdinApprover;
        let cancel = CancelToken::default();
        review_code(
            self.client,
            self.session,
            self.api_key,
            self.options,
            self.history,
            self.next_seq,
            self.store,
            path,
            &mut observer,
            &mut approver,
            &cancel,
        )
        .await
    }

    /// `/loop [<iterations>] <task>`.
    async fn run_loop(&mut self, request: commands::LoopRequest) -> Result<()> {
        decision::decision_api().set_responder(Some(Arc::new(StdinDecisionResponder)));
        run_loop(
            self.client,
            self.session,
            self.api_key,
            self.options,
            self.history,
            self.next_seq,
            self.store,
            request,
        )
        .await
    }

    /// `/skill:<name> <task>`.
    async fn skill(&mut self, invocation: commands::SkillInvocation) -> Result<()> {
        decision::decision_api().set_responder(Some(Arc::new(StdinDecisionResponder)));
        let mut observer = self.observer();
        let mut approver = StdinApprover;
        let cancel = CancelToken::default();
        run_skill(
            self.client,
            self.session,
            self.api_key,
            self.options,
            self.history,
            self.next_seq,
            self.store,
            invocation,
            &mut observer,
            &mut approver,
            &cancel,
        )
        .await
    }

    /// `/provider`: pick or add a provider, pick a model, carry the session over.
    async fn provider(&mut self) -> Result<()> {
        let mut observer = self.observer();
        handle_provider_command(
            self.client,
            self.session,
            self.api_key,
            self.store,
            &mut observer,
        )
        .await
    }

    /// `/models`: pick a model of the current provider and switch to it.
    async fn models(&mut self) -> Result<()> {
        let mut observer = self.observer();
        list_models_command(
            self.client,
            self.session,
            self.api_key,
            self.store,
            &mut observer,
        )
        .await
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn run_chat(
    client: &Client,
    session: &Session,
    api_key: &mut String,
    cfg: &AgentsConfig,
    store: &mut Store,
    mut options: SessionOptions,
    mut history: Vec<ChatMessage>,
    mut next_seq: i64,
) -> Result<()> {
    let mut current_session = session.clone();
    print_history(&history);
    println!(
        "Chatting with model '{}' (session {}, thinking: {}, stream: {}, native tools: ON). Type /help for commands, /quit to exit.",
        current_session.model,
        current_session.id,
        if options.thinking { "ON" } else { "OFF" },
        if options.stream { "ON" } else { "OFF" }
    );

    loop {
        // A closed stdin ends the session the same way `/quit` does. Treating
        // EOF as a blank line made scripted runs print `You:` forever.
        let Some(mut user_msg) = prompt_or_eof("\nYou: ")? else {
            break;
        };
        if is_exit(&user_msg) {
            break;
        }
        if user_msg.trim().is_empty() {
            continue;
        }
        if is_command(&user_msg) {
            let mut cx =
                commands::CommandContext::new(&mut options, store, &current_session, &history)?;
            let handled = handle(&user_msg, &mut cx)?;
            let workflows = cx.workflows.clone();
            let mut ctx = ReplContext {
                client,
                api_key: &mut *api_key,
                store: &mut *store,
                session: &mut current_session,
                options: &mut options,
                history: &mut history,
                next_seq: &mut next_seq,
                workflows,
            };
            match handled {
                Handled::Compact => ctx.compact().await?,
                Handled::Memory(action) => ctx.memory_action(action)?,
                Handled::Dream => ctx.dream().await?,
                Handled::Memorize(task) => ctx.memorize(&task).await?,
                Handled::Clear => ctx.clear().await?,
                Handled::AgentActivated(agent_name) => {
                    activate_agent(
                        &agent_name,
                        &mut current_session,
                        &mut history,
                        &mut next_seq,
                        api_key,
                        &options,
                        cfg,
                        store,
                        &mut PrintObserver::default(),
                    )?;
                }
                Handled::AgentAdd(agent_name) => {
                    add_agent(&agent_name, &mut PrintObserver::default())?;
                }
                Handled::AgentEdit(agent_name) => {
                    edit_agent(&agent_name, &mut PrintObserver::default())?;
                }
                Handled::Provider => ctx.provider().await?,
                Handled::Models => ctx.models().await?,
                Handled::Review(path) => ctx.review(path.as_deref()).await?,
                Handled::Loop(request) => ctx.run_loop(request).await?,
                Handled::SkillAdd(name) => {
                    println!(
                        "Choose where to store skill '{}': [p]roject or [g]lobal?",
                        name
                    );
                    let choice = prompt("Scope [p/g]: ")?;
                    let (root, label) = if choice.trim().eq_ignore_ascii_case("g")
                        || choice.trim().eq_ignore_ascii_case("global")
                    {
                        (commands::SkillStore::default()?, "global")
                    } else {
                        (
                            commands::SkillStore::for_project(&current_session.cwd),
                            "project",
                        )
                    };
                    if root.skill_path(&name)?.exists() {
                        eprintln!("Skill '{}' already exists in {} scope.", name, label);
                    } else {
                        let content = format!(
                            "---\nname: {}\ndescription: \"\"\n---\n\n# {}\n\nAdd your instructions here.\n",
                            name, name
                        );
                        let path = root.create(&name, &content)?;
                        println!(
                            "Created {} skill at {}. Opening editor...",
                            label,
                            path.display()
                        );
                        let editor = std::env::var("VISUAL")
                            .or_else(|_| std::env::var("EDITOR"))
                            .unwrap_or_else(|_| "vi".to_string());
                        std::process::Command::new("sh")
                            .arg("-c")
                            .arg(format!("{} \\\"$1\\\"", editor))
                            .arg("sh")
                            .arg(path)
                            .status()?;
                    }
                }
                Handled::SkillInvoke(invocation) => ctx.skill(invocation).await?,
                Handled::WorkflowDraft { name, draft } => ctx.workflow_draft(&name, &draft)?,
                Handled::WorkflowEdit(workflow) => ctx.workflow_edit(&workflow)?,
                Handled::WorkflowRemove(name) => ctx.workflow_remove(&name)?,
                Handled::WorkflowInvoke(invocation) => ctx.workflow_invoke(invocation).await?,
                Handled::Decide(n) => ctx.decide(n),
                Handled::New => ctx.start_session()?,
                Handled::Done => {}
                Handled::Init => {
                    decision::decision_api().set_responder(Some(Arc::new(StdinDecisionResponder)));
                    let mut observer = ctx.observer();
                    if let Err(error) = init_project(
                        ctx.client,
                        ctx.session,
                        ctx.api_key,
                        ctx.options,
                        ctx.history,
                        ctx.next_seq,
                        ctx.store,
                        &mut observer,
                        &mut StdinApprover,
                        &CancelToken::default(),
                    )
                    .await
                    {
                        observer.error(&format!("Could not initialize project: {error:#}"));
                    }
                }
                Handled::Doctor => ctx.doctor().await,
                Handled::Embed(action) => ctx.embed(action).await?,
                Handled::Export(request) => ctx.export(request)?,
                Handled::Import(path) => ctx.import(&path)?,
                Handled::Schedule(action) => ctx.schedule(action).await?,
                Handled::Cost(action) => ctx.cost(action)?,
                Handled::Admin(action) => ctx.admin(action)?,
                Handled::Mcp(action) => {
                    // `run_chat` is already async, so this must be awaited: a
                    // nested `Runtime::new().block_on` panicked with "Cannot
                    // start a runtime from within a runtime" for every `/mcp`
                    // subcommand, which is how `/mcp` came to look broken.
                    match handle_mcp(action).await {
                        Ok(text) => println!("{text}"),
                        Err(error) => eprintln!("mcp error: {error}"),
                    }
                }
            }
            continue;
        }

        // A leading `@swarm-god` addresses the orchestrator persona itself:
        // activate it as the session's main agent so it has `subagent`, then
        // send only the goal. Generic `@agent` expansion would run it as a child
        // with no `subagent` tool.
        if let Some(goal) = mentions::swarm_god_goal(&user_msg) {
            if goal.is_empty() {
                eprintln!("Usage: @swarm-god <goal>");
                continue;
            }
            let activated = activate_agent(
                app::mentions::SWARM_GOD_AGENT,
                &mut current_session,
                &mut history,
                &mut next_seq,
                api_key,
                &options,
                cfg,
                store,
                &mut PrintObserver::default(),
            )?;
            if !activated {
                continue;
            }
            user_msg = goal;
        }

        let mut approver = StdinApprover;
        decision::decision_api().set_responder(Some(Arc::new(StdinDecisionResponder)));
        let cancel = CancelToken::default();
        run_once_with(
            client,
            &mut current_session,
            api_key.as_str(),
            &options,
            &mut history,
            &mut next_seq,
            store,
            &user_msg,
            &mut PrintObserver::default(),
            &mut approver,
            &Steering::default(),
            &cancel,
        )
        .await?;
    }

    Ok(())
}
