//! Interactive REPL: reads prompts, dispatches slash commands, and drives one
//! chat turn at a time. All conversation logic lives in the `chat` crate.

use agents::{Agent, AgentStore};
use anyhow::Result;
use chat::{
    CancelToken, ChatMessage, ChatObserver, PrintObserver, SessionOptions, Steering,
    initial_history, run_turn,
};
use commands::{Handled, handle, is_command, is_exit, print_history};
use permissions::{Approval, ApprovalRequest, Approver, DenyApprover};
use reqwest::Client;
use store::{NewMessage, NewSession, Session, Store};

use crate::config::{AgentsConfig, load_config, save_provider_config};
use crate::mentions::expand_with_installed_agents;
use crate::models::fetch_models_timeout;
use crate::prompt::{prompt, prompt_or_eof};
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;

fn short_session_id(id: &str) -> &str {
    id.get(..16).unwrap_or(id)
}

// Maximum number of retry attempts for transient errors
const MAX_RETRY_ATTEMPTS: u32 = 3;

// Base delay in milliseconds for exponential backoff
const RETRY_BASE_MS: u64 = 250;

// Maximum delay in milliseconds between retries
const RETRY_MAX_MS: u64 = 1000;



/// Appends one user message and runs the tool loop with plain stdout output.
/// Shared by the REPL and the `--prompt` one-shot mode.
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
    // `--prompt` never reads stdin, so an `ask` verdict fails closed here.
    let mut approver = DenyApprover;
    let cancel = CancelToken::default();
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
    // Resolve `@<name>` against the installed agents, not just the filesystem:
    // this is the path every normal turn takes, so using the plain expander here
    // made `@explorer` warn "no file, directory, or agent" even though the agent
    // existed and the `@` palette offered it.
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let expanded = expand_with_installed_agents(text, &cwd);
    for warning in &expanded.warnings {
        observer.warning(warning);
    }
    let text = expanded.text;

    history.push(ChatMessage {
        role: "user".to_string(),
        content: Some(text.clone()),
        tool_call_id: None,
        tool_calls: None,
    });
    store.append_message(&session.id, *next_seq, &NewMessage::user(&text))?;
    *next_seq += 1;

    run_turn(
        client, session, api_key, options, history, next_seq, store, observer, approver, steering,
        cancel,
    )
    .await
    // An interactive turn has no tool budget, so the report is only informative
    // here; the callers that care (a delegation) read it themselves.
    .map(|_| ())
}

/// Reads a `y`/`a`/`n` answer from stdin for an `ask` verdict.
struct StdinApprover;

impl Approver for StdinApprover {
    fn poll(&mut self, request: &ApprovalRequest<'_>) -> Option<Approval> {
        println!("\nPermission required: {}", request.summary());
        let grant = request.grant_summary();
        if grant != request.summary() {
            println!("  allow for this session grants: {grant}");
        }
        print!("  [y] allow once   [a] allow for this session   [n] deny: ");
        let _ = io::stdout().flush();
        let mut answer = String::new();
        if io::stdin().read_line(&mut answer).unwrap_or(0) == 0 {
            return Some(Approval::Deny);
        }
        Some(match answer.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => Approval::Once,
            "a" | "always" => Approval::Session,
            _ => Approval::Deny,
        })
    }
}

/// Replaces older turns with a model-written summary so the next request fits
/// the context window. The store keeps the raw rows; only the compaction point
/// and summary are persisted, and the summary is replayed on resume.
#[allow(clippy::too_many_arguments)]
/// Outcome of one `/dream` curation pass, for either front end to report.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DreamReport {
    pub considered: usize,
    pub promoted: usize,
    pub merged: usize,
    pub discarded: usize,
    /// Verdicts that could not be applied, with the reason.
    pub failed: Vec<String>,
}

