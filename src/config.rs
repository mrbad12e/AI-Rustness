use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::error::Error;
use std::env;
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Serialize, Deserialize)]
pub struct ProviderConfig {
    #[serde(rename = "type")]
    pub provider_type: String,
    pub key: String,
    pub base_url: String,
}

pub type AgentsConfig = HashMap<String, ProviderConfig>;

pub fn config_path() -> Result<PathBuf, Box<dyn std::error::Error>> {
    let home = env::var("HOME")?;
    Ok(PathBuf::from(home).join(".agents").join("config.json"))
}

pub fn load_config() -> Result<AgentsConfig, Box<dyn Error>> {
    let path = config_path()?;
    if !path.exists() {
        return Ok(HashMap::new());
    }
    let existing = fs::read_to_string(&path)?;
    Ok(serde_json::from_str(&existing).unwrap_or_default())
}

pub fn save_provider_config(
    provider_name: &str,
    base_url: &str,
    api_key: &str,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let path = config_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let mut cfg: AgentsConfig = if path.exists() {
        let existing = fs::read_to_string(&path)?;
        serde_json::from_str(&existing).unwrap_or_default()
    } else {
        HashMap::new()
    };

    cfg.insert(
        provider_name.to_string(),
        ProviderConfig {
            provider_type: "openai-compatible".to_string(),
            key: api_key.to_string(),
            base_url: base_url.to_string(),
        },
    );

    let json_out = serde_json::to_string_pretty(&cfg)?;
    fs::write(&path, json_out)?;
    Ok(path)
}
