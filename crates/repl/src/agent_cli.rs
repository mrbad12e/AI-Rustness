use super::*;

/// The rules an activated agent runs under in this session.
///
/// The agent's own rules are bounded by the session's current rules, the same
/// way a delegated child is bounded: activating a persona cannot drop the
/// session's existing denies, and `bounded_rules` carries the launch-directory
/// path scope in front of the blanket `/**` deny so relative patterns still
/// match the resolved absolute paths `chat::run_turn` checks.
///
/// Two cases stay outside that composition:
///
/// - An empty agent rule list means "no restrictions" (the empty-policy trap),
///   not "inherit the session's rules".
/// - A session whose own rules cannot read its launch directory is a snapshot
///   saved by an older activation (the blanket `/**` deny without the absolute
///   cwd grant). Bounding against it would propagate that deny to the new
///   persona and every child it delegates to, so the launch-directory scope
///   comes from the default profile instead.
fn activation_rules(agent: &agents::Agent, session: &Session) -> Vec<permissions::Rule> {
    if agent.permissions.is_empty() {
        return Vec::new();
    }
    if session.permissions.is_empty() {
        return agent.permissions.clone();
    }
    let parent = if workspace_readable(&session.permissions, &session.cwd) {
        session.permissions.clone()
    } else {
        permissions::default_session_rules(&session.cwd)
    };
    permissions::bounded_rules(&parent, &agent.permissions, &session.cwd)
}

fn workspace_readable(rules: &[permissions::Rule], cwd: &str) -> bool {
    if cwd.is_empty() {
        return true;
    }
    let policy = permissions::Policy::new().with_rules(rules.to_vec());
    let probe = permissions::Action::read_file(format!("{}/probe", cwd.trim_end_matches('/')));
    policy
        .allows(&probe)
        .map(|verdict| verdict == permissions::Verdict::Allowed)
        .unwrap_or(false)
}

/// Applies an activated agent to the current session. Returns `false` when the
/// agent could not be applied (for example it does not exist).
///
/// The agent's system prompt replaces the session's system prompt (both in
/// memory and in the database). If the agent specifies a different model or
/// provider, a new session is created with those settings and the agent prompt
/// so the next request uses them.
#[allow(clippy::too_many_arguments)]
pub fn activate_agent(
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
    let project_root = std::path::Path::new(&current_session.cwd);
    let global_store = AgentStore::open()?;
    let agent = match AgentStore::resolve(project_root, &global_store, agent_name)? {
        Some((agent, _scope)) => agent,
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
    let rules = activation_rules(&agent, current_session);

    if provider_changed || model_changed {
        // A dialect switch follows the provider: an agent that names a provider
        // speaking a different protocol must be spoken to in that protocol, and a
        // model-only change keeps the current one.
        let (base_url, new_key, dialect) = if provider_changed {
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
            (
                provider.base_url.clone(),
                Some(provider.key.clone()),
                provider.dialect(),
            )
        } else {
            (
                current_session.base_url.clone(),
                None,
                chat::Dialect::parse(&current_session.dialect),
            )
        };

        let new_session = store.create_session(NewSession {
            provider: &target_provider,
            base_url: &base_url,
            model: &target_model,
            dialect: dialect.as_str(),
            cwd: &current_session.cwd,
            system_prompt: &agent.system_prompt,
            options_json: &options.to_json(),
            // The old window belongs to a different model/provider.
            context_window: 0,
            // The agent's rules, bounded by the session's and scoped to cwd.
            permissions: &rules,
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
        // Activation replaced the session; stop the session being left's active
        // background jobs once the replacement exists.
        tools::clear_background_session(&current_session.id);
        *current_session = new_session;
        let (launch_dir, global_instructions, memory, handoff) = crate::prompt_parts(store);
        *history = initial_history(
            current_session,
            &chat::PromptParts {
                launch_dir: &launch_dir,
                global_instructions: &global_instructions,
                memory: &memory,
                handoff: &handoff,
            },
        );
        *next_seq = 1;
        return Ok(true);
    }

    store.update_system_prompt(&current_session.id, &agent.system_prompt)?;
    current_session.system_prompt = agent.system_prompt.clone();
    // The agent also defines the tool policy, bounded by the session's rules;
    // an empty agent list means it places no restrictions on the session.
    store.update_permissions(&current_session.id, &rules)?;
    current_session.permissions = rules.clone();
    // Rebuild the system message rather than overwriting it with the bare prompt:
    // the generated launch-directory and memory sections must survive an agent
    // activation.
    let (launch_dir, global_instructions, memory, handoff) = crate::prompt_parts(store);
    let parts = chat::PromptParts {
        launch_dir: &launch_dir,
        global_instructions: &global_instructions,
        memory: &memory,
        handoff: &handoff,
    };
    if let Some(first) = history.first_mut()
        && first.is_system()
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
pub(super) fn prompt_agent_field(label: &str, default: &str) -> Result<String> {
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

pub(super) fn optional_field(value: &str) -> Option<String> {
    if value.is_empty() || value == "-" {
        None
    } else {
        Some(value.to_string())
    }
}

/// Creates an agent by prompting for its fields (REPL only; the TUI has no
/// form yet).
pub(super) fn add_agent(name: &str, observer: &mut dyn ChatObserver) -> Result<()> {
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
pub(super) fn edit_agent(name: &str, observer: &mut dyn ChatObserver) -> Result<()> {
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
pub fn window_suffix(window: Option<usize>) -> String {
    match window {
        Some(tokens) => format!(" ({} tokens)", tokens),
        None => String::new(),
    }
}