/// Render the curated-memory list plus its budget usage.
///
/// The budget is shown because it is the real constraint: memory competes with the
/// transcript for the same window, so "38 entries, 1.9k/2.0k chars" is the
/// information a user needs to decide what to prune. Each row also names its file,
/// because the files are the source of truth and the point of moving memory out of
/// the database is that the user can open one.
pub fn memory_report(memory: &store::MemoryStore) -> Result<Vec<String>> {
    let project = memory.project().to_string();
    let (memories, unreadable) = memory.all_reported();
    if memories.is_empty() && unreadable.is_empty() {
        return Ok(vec![format!(
            "No curated memory. The model can add some with memory_add, or `/dream` can promote old notes. \
             Entries are files under {} or $HOME/.agents/memory/.",
            store::memory_dir("project", &project)
                .map(|dir| dir.display().to_string())
                .unwrap_or_else(|_| ".agents/memory/".to_string()),
        )]);
    }
    let block = store::render_memory_block(&memories);
    let chars = block.chars().count();
    let mut lines = vec![format!(
        "{} memor{} for this directory ({}/{} chars of the prompt budget):",
        memories.len(),
        if memories.len() == 1 { "y" } else { "ies" },
        chars,
        store::MEMORY_INJECT_MAX_CHARS
    )];
    for memory in &memories {
        lines.push(format!(
            "  {} [{}]{} {}",
            short_id(&memory.id),
            memory.scope,
            if memory.subject.is_empty() {
                String::new()
            } else {
                format!(" ({})", memory.subject)
            },
            memory.body
        ));
        lines.push(format!("      {}", memory.path));
    }
    // A file that cannot be parsed would otherwise just be missing, and the user
    // would edit the others wondering why this one has no effect.
    for problem in &unreadable {
        lines.push(format!("  ! could not read {}", problem));
    }
    Ok(lines)
}

/// Remove a memory by unique id prefix, so a user can act on the short handle
/// `/memory` prints without copying the whole UUID. An ambiguous prefix is an
/// error that names the candidates, matching the TODO tools' behaviour.
///
/// `MemoryStore::find` accepts both ends of the id, since the printed handle is the
/// tail (see [`store::short_id`]) and a hand-written file may carry any id.
pub fn remove_memory_by_prefix(memory: &store::MemoryStore, prefix: &str) -> Result<String> {
    let removed = memory.remove(prefix.trim())?;
    Ok(removed.id)
}

/// Edit a memory's body in place, by unique id prefix.
///
/// Editing is the operation files make possible: the id, the file path, and every
/// field this version does not know about are preserved, so a correction keeps its
/// place in `git` history instead of arriving as a new entry plus an old one.
pub fn edit_memory_by_prefix(
    memory: &store::MemoryStore,
    prefix: &str,
    body: &str,
) -> Result<String> {
    let entry = memory.update(prefix.trim(), body, None)?;
    Ok(entry.id)
}

/// The handle a memory is shown by; see [`store::short_id`] for why it is taken
/// from the end of the id. Kept as a wrapper so both front ends and the tests
/// share one spelling.
pub fn short_id(id: &str) -> String {
    store::short_id(id)
}

