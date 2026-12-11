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
    // The dialect comes from the credentials file, so a provider added or edited
    // there is honoured without a second place to set it.
    let dialect = cfg
        .get(&provider)
        .map(|provider| provider.dialect())
        .unwrap_or_else(|| chat::Dialect::infer(&base_url));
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
    switch_to_model(
        session,
        api_key,
        options,
        history,
        next_seq,
        store,
        &provider,
        &base_url,
        dialect,
        &model,
        context_window,
        new_key,
        observer,
    )
}

/// Starts a new session on `provider`/`model` carrying over this session's
/// working directory, prompt, options and tool policy, then adopts it.
///
/// A new session row is the switch mechanism because the persisted session
/// carries its provider and model (the same rule `/agents` follows), so
/// `/provider` and `/models` both build on it.
///
/// The **dialect** follows the endpoint: switching to a provider that speaks a
/// different protocol has to switch the wire with it, or the next turn sends an
/// OpenAI body to an Anthropic URL. `switch_to_model` therefore takes the dialect
/// rather than inheriting the old one.
#[allow(clippy::too_many_arguments)]
pub(super) fn switch_to_model(
    session: &mut Session,
    api_key: &mut String,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    provider: &str,
    base_url: &str,
    dialect: chat::Dialect,
    model: &str,
    context_window: Option<usize>,
    new_key: String,
    observer: &mut dyn ChatObserver,
) -> Result<()> {
    let new_session = store.create_session(NewSession {
        provider,
        base_url,
        model,
        dialect: dialect.as_str(),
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
        "Switched to provider '{}' ({}, model '{}'; new session {}).",
        session.provider,
        chat::Dialect::parse(&session.dialect).label(),
        session.model,
        short_session_id(&session.id)
    ));
    Ok(())
}

/// Renders one page of the model listing with indices local to the page.
fn print_models_page(
    observer: &mut dyn ChatObserver,
    provider: &str,
    models: &[(String, Option<usize>)],
    page: usize,
    pages: usize,
) {
    observer.info(&format!(
        "Available models for provider '{}' (page {} of {}):",
        provider,
        page + 1,
        pages
    ));
    for (index, (model, window)) in models.iter().enumerate() {
        observer.info(&format!(
            "  [{}] {}{}",
            index,
            model,
            window_suffix(*window)
        ));
    }
    observer.info(&format!(
        "Choose a model 0-{}, 'n'/'p' to change page, blank or 'q' to cancel:",
        models.len().saturating_sub(1)
    ));
}

/// Handles `/models`: pages the current session provider's models
/// ([`MODELS_PER_PAGE`] per page) and switches the session to the model the
/// user picks, staying on the current provider.
#[allow(clippy::too_many_arguments)]
pub(super) async fn list_models_command(
    client: &Client,
    session: &mut Session,
    api_key: &mut String,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    observer: &mut dyn ChatObserver,
) -> Result<()> {
    let Some(models) = fetch_provider_models(
        client,
        &session.provider,
        &session.base_url,
        api_key,
        observer,
    )
    .await
    else {
        return Ok(());
    };

    let mut page = 0usize;
    loop {
        let (listed, pages) = models_page(&models, page);
        print_models_page(observer, &session.provider, listed, page, pages);
        let choice = prompt("\n> ")?;
        let choice = choice.trim();
        if choice.is_empty() || choice.eq_ignore_ascii_case("q") {
            observer.info("Model selection cancelled.");
            return Ok(());
        }
        if choice.eq_ignore_ascii_case("n") {
            page = (page + 1) % pages;
            continue;
        }
        if choice.eq_ignore_ascii_case("p") {
            page = (page + pages - 1) % pages;
            continue;
        }
        let index: usize = match choice.parse() {
            Ok(index) if index < listed.len() => index,
            _ => {
                observer.error(&format!("Invalid model option '{}'.", choice));
                continue;
            }
        };
        let (provider, base_url) = (session.provider.clone(), session.base_url.clone());
        // Staying on the same provider, so the dialect does not change: `/models`
        // only picks a model name.
        let dialect = chat::Dialect::parse(&session.dialect);
        let key = api_key.clone();
        let (model, context_window) = listed[index].clone();
        return switch_to_model(
            session,
            api_key,
            options,
            history,
            next_seq,
            store,
            &provider,
            &base_url,
            dialect,
            &model,
            context_window,
            key,
            observer,
        );
    }
}

