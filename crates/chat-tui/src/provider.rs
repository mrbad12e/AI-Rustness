use super::*;

use tui::SessionChoice;

/// Interactive state for `/provider` in the TUI. The steps reuse the plain chat
/// input instead of adding another modal screen to the `tui` crate.
pub(super) enum ProviderFlow {
    /// Choose a saved provider by index, or `N` to add one.
    ///
    /// Each entry is `(name, base_url, key, dialect)`: the dialect rides along so
    /// the model step can write a session row in the right protocol. It has to be
    /// captured when the provider is *chosen*, not re-derived from the base URL at
    /// switch time, because a credentials file may pin a dialect that the URL alone
    /// would not imply.
    ChooseProvider(Vec<(String, String, String, chat::Dialect)>),
    AddName,
    AddBaseUrl {
        name: String,
    },
    AddDialect {
        name: String,
        base_url: String,
    },
    AddKey {
        name: String,
        base_url: String,
        dialect: chat::Dialect,
    },
    /// Choose a model from the selected provider's `/models` response.
    ChooseModel {
        provider: String,
        base_url: String,
        api_key: String,
        dialect: chat::Dialect,
        models: Vec<(String, Option<usize>)>,
    },
    /// The provider's `/models` request failed or returned nothing; ask for a
    /// model ID directly so a chat-only gateway can still be selected.
    EnterModel {
        provider: String,
        base_url: String,
        api_key: String,
        dialect: chat::Dialect,
    },
}

impl ProviderFlow {
    /// The model list step for `provider`, keeping the dialect it was chosen with.
    pub(super) fn choose_model(
        provider: &str,
        base_url: &str,
        api_key: &str,
        dialect: chat::Dialect,
        models: Vec<(String, Option<usize>)>,
    ) -> Self {
        ProviderFlow::ChooseModel {
            provider: provider.to_string(),
            base_url: base_url.to_string(),
            api_key: api_key.to_string(),
            dialect,
            models,
        }
    }
}

/// Internal picker id for the add-provider row.
const NEW_PROVIDER: &str = "\0new-provider";

/// Starts `/provider`: opens a keyboard-navigable list of saved providers.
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
            "No saved providers found. Add one to continue.".to_string(),
        ));
        return Ok(Some(ProviderFlow::AddName));
    }

    // HashMap order is unspecified; sort so keyboard order stays stable.
    let mut providers: Vec<(String, String, String, chat::Dialect)> = cfg
        .into_iter()
        .map(|(name, provider)| {
            let dialect = provider.dialect();
            (name, provider.base_url, provider.key, dialect)
        })
        .collect();
    providers.sort_by(|left, right| left.0.cmp(&right.0));

    let mut items: Vec<SessionChoice> = providers
        .iter()
        .map(|(name, _, _, dialect)| SessionChoice {
            id: name.clone(),
            title: name.clone(),
            detail: dialect.label().to_string(),
        })
        .collect();
    items.push(SessionChoice {
        id: NEW_PROVIDER.to_string(),
        title: "Add a new provider".to_string(),
        detail: String::new(),
    });
    app.open_providers(items);
    Ok(Some(ProviderFlow::ChooseProvider(providers)))
}

