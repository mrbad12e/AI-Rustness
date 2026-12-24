use std::error::Error;
use std::time::Duration;

use app::config::{AgentsConfig, load_active, save_provider_config};
use app::models::fetch_models;
use app::prompt::prompt;
use chat::Dialect;
use reqwest::Client;

use crate::cli::Cli;

pub(super) struct NewTarget {
    pub(super) provider: String,
    pub(super) base_url: String,
    pub(super) api_key: String,
    pub(super) model: String,
    pub(super) context_window: Option<usize>,
    pub(super) dialect: Dialect,
}

struct ChosenModel {
    id: String,
    context_window: Option<usize>,
}

fn prompt_provider_details() -> Result<(String, String, String), Box<dyn Error>> {
    let provider_name = prompt("Input provider name:")?;
    let base_url = prompt("Input base url:")?;
    let api_key = prompt("Input api key:")?;
    Ok((provider_name, base_url, api_key))
}

fn choose_provider(cfg: &AgentsConfig) -> Result<(String, String, String), Box<dyn Error>> {
    if cfg.is_empty() {
        println!("No saved providers found. Please enter provider details:");
        let (provider_name, base_url, api_key) = prompt_provider_details()?;
        let saved_path = save_provider_config(&provider_name, &base_url, &api_key)?;
        println!("Saved config to {}", saved_path.display());
        return Ok((provider_name, base_url, api_key));
    }
    println!("\nAvailable providers:");
    for (idx, name) in cfg.keys().enumerate() {
        println!("[{}] {}", idx, name);
    }
    println!("[N] Add another provider");
    let choice = prompt("\nChoose an option (index or 'N' for new):")?;
    if choice.eq_ignore_ascii_case("n") || choice.eq_ignore_ascii_case("new") {
        let (provider_name, base_url, api_key) = prompt_provider_details()?;
        let saved_path = save_provider_config(&provider_name, &base_url, &api_key)?;
        println!("Saved config to {}", saved_path.display());
        Ok((provider_name, base_url, api_key))
    } else {
        let idx: usize = choice.parse().map_err(|_| "Invalid option")?;
        let (name, provider) = cfg.iter().nth(idx).ok_or("Invalid provider index")?;
        Ok((
            name.clone(),
            provider.base_url.clone(),
            provider.key.clone(),
        ))
    }
}

async fn choose_model(
    client: &Client,
    base_url: &str,
    api_key: &str,
    dialect: Dialect,
) -> Result<ChosenModel, Box<dyn Error>> {
    let models_res = fetch_models(client, base_url, api_key, dialect).await?;
    println!("\nAvailable models:");
    for (idx, model) in models_res.data.iter().enumerate() {
        println!("[{}] {}", idx, model.id);
    }
    let chosen_idx_str = prompt("\nChoose model index to chat (default 0):")?;
    let chosen_idx: usize = chosen_idx_str.parse().unwrap_or(0);
    let chosen = models_res
        .data
        .get(chosen_idx)
        .ok_or("Invalid model index")?;
    Ok(ChosenModel {
        id: chosen.id.clone(),
        context_window: chosen.context_window(),
    })
}

async fn lookup_context_window(
    client: &Client,
    base_url: &str,
    api_key: &str,
    model: &str,
    dialect: Dialect,
) -> Option<usize> {
    let response = tokio::time::timeout(
        Duration::from_secs(10),
        fetch_models(client, base_url, api_key, dialect),
    )
    .await
    .ok()?
    .ok()?;
    response
        .data
        .into_iter()
        .find(|item| item.id == model)
        .and_then(|item| item.context_window())
}

pub(super) async fn choose_new_target(
    client: &Client,
    cfg: &AgentsConfig,
    cli: &Cli,
    project: &app::project::ProjectConfig,
) -> Result<NewTarget, Box<dyn Error>> {
    let (config_provider, config_model) = if cli.choose {
        (None, None)
    } else {
        (project.provider.clone(), project.model.clone())
    };
    let active = if cli.choose { None } else { load_active()? };
    let chosen_provider = match (&cli.provider, &config_provider) {
        (Some(name), _) => Some(name.clone()),
        (None, Some(name)) => Some(name.clone()),
        (None, None) => active
            .as_ref()
            .map(|active| active.provider.clone())
            .filter(|name| cfg.contains_key(name)),
    };
    let Some(provider_name) = chosen_provider else {
        let (provider, base_url, api_key) = choose_provider(cfg)?;
        let dialect = cfg
            .get(&provider)
            .map(|provider| provider.dialect())
            .unwrap_or_else(|| Dialect::infer(&base_url));
        let chosen = choose_model(client, &base_url, &api_key, dialect).await?;
        return Ok(NewTarget {
            provider,
            base_url,
            api_key,
            model: chosen.id,
            context_window: chosen.context_window,
            dialect,
        });
    };
    let provider = cfg.get(&provider_name).ok_or_else(|| {
        format!(
            "provider '{}' is not in ~/.agents/config.json; run with --choose to add it",
            provider_name
        )
    })?;
    let base_url = provider.base_url.clone();
    let api_key = provider.key.clone();
    let dialect = provider.dialect();
    let model = config_model.or_else(|| {
        active
            .as_ref()
            .filter(|active| active.provider == provider_name)
            .map(|active| active.model.clone())
            .filter(|model| !model.is_empty())
    });
    let (model, context_window) = match model {
        Some(model) => {
            println!(
                "Using model '{}' from provider '{}' (--choose to pick another).",
                model, provider_name
            );
            let window = lookup_context_window(client, &base_url, &api_key, &model, dialect).await;
            (model, window)
        }
        None => {
            let chosen = choose_model(client, &base_url, &api_key, dialect).await?;
            (chosen.id, chosen.context_window)
        }
    };
    Ok(NewTarget {
        provider: provider_name,
        base_url,
        api_key,
        model,
        context_window,
        dialect,
    })
}

pub(super) fn install_fallbacks(config: &app::project::ProjectConfig, credentials: &AgentsConfig) {
    let mut resolved = Vec::new();
    for entry in &config.fallback {
        let Some(cred) = credentials.get(&entry.provider) else {
            eprintln!(
                "config: fallback provider '{}' is not in ~/.agents/config.json; skipped",
                entry.provider
            );
            continue;
        };
        let model = entry
            .model
            .clone()
            .unwrap_or_else(|| config.model.clone().unwrap_or_default());
        if model.is_empty() {
            eprintln!(
                "config: fallback provider '{}' has no model (and no project model is set); skipped",
                entry.provider
            );
            continue;
        }
        resolved.push(chat::FallbackTarget {
            provider: entry.provider.clone(),
            base_url: cred.base_url.clone(),
            model,
            api_key: cred.key.clone(),
            dialect: cred.dialect(),
        });
    }
    if !resolved.is_empty() {
        let names: Vec<String> = resolved
            .iter()
            .map(|fallback| format!("{}:{}", fallback.provider, fallback.model))
            .collect();
        eprintln!(
            "config: {} fallback provider(s) configured ({})",
            resolved.len(),
            names.join(", ")
        );
    }
    chat::set_fallbacks(resolved);
}
