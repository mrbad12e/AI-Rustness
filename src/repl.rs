//! Interactive REPL: reads prompts, dispatches slash commands, and drives one
//! chat turn at a time. All conversation logic lives in the `chat` crate.

use agents::{Agent, AgentStore};
use anyhow::Result;
use chat::{ChatMessage, ChatObserver, PrintObserver, SessionOptions, initial_history, run_turn};
use commands::{Handled, handle, is_command, is_exit, print_history};
use reqwest::Client;
use store::{NewMessage, NewSession, Session, Store};

use crate::config::AgentsConfig;
use crate::mentions::expand_mentions;
use crate::prompt::prompt;

fn short_session_id(id: &str) -> &str {
    id.get(..16).unwrap_or(id)
}

/// Appends one user message and runs the tool loop with plain stdout output.
/// Shared by the REPL and the `--prompt` one-shot mode.
#[allow(clippy::too_many_arguments)]
pub async fn run_once(
    client: &Client,
    session: &Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    text: &str,
) -> Result<()> {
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
    )
    .await
}

/// Same as [`run_once`], but reports output through a custom observer (used by
/// the TUI so nothing writes to stdout behind the alternate screen).
#[allow(clippy::too_many_arguments)]
pub async fn run_once_with(
    client: &Client,
    session: &Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    text: &str,
    observer: &mut dyn ChatObserver,
) -> Result<()> {
    let expanded = expand_mentions(text);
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
        client, session, api_key, options, history, next_seq, store, observer,
    )
    .await
}

/// Replaces older turns with a model-written summary so the next request fits
/// the context window. The store keeps the raw rows; only the compaction point
/// and summary are persisted, and the summary is replayed on resume.
#[allow(clippy::too_many_arguments)]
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
    let outcome = match context::compact(
        history,
        context::DEFAULT_KEEP_RECENT,
        |messages| async move { chat::complete(client, session, api_key, &messages).await },
    )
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
        let user_msg = prompt("\nYou: ")?;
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
                        // A fresh session has no active agent, so it starts unrestricted.
                        permissions: &[],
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
                    history = initial_history(&current_session);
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
            }
            continue;
        }

        run_once(
            client,
            &current_session,
            api_key.as_str(),
            &options,
            &mut history,
            &mut next_seq,
            store,
            &user_msg,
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
        *history = initial_history(current_session);
        *next_seq = 1;
        return Ok(true);
    }

    store.update_system_prompt(&current_session.id, &agent.system_prompt)?;
    current_session.system_prompt = agent.system_prompt.clone();
    // The agent also defines the tool policy; an empty rule list means the
    // agent places no restrictions on the session.
    store.update_permissions(&current_session.id, &agent.permissions)?;
    current_session.permissions = agent.permissions.clone();
    if let Some(first) = history.first_mut()
        && first.role == "system"
    {
        first.content = Some(current_session.system_prompt.clone());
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