pub async fn compact_history(
    client: &Client,
    session: &Session,
    api_key: &str,
    history: &mut Vec<ChatMessage>,
    next_seq: i64,
    store: &mut Store,
    observer: &mut dyn ChatObserver,
) -> Result<()> {
    let before_tokens = context::estimate_tokens(history);
    // Compaction posts to the Responses API (`POST {base_url}/responses` with
    // `model`, `input`, and `max_output_tokens`), so the callback receives the
    // whole prompt as one string.
    let outcome = match context::compact(history, context::DEFAULT_KEEP_RECENT, |input| {
        async move {
            chat::complete_responses(client, session, api_key, &input).await
        }
    })
    .await
    {
        Ok(outcome) => outcome,
        Err(error) => {
            observer.error(&format!("Could not compact history: {:#}", error));
            return Ok(());
        }
    };
    let Some(outcome) = outcome else {
        observer.info("Nothing to compact: there is no older user turn to summarize.");
        return Ok(());
    };

    // Every message after the summary maps to a stored row, and the newest row
    // is at `next_seq - 1`, so the last summarized row is `kept` rows behind it.
    let compacted_until = next_seq - 1 - outcome.kept as i64;
    store.save_compaction(&session.id, &outcome.summary, compacted_until)?;
    *history = outcome.history;

    observer.info(&format!(
        "Compacted {} messages (~{} tokens) into a summary; kept {} recent messages (~{} tokens).",
        outcome.summarized,
        before_tokens,
        outcome.kept,
        context::estimate_tokens(history),
    ));
    Ok(())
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
        let Some(user_msg) = prompt_or_eof("\nYou: ")? else {
            break;
        };
        if is_exit(&user_msg) {
            break;
        }
        if user_msg.trim().is_empty() {
            continue;
        }
        if is_command(&user_msg) {
            match handle(&user_msg, &mut options, store, &current_session, &history)? {
                Handled::Compact => {
                    compact_history(
                        client,
                        &current_session,
                        api_key.as_str(),
                        &mut history,
                        next_seq,
                        store,
                        &mut PrintObserver::default(),
                    )
                    .await?;
                }
                Handled::Memory(commands::MemoryAction::List) => {
                    let memory = store::MemoryStore::new(chat::launch_dir());
                    for line in memory_report(&memory)? {
                        PrintObserver::default().info(&line);
                    }
                }
                Handled::Memory(commands::MemoryAction::Path) => {
                    for scope in ["project", "global"] {
                        match store::memory_dir(scope, &chat::launch_dir()) {
                            Ok(dir) => PrintObserver::default()
                                .info(&format!("{} memory: {}", scope, dir.display())),
                            Err(error) => PrintObserver::default()
                                .error(&format!("{} memory: {:#}", scope, error)),
                        }
                    }
                }
                Handled::Memory(commands::MemoryAction::Edit(id, body)) => {
                    let memory = store::MemoryStore::new(chat::launch_dir());
                    match edit_memory_by_prefix(&memory, &id, &body) {
                        Ok(edited) => PrintObserver::default().info(&format!(
                            "Edited memory {}.",
                            short_id(&edited)
                        )),
                        Err(error) => PrintObserver::default()
                            .error(&format!("Could not edit memory: {:#}", error)),
                    }
                }
                Handled::Memory(commands::MemoryAction::EditFile(id)) => {
                    // The REPL has no editor loop, so it names the file: editing
                    // memory does not require a command, only an editor.
                    let memory = store::MemoryStore::new(chat::launch_dir());
                    match memory.find(&id) {
                        Ok(Some(entry)) => PrintObserver::default().info(&format!(
                            "Edit {} in your editor, then it applies on the next turn.\n  {}",
                            short_id(&entry.id),
                            entry.path
                        )),
                        Ok(None) => PrintObserver::default().error(&format!(
                            "no memory matches '{}'; run /memory to see the ids",
                            id
                        )),
                        Err(error) => PrintObserver::default()
                            .error(&format!("Could not resolve memory: {:#}", error)),
                    }
                }
                Handled::Memory(commands::MemoryAction::Remove(id)) => {
                    let memory = store::MemoryStore::new(chat::launch_dir());
                    match remove_memory_by_prefix(&memory, &id) {
                        Ok(removed) => PrintObserver::default().info(&format!(
                            "Removed memory {}.",
                            short_id(&removed)
                        )),
                        Err(error) => PrintObserver::default()
                            .error(&format!("Could not remove memory: {:#}", error)),
                    }
                }
                Handled::Dream => {
                    let mut observer = PrintObserver::default();
                    match crate::dream::run_dream(
                        client,
                        &current_session,
                        api_key.as_str(),
                        store,
                        &chat::launch_dir(),
                        0,
                        &mut observer,
                    )
                    .await
                    {
                        Ok(report) => {
                            for line in crate::dream::report_lines(&report) {
                                observer.info(&line);
                            }
                        }
                        Err(error) => observer
                            .error(&format!("Dreaming failed: {:#}", error)),
                    }
                }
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
                Handled::Provider => {
                    handle_provider_command(
                        client,
                        &mut current_session,
                        api_key,
                        &options,
                        &mut history,
                        &mut next_seq,
                        store,
                        &mut PrintObserver::default(),
                    )
                    .await?;
                }
                Handled::Models => {
                    list_models_command(
                        client,
                        &current_session,
                        api_key.as_str(),
                        &mut PrintObserver::default(),
                    )
                    .await;
                }
                Handled::Review(path) => {
                    let mut approver = StdinApprover;
                    let cancel = CancelToken::default();
                    review_code(
                        client,
                        &mut current_session,
                        api_key.as_str(),
                        &mut options,
                        &mut history,
                        &mut next_seq,
                        store,
                        path.as_deref(),
                        &mut PrintObserver::default(),
                        &mut approver,
                        &cancel,
                    )
                    .await?;
                }
                Handled::New => {
                    let system_prompt = chat::system_prompt();
                    let new_session = store.create_session(NewSession {
                        provider: &current_session.provider,
                        base_url: &current_session.base_url,
                        model: &current_session.model,
                        cwd: &current_session.cwd,
                        system_prompt: &system_prompt,
                        options_json: &options.to_json(),
                        context_window: current_session.context_window,
                        // A fresh session gets the builder profile: project reads, asks before
                        // writes, shell replacements denied, web tools allowed.
                        permissions: &permissions::default_session_rules(&current_session.cwd),
                        // A user session has no parent and no agent persona.
                        ..NewSession::default()
                    })?;
                    let options_json = new_session.options_json.clone();
                    let options = SessionOptions::from_json(&options_json);
                    let model = new_session.model.clone();
                    let short_id = short_session_id(&new_session.id);
                    println!(
                        "\nStarted new session {} (resume with --resume {}).",
                        new_session.id, short_id
                    );
                    current_session = new_session;
                    let (launch_dir, memory) = crate::prompt_parts(store);
                    history = initial_history(
                        &current_session,
                        &chat::PromptParts {
                            launch_dir: &launch_dir,
                            memory: &memory,
                        },
                    );
                    next_seq = 1;
                    println!(
                        "Chatting with model '{}' (session {}, thinking: {}, stream: {}, native tools: ON). Type /help for commands, /quit to exit.",
                        model,
                        current_session.id,
                        if options.thinking { "ON" } else { "OFF" },
                        if options.stream { "ON" } else { "OFF" }
                    );
                }
                Handled::Done => {}
                Handled::Init => {
                    match init_project() {
                        Ok(path) => {
                            println!("Project instructions initialized at {}.", path.display());
                            println!("Edit that file to describe the project for coding agents.");
                        }
                        Err(error) => println!("Could not initialize project: {}", error),
                    }
                }
            }
            continue;
        }

        let mut approver = StdinApprover;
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

/// Applies an activated agent to the current session. Returns `false` when the
/// agent could not be applied (for example it does not exist).
///
/// The agent's system prompt replaces the session's system prompt (both in
/// memory and in the database). If the agent specifies a different model or
/// provider, a new session is created with those settings and the agent prompt
/// so the next request uses them.
#[allow(clippy::too_many_arguments)]
pub(crate) fn activate_agent(
    agent_name: &str,
    current_session: &mut Session,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    api_key: &mut String,
    options: &SessionOptions,
    cfg: &AgentsConfig,
    store: &mut Store,
    observer: &mut dyn ChatObserver,
) -> Result<bool> {
    let agent_store = AgentStore::open()?;
    let agent = match agent_store.get(agent_name)? {
        Some(agent) => agent,
        None => {
            observer.warning(&format!("Agent '{}' not found.", agent_name));
            return Ok(false);
        }
    };

    let target_provider = agent
        .provider
        .clone()
        .unwrap_or_else(|| current_session.provider.clone());
    let target_model = agent
        .model
        .clone()
        .unwrap_or_else(|| current_session.model.clone());
    let provider_changed = target_provider != current_session.provider;
    let model_changed = target_model != current_session.model;

    if provider_changed || model_changed {
        let (base_url, new_key) = if provider_changed {
            let provider = match cfg.get(&target_provider) {
                Some(provider) => provider,
                None => {
                    observer.error(&format!(
                        "Provider '{}' for agent '{}' is not in ~/.agents/config.json.",
                        target_provider, agent_name
                    ));
                    return Ok(false);
                }
            };
            (provider.base_url.clone(), Some(provider.key.clone()))
        } else {
            (current_session.base_url.clone(), None)
        };

        let new_session = store.create_session(NewSession {
            provider: &target_provider,
            base_url: &base_url,
            model: &target_model,
            cwd: &current_session.cwd,
            system_prompt: &agent.system_prompt,
            options_json: &options.to_json(),
            // The old window belongs to a different model/provider.
            context_window: 0,
            // The agent's rules define the new session's policy.
            permissions: &agent.permissions,
            ..NewSession::default()
        })?;
        if let Some(key) = new_key {
            *api_key = key;
        }
        crate::remember_active(
            &new_session.provider,
            &new_session.base_url,
            &new_session.model,
        );
        observer.info(&format!(
            "Activated agent '{}': started session {} (model: {}, provider: {}).",
            agent_name,
            short_session_id(&new_session.id),
            new_session.model,
            new_session.provider
        ));
        *current_session = new_session;
        let (launch_dir, memory) = crate::prompt_parts(store);
        *history = initial_history(
            current_session,
            &chat::PromptParts {
                launch_dir: &launch_dir,
                memory: &memory,
            },
        );
        *next_seq = 1;
        return Ok(true);
    }

    store.update_system_prompt(&current_session.id, &agent.system_prompt)?;
    current_session.system_prompt = agent.system_prompt.clone();
    // The agent also defines the tool policy; an empty rule list means the
    // agent places no restrictions on the session.
    store.update_permissions(&current_session.id, &agent.permissions)?;
    current_session.permissions = agent.permissions.clone();
    // Rebuild the system message rather than overwriting it with the bare prompt:
    // the generated launch-directory and memory sections must survive an agent
    // activation.
    let (launch_dir, memory) = crate::prompt_parts(store);
    let parts = chat::PromptParts {
        launch_dir: &launch_dir,
        memory: &memory,
    };
    if let Some(first) = history.first_mut()
        && first.role == "system"
    {
        first.content = Some(chat::compose_system_prompt(
            &current_session.system_prompt,
            &parts,
        ));
    }
    observer.info(&format!(
        "Activated agent '{}'. System prompt updated.",
        agent_name
    ));
    Ok(true)
}

/// Prompts for one agent field, returning the default when the input is blank.
fn prompt_agent_field(label: &str, default: &str) -> Result<String> {
    let label = if default.is_empty() {
        format!("{}: ", label)
    } else {
        format!("{} [{}]: ", label, default)
    };
    let value = prompt(&label)?;
    if value.is_empty() {
        Ok(default.to_string())
    } else {
        Ok(value)
    }
}

fn optional_field(value: &str) -> Option<String> {
    if value.is_empty() || value == "-" {
        None
    } else {
        Some(value.to_string())
    }
}

/// Creates an agent by prompting for its fields (REPL only; the TUI has no
/// form yet).
fn add_agent(name: &str, observer: &mut dyn ChatObserver) -> Result<()> {
    if let Err(error) = agents::validate_name(name) {
        observer.error(&format!("Invalid agent name '{}': {}", name, error));
        return Ok(());
    }
    let agent_store = AgentStore::open()?;
    if agent_store.get(name)?.is_some() {
        observer.info(&format!(
            "Agent '{}' already exists. Use /agents edit <name> to change it.",
            name
        ));
        return Ok(());
    }

    let system_prompt = prompt_agent_field("System prompt", "")?;
    if system_prompt.is_empty() {
        observer.error("Agent not created: the system prompt must not be empty.");
        return Ok(());
    }
    let description = prompt_agent_field("Description", "")?;
    let model = prompt_agent_field("Preferred model (blank for none)", "")?;
    let provider = prompt_agent_field("Preferred provider (blank for none)", "")?;

    let mut agent = Agent::new(name, &system_prompt, &description)?;
    agent.model = optional_field(&model);
    agent.provider = optional_field(&provider);
    agent_store.save(&agent)?;
    observer.info(&format!("Agent '{}' created.", name));
    Ok(())
}

/// Edits an agent by prompting for its fields, keeping the current value when
/// the input is blank (REPL only).
fn edit_agent(name: &str, observer: &mut dyn ChatObserver) -> Result<()> {
    let agent_store = AgentStore::open()?;
    let mut agent = match agent_store.get(name)? {
        Some(agent) => agent,
        None => {
            observer.warning(&format!("Agent '{}' not found.", name));
            return Ok(());
        }
    };

    let system_prompt = prompt_agent_field("System prompt", &agent.system_prompt)?;
    if system_prompt.is_empty() {
        observer.error("Agent not updated: the system prompt must not be empty.");
        return Ok(());
    }
    let description = prompt_agent_field("Description", &agent.description)?;
    let model = prompt_agent_field(
        "Preferred model ('-' to clear)",
        agent.model.as_deref().unwrap_or(""),
    )?;
    let provider = prompt_agent_field(
        "Preferred provider ('-' to clear)",
        agent.provider.as_deref().unwrap_or(""),
    )?;

    agent.system_prompt = system_prompt;
    agent.description = description;
    agent.model = optional_field(&model);
    agent.provider = optional_field(&provider);
    agent_store.save(&agent)?;
    observer.info(&format!("Agent '{}' updated.", name));
    Ok(())
}

/// Formats a model's context window for a listing, or an empty string when the
/// provider does not advertise one.
pub(crate) fn window_suffix(window: Option<usize>) -> String {
    match window {
        Some(tokens) => format!(" ({} tokens)", tokens),
        None => String::new(),
    }
}

/// Prompts for a new provider's details and saves them to
/// `~/.agents/config.json`. Returns `None` when the user cancels with a blank
/// name or base URL.
fn prompt_new_provider(
    observer: &mut dyn ChatObserver,
) -> Result<Option<(String, String, String)>> {
    let name = prompt("Input provider name (blank to cancel): ")?;
    if name.is_empty() {
        return Ok(None);
    }
    let base_url = prompt("Input base url: ")?;
    if base_url.is_empty() {
        return Ok(None);
    }
    let api_key = prompt("Input api key (blank for none): ")?;
    let saved_path = save_provider_config(&name, &base_url, &api_key)
        .map_err(|error| anyhow::anyhow!("{}", error))?;
    observer.info(&format!(
        "Saved provider '{}' to {}.",
        name,
        saved_path.display()
    ));
    Ok(Some((name, base_url, api_key)))
}

/// Shows the saved providers and lets the user pick one or add a new one.
/// Returns the provider's name, base URL, and API key.
fn choose_provider_for_session(
    cfg: &AgentsConfig,
    observer: &mut dyn ChatObserver,
) -> Result<Option<(String, String, String)>> {
    if cfg.is_empty() {
        observer.info("No saved providers found. Please enter provider details:");
        return prompt_new_provider(observer);
    }

    // HashMap order is unspecified; sort so the indices stay stable across runs.
    let mut providers: Vec<(&String, &crate::config::ProviderConfig)> = cfg.iter().collect();
    providers.sort_by(|left, right| left.0.cmp(right.0));

    observer.info("Available providers:");
    for (index, (name, _)) in providers.iter().enumerate() {
        observer.info(&format!("  [{}] {}", index, name));
    }
    observer.info("  [N] Add another provider");

    let choice = prompt("\nChoose an option (index or 'N' for new, blank to cancel): ")?;
    if choice.is_empty() {
        return Ok(None);
    }
    if choice.eq_ignore_ascii_case("n") || choice.eq_ignore_ascii_case("new") {
        return prompt_new_provider(observer);
    }

    let index: usize = match choice.parse() {
        Ok(index) => index,
        Err(_) => {
            observer.error(&format!("Invalid provider option '{}'.", choice));
            return Ok(None);
        }
    };
    let Some((name, provider)) = providers.get(index) else {
        observer.error(&format!("Invalid provider index {}.", index));
        return Ok(None);
    };
    Ok(Some((
        (*name).clone(),
        provider.base_url.clone(),
        provider.key.clone(),
    )))
}

/// Fetches a provider's models, reporting failures through the observer.
/// Returns `None` when the request fails or the provider reports no models.
async fn fetch_provider_models(
    client: &Client,
    provider: &str,
    base_url: &str,
    api_key: &str,
    observer: &mut dyn ChatObserver,
) -> Option<Vec<(String, Option<usize>)>> {
    match fetch_models_timeout(client, base_url, api_key).await {
        Ok(response) if response.data.is_empty() => {
            observer.warning(&format!("Provider '{}' reports no models.", provider));
            None
        }
        Ok(response) => Some(
            response
                .data
                .into_iter()
                .map(|model| {
                    let window = model.context_window();
                    (model.id, window)
                })
                .collect(),
        ),
        Err(error) => {
            observer.error(&format!(
                "Could not fetch models for provider '{}': {}",
                provider, error
            ));
            None
        }
    }
}

/// Handles `/provider`: shows the saved providers, can add one, fetches the
/// chosen provider's models, and starts a new session with the selected
/// provider/model. A new session is used because the persisted session row
/// carries its provider and model (the same rule `/agents` follows).
#[allow(clippy::too_many_arguments)]
async fn handle_provider_command(
    client: &Client,
    session: &mut Session,
    api_key: &mut String,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    observer: &mut dyn ChatObserver,
) -> Result<()> {
    let cfg = load_config().map_err(|error| anyhow::anyhow!("{}", error))?;
    let Some((provider, base_url, new_key)) = choose_provider_for_session(&cfg, observer)? else {
        return Ok(());
    };
    let Some(models) = fetch_provider_models(client, &provider, &base_url, &new_key, observer).await
    else {
        return Ok(());
    };

    observer.info(&format!("Available models for provider '{}':", provider));
    for (index, (model, window)) in models.iter().enumerate() {
        observer.info(&format!(
            "  [{}] {}{}",
            index,
            model,
            window_suffix(*window)
        ));
    }

    let choice = prompt("\nChoose model index to chat (default 0): ")?;
    let index: usize = choice.parse().unwrap_or(0);
    let Some((model, context_window)) = models.get(index).cloned() else {
        observer.error(&format!("Invalid model index {}.", index));
        return Ok(());
    };

    let new_session = store.create_session(NewSession {
        provider: &provider,
        base_url: &base_url,
        model: &model,
        cwd: &session.cwd,
        system_prompt: &session.system_prompt,
        options_json: &options.to_json(),
        context_window: context_window.map_or(0, |window| window as i64),
        // Keep the current tool policy across the switch.
        permissions: &session.permissions,
        ..NewSession::default()
    })?;
    *api_key = new_key;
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
    observer.info(&format!(
        "Switched to provider '{}', model '{}' (new session {}).",
        session.provider,
        session.model,
        short_session_id(&session.id)
    ));
    Ok(())
}

/// Handles `/models`: lists the current session provider's models.
async fn list_models_command(
    client: &Client,
    session: &Session,
    api_key: &str,
    observer: &mut dyn ChatObserver,
) {
    let Some(models) =
        fetch_provider_models(client, &session.provider, &session.base_url, api_key, observer).await
    else {
        return;
    };

    observer.info(&format!(
        "Available models for provider '{}':",
        session.provider
    ));
    for (index, (model, window)) in models.iter().enumerate() {
        observer.info(&format!(
            "  [{}] {}{}",
            index,
            model,
            window_suffix(*window)
        ));
    }
}

/// Sends a code-review request for `target` (defaults to the current directory)
/// to the model, appending the review as a user turn. Files are read with
/// `expand_with_installed_agents` so they are attached exactly like `@path` content.
async fn review_code(
    client: &Client,
    session: &mut Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    target: Option<&str>,
    observer: &mut dyn ChatObserver,
    approver: &mut dyn Approver,
    cancel: &CancelToken,
) -> Result<()> {
    let target = target.unwrap_or(".");
    let cwd = std::env::current_dir()
        .map(|d| d.to_string_lossy().to_string())
        .unwrap_or_else(|_| ".".to_string());

    // Read the target files using the same mention-resolution machinery that
    // @path uses, so large/binary files are handled consistently.
    let expanded = expand_with_installed_agents(target, std::path::Path::new(&cwd));
    for warning in &expanded.warnings {
        observer.warning(warning);
    }

    // If no files could be attached at all, the expanded text is just the raw
    // path; review that path directly so the model can report the problem.
    let file_block = if expanded.text == target {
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

    history.push(ChatMessage {
        role: "user".to_string(),
        content: Some(review_prompt.clone()),
        tool_call_id: None,
        tool_calls: None,
    });
    store.append_message(&session.id, *next_seq, &NewMessage::user(&review_prompt))?;
    *next_seq += 1;

    run_turn(
        client,
        session,
        api_key,
        options,
        history,
        next_seq,
        store,
        observer,
        approver,
        &Steering::default(),
        cancel,
    )
    .await
    .map(|_| ())
}

/// Checks if an error is a transient network error (DNS, Connect, Temporary failure) that deserves a retry with backoff.
fn is_transient_error(error: &dyn std::error::Error) -> bool {
    let msg = error.to_string().to_lowercase();
    // DNS resolution failures
    msg.contains("temporary failure in name resolution")
        || msg.contains("no such host")
        || msg.contains("timed out")
        || msg.contains("connection timed out")
        || msg.contains("dns error")
        // Connection-related transient errors
        || msg.contains("connection reset")
        || msg.contains("connection refused")
        || msg.contains("broken pipe")
        // Temporary/Throttling errors
        || msg.contains("temporary failure")
        || msg.contains("try again")
        || msg.contains("overloaded")
        || msg.contains("service unavailable")
        || msg.contains("503")
        || msg.contains("504")
}

/// Runs one chat turn with 3 attempts of exponential backoff for transient errors.
/// The first attempt has no delay, the second waits RETRY_BASE_MS, and the third
/// waits RETRY_BASE_MS * 2 (max RETRY_MAX_MS).
pub async fn run_turn_with_retry(
    client: &Client,
    session: &mut Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    observer: &mut dyn ChatObserver,
    approver: &mut dyn Approver,
    steering: &Steering,
    cancel: &CancelToken,
) -> Result<(), String> {
    let mut attempt = 0;

    loop {
        attempt += 1;

        // Run the turn
        match run_once_with(
            client,
            session,
            api_key,
            options,
            history,
            next_seq,
            store,
            "",
            observer,
            approver,
            steering,
            cancel,
        )
        .await
        {
            Ok(()) => return Ok(()),
            Err(error) => {
                let error_str = error.to_string();
                if !is_transient_error(&*error) || attempt >= 3 {
                    // Not a transient error, or we've exhausted retries
                    return Err(error_str);
                }
            }
        }

        // Apply backoff delay before retry (skip delay on first attempt)
        if attempt < 3 {
            let backoff = match attempt {
                1 => RETRY_BASE_MS,
                2 => RETRY_BASE_MS * 2,
                _ => RETRY_MAX_MS,
            };
            let delay_ms = backoff.min(RETRY_MAX_MS);
            observer.info(&format!(
                "Transient error on attempt {}; retrying in {}ms (attempt {}/3)",
                attempt - 1, delay_ms, attempt
            ));
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        }
    }
}

/// Initializes project instructions by writing an  file in the
/// current working directory with a template for coding agents. instructions by writing an `AGENTS.md` file in the
/// current working directory with a template for coding agents.
pub(crate) fn init_project() -> Result<PathBuf> {
    let cwd = std::env::current_dir()?;
    let path = cwd.join("AGENTS.md");

    if path.exists() {
        return Err(anyhow::anyhow!(
            "{} already exists; refusing to overwrite",
            path.display()
        ));
    }

    let template = r#"# AGENTS.md

Instructions for coding agents working in this project. Edit this file to
describe the project's conventions, commands, and expectations.

## Role

You are a helpful coding assistant working on this project. You have access
to tools for reading, writing, and editing files and running commands. Use
the tools when they help answer the user's request.

## Planning

For multi-step tasks, create a TODO list with `todo_add`, review it with
`todo_list`, and mark items completed with `todo_toggle` as you finish them.

## Guidelines

- Read files before editing them; do not assume you know their contents.
- Prefer small, targeted edits over large rewrites.
- Run tests after making changes, and report any failures.
- Explain your reasoning briefly; do not dump raw tool output unless asked.
- If a task is ambiguous, ask clarifying questions instead of guessing.
"#;

    fs::write(&path, template)?;
    Ok(path)
}