impl ChatSession<'_> {
    /// Handles a provider or provider-model popup selection. The popup has already
    /// consumed the key, so the selected id is converted into the same flow step
    /// used by the old line-based implementation.
    pub(super) async fn advance_provider_picker(
        &mut self,
        flow: ProviderFlow,
        selected: &str,
        client: &Client,
    ) -> Result<Option<ProviderFlow>> {
        self.app.close_picker();
        match flow {
            ProviderFlow::ChooseProvider(providers) => {
                if selected == NEW_PROVIDER {
                    self.info("Provider name (type 'cancel' to abort):".to_string());
                    Ok(Some(ProviderFlow::AddName))
                } else if let Some(index) = providers.iter().position(|(name, ..)| name == selected)
                {
                    self.advance_provider_flow(
                        ProviderFlow::ChooseProvider(providers),
                        &index.to_string(),
                        client,
                    )
                    .await
                } else {
                    Ok(None)
                }
            }
            ProviderFlow::ChooseModel {
                provider,
                base_url,
                api_key,
                dialect,
                models,
            } => {
                if let Some(index) = models.iter().position(|(model, ..)| model == selected) {
                    self.advance_provider_flow(
                        ProviderFlow::ChooseModel {
                            provider,
                            base_url,
                            api_key,
                            dialect,
                            models,
                        },
                        &index.to_string(),
                        client,
                    )
                    .await
                } else {
                    Ok(None)
                }
            }
            other => Ok(Some(other)),
        }
    }

    /// Consumes one line of input for the active `/provider` flow.
    pub(super) async fn advance_provider_flow(
        &mut self,
        flow: ProviderFlow,
        input: &str,
        client: &Client,
    ) -> Result<Option<ProviderFlow>> {
        let text = input.trim();

        if !matches!(&flow, ProviderFlow::EnterModel { .. })
            && (text.eq_ignore_ascii_case("cancel") || text == "/cancel")
        {
            self.info("Provider selection cancelled.".to_string());
            return Ok(None);
        }

        // An empty API key is valid; every other step cancels on a blank line.
        if text.is_empty() && !matches!(&flow, ProviderFlow::AddKey { .. }) {
            self.info("Provider selection cancelled.".to_string());
            return Ok(None);
        }

        match flow {
            ProviderFlow::ChooseProvider(providers) => {
                if text.eq_ignore_ascii_case("n") || text.eq_ignore_ascii_case("new") {
                    self.info("Provider name (type 'cancel' to abort):".to_string());
                    return Ok(Some(ProviderFlow::AddName));
                }

                match text.parse::<usize>() {
                    Ok(index) => match providers.get(index) {
                        Some((name, base_url, key, dialect)) => {
                            fetch_models_flow(client, name, base_url, key, *dialect, self.app())
                                .await
                        }
                        None => {
                            self.error(format!("Invalid provider index {}.", index));
                            Ok(Some(ProviderFlow::ChooseProvider(providers)))
                        }
                    },
                    Err(_) => {
                        self.error(format!("Invalid option '{}'; enter an index or N.", text));
                        Ok(Some(ProviderFlow::ChooseProvider(providers)))
                    }
                }
            }
            ProviderFlow::AddName => {
                self.info(format!("Base URL for provider '{}':", text));
                Ok(Some(ProviderFlow::AddBaseUrl {
                    name: text.to_string(),
                }))
            }
            ProviderFlow::AddBaseUrl { name } => {
                self.info(format!(
                    "Adapter for '{}' (0 OpenAI-compatible, 1 OpenAI Responses, 2 Anthropic, 3 Gemini):",
                    name
                ));
                Ok(Some(ProviderFlow::AddDialect {
                    name,
                    base_url: text.to_string(),
                }))
            }
            ProviderFlow::AddDialect { name, base_url } => {
                let dialect = match text {
                    "0" => chat::Dialect::OpenAi,
                    "1" => chat::Dialect::Responses,
                    "2" => chat::Dialect::Anthropic,
                    "3" => chat::Dialect::Gemini,
                    _ => {
                        self.error("Invalid adapter choice; enter 0, 1, 2 or 3.".to_string());
                        self.info("Adapter (0 OpenAI-compatible, 1 OpenAI Responses, 2 Anthropic, 3 Gemini):".to_string());
                        return Ok(Some(ProviderFlow::AddDialect { name, base_url }));
                    }
                };
                self.info(format!(
                    "API key for provider '{}' ('-' for none, 'cancel' to abort):",
                    name
                ));
                Ok(Some(ProviderFlow::AddKey {
                    name,
                    base_url,
                    dialect,
                }))
            }
            ProviderFlow::AddKey {
                name,
                base_url,
                dialect,
            } => {
                let key = if text == "-" { "" } else { text };
                match crate::config::save_provider_config_as(&name, &base_url, key, Some(dialect)) {
                    Ok(path) => {
                        self.info(format!("Saved provider '{}' to {}.", name, path.display()))
                    }
                    Err(error) => {
                        self.error(format!("Could not save provider '{}': {}", name, error));
                        return Ok(None);
                    }
                }
                // A provider written just now records its own dialect; reading it back
                // rather than inferring twice keeps one authority for the decision.
                let dialect = crate::config::load_config()
                    .ok()
                    .and_then(|config| config.get(&name).map(|provider| provider.dialect()))
                    .unwrap_or_else(|| chat::Dialect::infer(&base_url));
                fetch_models_flow(client, &name, &base_url, key, dialect, self.app()).await
            }
            ProviderFlow::ChooseModel {
                provider,
                base_url,
                api_key: key,
                dialect,
                models,
            } => {
                let index: usize = text.parse().unwrap_or(0);
                let Some((model, context_window)) = models.get(index).cloned() else {
                    self.error(format!("Invalid model index {}.", index));
                    return Ok(Some(ProviderFlow::ChooseModel {
                        provider,
                        base_url,
                        api_key: key,
                        dialect,
                        models,
                    }));
                };

                self.adopt_provider_model(
                    &provider,
                    &base_url,
                    dialect,
                    &model,
                    context_window,
                    key,
                )?;
                self.info(format!(
                    "Switched to provider '{}' ({}), model '{}' (session {}).",
                    self.session.provider,
                    chat::Dialect::parse(&self.session.dialect).label(),
                    self.session.model,
                    crate::short_session_id(&self.session.id)
                ));
                Ok(None)
            }
            ProviderFlow::EnterModel {
                provider,
                base_url,
                api_key: key,
                dialect,
            } => {
                self.adopt_provider_model(&provider, &base_url, dialect, text, None, key)?;
                self.info(format!(
                    "Switched to provider '{}' ({}), model '{}' (session {}).",
                    self.session.provider,
                    chat::Dialect::parse(&self.session.dialect).label(),
                    self.session.model,
                    crate::short_session_id(&self.session.id)
                ));
                Ok(None)
            }
        }
    }
}

