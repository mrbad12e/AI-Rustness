mod chat;
mod config;
mod models;
mod prompt;
mod sandbox;
mod tools;

use std::error::Error;

use crate::chat::run_chat;
use crate::config::{load_config, save_provider_config};
use crate::models::fetch_models;
use crate::prompt::prompt;

fn prompt_provider_details() -> Result<(String, String, String), Box<dyn Error>> {
    let provider_name = prompt("Input provider name:")?;
    let base_url = prompt("Input base url:")?;
    let api_key = prompt("Input api key:")?;
    Ok((provider_name, base_url, api_key))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let client = reqwest::Client::new();

    let cfg = load_config()?;

    let (provider_name, base_url, api_key) = if cfg.is_empty() {
        println!("No saved providers found. Please enter provider details:");
        prompt_provider_details()?
    } else {
        println!("\nAvailable providers:");
        for (idx, name) in cfg.keys().enumerate() {
            println!("[{}] {}", idx, name);
        }
        println!("[N] Add another provider");

        let choice = prompt("\nChoose an option (index or 'N' for new):")?;
        if choice.eq_ignore_ascii_case("n") || choice.eq_ignore_ascii_case("new") {
            prompt_provider_details()?
        } else {
            let idx: usize = choice.parse().map_err(|_| "Invalid option")?;
            let (name, provider) = cfg
                .into_iter()
                .nth(idx)
                .ok_or("Invalid provider index")?;
            (name, provider.base_url, provider.key)
        }
    };

    let models_res = fetch_models(&client, &base_url, &api_key).await?;

    println!("\nModels for provider '{}':", provider_name);
    for (idx, m) in models_res.data.iter().enumerate() {
        println!("[{}] {}", idx, m.id);
    }

    let saved_path = save_provider_config(&provider_name, &base_url, &api_key)?;
    println!("\nSaved config to {}", saved_path.display());

    let chosen_idx_str = prompt("\nChoose model index to chat (default 0):")?;
    let chosen_idx: usize = chosen_idx_str.parse().unwrap_or(0);
    let model_id = models_res
        .data
        .get(chosen_idx)
        .ok_or("Invalid model index")?
        .id
        .clone();

    run_chat(&client, &model_id, &base_url, &api_key).await?;

    Ok(())
}
