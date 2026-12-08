use super::*;

/// Interactive state for `/provider` in the TUI. The steps reuse the plain chat
/// input instead of adding another modal screen to the `tui` crate.
pub(super) enum ProviderFlow {
    /// Choose a saved provider by index, or `N` to add one.
    ChooseProvider(Vec<(String, String, String)>),
    AddName,
    AddBaseUrl { name: String },
    AddKey { name: String, base_url: String },
    /// Choose a model from the selected provider's `/models` response.
    ChooseModel {
        provider: String,
        base_url: String,
        api_key: String,
        models: Vec<(String, Option<usize>)>,
    },
}

/// Starts `/provider`: lists the saved providers, or prompts for the first one.
pub(super) fn start_provider_flow(app: &mut App) -> Result<Option<ProviderFlow>> {
    let cfg = match crate::config::load_config() {
        Ok(cfg) => cfg,
        Err(error) => {
            app.apply(Update::Error(format!(
                "Could not load ~/.agents/config.json: {}",
                error
            )));
            return Ok(None);
        }
    };

    if cfg.is_empty() {
        app.apply(Update::Info(
            "No saved providers found. Provider name (type 'cancel' to abort):".to_string(),
        ));
        return Ok(Some(ProviderFlow::AddName));
    }

    // HashMap order is unspecified; sort so indices stay stable.
    let mut providers: Vec<(String, String, String)> = cfg
        .into_iter()
        .map(|(name, provider)| (name, provider.base_url, provider.key))
        .collect();
    providers.sort_by(|left, right| left.0.cmp(&right.0));

    let mut text = String::from("Available providers:\n");
    for (index, (name, _, _)) in providers.iter().enumerate() {
        text.push_str(&format!("  [{}] {}\n", index, name));
    }
    text.push_str("  [N] Add another provider\n\nType an index or N (type 'cancel' to abort):");
    app.apply(Update::Info(text));
    Ok(Some(ProviderFlow::ChooseProvider(providers)))
}

/// Consumes one line of input for the active `/provider` flow.
#[allow(clippy::too_many_arguments)]
pub(super) async fn advance_provider_flow(
    flow: ProviderFlow,
    input: &str,
    client: &Client,
    session: &mut Session,
    api_key: &mut String,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    app: &mut App,
) -> Result<Option<ProviderFlow>> {
    let text = input.trim();

    if text.eq_ignore_ascii_case("cancel") || text == "/cancel" {
        app.apply(Update::Info("Provider selection cancelled.".to_string()));
        return Ok(None);
    }

    // An empty API key is valid; every other step cancels on a blank line.
    if text.is_empty() && !matches!(&flow, ProviderFlow::AddKey { .. }) {
        app.apply(Update::Info("Provider selection cancelled.".to_string()));
        return Ok(None);
    }

    match flow {
        ProviderFlow::ChooseProvider(providers) => {
            if text.eq_ignore_ascii_case("n") || text.eq_ignore_ascii_case("new") {
                app.apply(Update::Info(
                    "Provider name (type 'cancel' to abort):".to_string(),
                ));
                return Ok(Some(ProviderFlow::AddName));
            }

            match text.parse::<usize>() {
                Ok(index) => match providers.get(index) {
                    Some((name, base_url, key)) => {
                        fetch_models_flow(client, name, base_url, key, app).await
                    }
                    None => {
                        app.apply(Update::Error(format!(
                            "Invalid provider index {}.",
                            index
                        )));
                        Ok(Some(ProviderFlow::ChooseProvider(providers)))
                    }
                },
                Err(_) => {
                    app.apply(Update::Error(format!(
                        "Invalid option '{}'; enter an index or N.",
                        text
                    )));
                    Ok(Some(ProviderFlow::ChooseProvider(providers)))
                }
            }
        }
        ProviderFlow::AddName => {
            app.apply(Update::Info(format!(
                "Base URL for provider '{}':",
                text
            )));
            Ok(Some(ProviderFlow::AddBaseUrl {
                name: text.to_string(),
            }))
        }
        ProviderFlow::AddBaseUrl { name } => {
            app.apply(Update::Info(format!(
                "API key for provider '{}' ('-' for none, 'cancel' to abort):",
                name
            )));
            Ok(Some(ProviderFlow::AddKey {
                name,
                base_url: text.to_string(),
            }))
        }
        ProviderFlow::AddKey { name, base_url } => {
            let key = if text == "-" { "" } else { text };
            match crate::config::save_provider_config(&name, &base_url, key) {
                Ok(path) => app.apply(Update::Info(format!(
                    "Saved provider '{}' to {}.",
                    name,
                    path.display()
                ))),
                Err(error) => {
                    app.apply(Update::Error(format!(
                        "Could not save provider '{}': {}",
                        name, error
                    )));
                    return Ok(None);
                }
            }
            fetch_models_flow(client, &name, &base_url, key, app).await
        }
        ProviderFlow::ChooseModel {
            provider,
            base_url,
            api_key: key,
            models,
        } => {
            let index: usize = text.parse().unwrap_or(0);
            let Some((model, context_window)) = models.get(index).cloned() else {
                app.apply(Update::Error(format!(
                    "Invalid model index {}.",
                    index
                )));
                return Ok(Some(ProviderFlow::ChooseModel {
                    provider,
                    base_url,
                    api_key: key,
                    models,
                }));
            };

            let new_session = store.create_session(store::NewSession {
                provider: &provider,
                base_url: &base_url,
                model: &model,
                cwd: &session.cwd,
                system_prompt: &session.system_prompt,
                options_json: &options.to_json(),
                context_window: context_window.map_or(0, |window| window as i64),
                // Keep the current tool policy across the switch.
                permissions: &session.permissions,
                ..store::NewSession::default()
            })?;
            *api_key = key;
            *session = new_session;
            let (launch_dir, memory, handoff) = crate::prompt_parts(store);
            *history = initial_history(
                session,
                &chat::PromptParts {
                    launch_dir: &launch_dir,
                    memory: &memory,
                    handoff: &handoff,
                },
            );
            *next_seq = 1;
            crate::remember_active(&session.provider, &session.base_url, &session.model);
            app.reset(session_title(session));
            app.set_thinking(options.thinking);
            app.set_stream(options.stream);
            seed_history(app, history);
            let _ = update_context_gauge(app, history, session_context_window(session));
            app.apply(Update::Info(format!(
                "Switched to provider '{}', model '{}' (new session {}).",
                session.provider,
                session.model,
                crate::short_session_id(&session.id)
            )));
            Ok(None)
        }
    }
}

