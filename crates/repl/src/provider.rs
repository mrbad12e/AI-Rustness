use super::*;

/// Prompts for a new provider's details and saves them to
/// `~/.agents/config.json`. Returns `None` when the user cancels with a blank
/// name or base URL.
pub(super) fn prompt_new_provider(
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
pub(super) fn choose_provider_for_session(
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
pub(super) async fn fetch_provider_models(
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
pub(super) async fn handle_provider_command(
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
    observer.info(&format!(
        "Switched to provider '{}', model '{}' (new session {}).",
        session.provider,
        session.model,
        short_session_id(&session.id)
    ));
    Ok(())
}

/// Handles `/models`: lists the current session provider's models.
pub(super) async fn list_models_command(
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