/// Fetches a provider's models and starts the model-selection step.
///
/// `dialect` is carried into the flow rather than re-derived later: the model step
/// updates the session row, and that row is the authority on which protocol the
/// endpoint is spoken in.
pub(super) async fn fetch_models_flow(
    client: &Client,
    provider: &str,
    base_url: &str,
    api_key: &str,
    dialect: chat::Dialect,
    app: &mut App,
) -> Result<Option<ProviderFlow>> {
    match fetch_models_timeout(client, base_url, api_key, dialect).await {
        Ok(response) if response.data.is_empty() => {
            app.apply(Update::Warning(format!(
                "Provider '{}' reports no models.",
                provider
            )));
            app.apply(Update::Info(
                "Enter a model ID (Enter to submit, Esc to cancel):".to_string(),
            ));
            app.set_provider_model_input(true);
            Ok(Some(ProviderFlow::EnterModel {
                provider: provider.to_string(),
                base_url: base_url.to_string(),
                api_key: api_key.to_string(),
                dialect,
            }))
        }
        Ok(response) => {
            let models: Vec<(String, Option<usize>)> = response
                .data
                .into_iter()
                .map(|model| {
                    let window = model.context_window();
                    (model.id, window)
                })
                .collect();
            let items = models
                .iter()
                .map(|(model, window)| SessionChoice {
                    id: model.clone(),
                    title: model.clone(),
                    detail: window_suffix(*window),
                })
                .collect();
            app.open_provider_models(items);
            Ok(Some(ProviderFlow::choose_model(
                provider, base_url, api_key, dialect, models,
            )))
        }
        Err(error) => {
            app.apply(Update::Error(format!(
                "Could not fetch models for provider '{}': {}",
                provider, error
            )));
            app.apply(Update::Info(
                "Enter a model ID (Enter to submit, Esc to cancel):".to_string(),
            ));
            app.set_provider_model_input(true);
            Ok(Some(ProviderFlow::EnterModel {
                provider: provider.to_string(),
                base_url: base_url.to_string(),
                api_key: api_key.to_string(),
                dialect,
            }))
        }
    }
}

/// Opens the model picker for the current session's provider, returning the
/// fetched `(model, context window)` list so a pick can map the chosen name
/// back to its context window.
pub(super) async fn show_models_picker(
    client: &Client,
    provider: &str,
    base_url: &str,
    api_key: &str,
    dialect: chat::Dialect,
    app: &mut App,
) -> Vec<(String, Option<usize>)> {
    match fetch_models_timeout(client, base_url, api_key, dialect).await {
        Ok(response) if response.data.is_empty() => {
            app.apply(Update::Warning(format!(
                "Provider '{}' reports no models.",
                provider
            )));
            Vec::new()
        }
        Ok(response) => {
            let models: Vec<(String, Option<usize>)> = response
                .data
                .into_iter()
                .map(|model| {
                    let window = model.context_window();
                    (model.id, window)
                })
                .collect();
            let items = models
                .iter()
                .map(|(model, window)| SessionChoice {
                    id: model.clone(),
                    title: model.clone(),
                    detail: window_suffix(*window),
                })
                .collect();
            app.apply(Update::Models(items));
            models
        }
        Err(error) => {
            app.apply(Update::Error(format!(
                "Could not fetch models for provider '{}': {}",
                provider, error
            )));
            Vec::new()
        }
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