/// Fetches a provider's models and starts the model-selection step.
pub(super) async fn fetch_models_flow(
    client: &Client,
    provider: &str,
    base_url: &str,
    api_key: &str,
    app: &mut App,
) -> Result<Option<ProviderFlow>> {
    match fetch_models_timeout(client, base_url, api_key).await {
        Ok(response) if response.data.is_empty() => {
            app.apply(Update::Warning(format!(
                "Provider '{}' reports no models.",
                provider
            )));
            Ok(None)
        }
        Ok(response) => {
            let mut text = format!("Available models for provider '{}':\n", provider);
            let mut models = Vec::with_capacity(response.data.len());
            for (index, model) in response.data.into_iter().enumerate() {
                let window = model.context_window();
                text.push_str(&format!(
                    "  [{}] {}{}\n",
                    index,
                    model.id,
                    window_suffix(window)
                ));
                models.push((model.id, window));
            }
            text.push_str("\nChoose model index to chat (default 0, 'cancel' to abort):");
            app.apply(Update::Info(text));
            Ok(Some(ProviderFlow::ChooseModel {
                provider: provider.to_string(),
                base_url: base_url.to_string(),
                api_key: api_key.to_string(),
                models,
            }))
        }
        Err(error) => {
            app.apply(Update::Error(format!(
                "Could not fetch models for provider '{}': {}",
                provider, error
            )));
            Ok(None)
        }
    }
}

/// Lists the current session provider's models without changing the session.
pub(super) async fn show_models_tui(client: &Client, session: &Session, api_key: &str, app: &mut App) {
    match fetch_models_timeout(client, &session.base_url, api_key).await {
        Ok(response) if response.data.is_empty() => app.apply(Update::Warning(format!(
            "Provider '{}' reports no models.",
            session.provider
        ))),
        Ok(response) => {
            let mut text = format!("Available models for provider '{}':\n", session.provider);
            for (index, model) in response.data.iter().enumerate() {
                text.push_str(&format!(
                    "  [{}] {}{}\n",
                    index,
                    model.id,
                    window_suffix(model.context_window())
                ));
            }
            app.apply(Update::Info(text));
        }
        Err(error) => app.apply(Update::Error(format!(
            "Could not fetch models for provider '{}': {}",
            session.provider, error
        ))),
    }
}

/// Lists all agents in the TUI via an info update.
pub(super) fn agent_store_list(app: &mut App) -> Result<()> {
    let agent_store = AgentStore::open()?;
    let agents = agent_store.list()?;
    if agents.is_empty() {
        app.apply(Update::Info(
            "No agents found. Create one with /agents add <name> in the REPL.".to_string(),
        ));
    } else {
        let mut text = "Agents:\n".to_string();
        for agent in &agents {
            let model = agent.model.as_deref().unwrap_or("-");
            let provider = agent.provider.as_deref().unwrap_or("-");
            text.push_str(&format!(
                "  {} — {} (model: {}, provider: {})\n",
                agent.name, agent.description, model, provider
            ));
        }
        app.apply(Update::Info(text));
    }
    Ok(())
}

/// Shows a single agent's details in the TUI via an info update.
pub(super) fn agent_store_show(name: &str, app: &mut App) -> Result<()> {
    let agent_store = AgentStore::open()?;
    match agent_store.get(name)? {
        Some(agent) => {
            let text = format!(
                "\n=== Agent: {} ===\nDescription: {}\nSystem prompt:\n{}\nModel: {}\nProvider: {}\nCreated: {}\nUpdated: {}",
                agent.name,
                agent.description,
                agent.system_prompt,
                agent.model.as_deref().unwrap_or("<keep current>"),
                agent.provider.as_deref().unwrap_or("<keep current>"),
                agent.created_at,
                agent.updated_at
            );
            app.apply(Update::Info(text));
        }
        None => app.apply(Update::Info(format!("Agent '{}' not found.", name))),
    }
    Ok(())
}

/// Saves a newly created agent definition, refusing to overwrite an existing
/// one (the REPL has the same rule: `/agents edit` changes an agent).
pub(super) fn agent_store_save(agent: &agents::Agent) -> Result<()> {
    let agent_store = AgentStore::open()?;
    if agent_store.get(&agent.name)?.is_some() {
        anyhow::bail!("an agent named '{}' already exists", agent.name);
    }
    agent_store.save(agent)
}

/// Returns whether an agent definition with this name already exists.
pub(super) fn agent_store_contains(name: &str) -> Result<bool> {
    Ok(AgentStore::open()?.get(name)?.is_some())
}

