use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::error::Error;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize, Deserialize)]
pub struct ProviderConfig {
    #[serde(rename = "type")]
    pub provider_type: String,
    pub key: String,
    pub base_url: String,
}

pub type AgentsConfig = HashMap<String, ProviderConfig>;

/// Last provider/model used for a new session, stored in `~/.agents/active.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveModel {
    pub provider: String,
    pub base_url: String,
    pub model: String,
}

pub fn config_path() -> Result<PathBuf, Box<dyn std::error::Error>> {
    let home = env::var("HOME")?;
    Ok(PathBuf::from(home).join(".agents").join("config.json"))
}

pub fn active_path() -> Result<PathBuf, Box<dyn std::error::Error>> {
    let home = env::var("HOME")?;
    Ok(PathBuf::from(home).join(".agents").join("active.json"))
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

/// Loads the last-used model, or `None` if the file is missing or malformed.
pub fn load_active() -> Result<Option<ActiveModel>, Box<dyn Error>> {
    load_active_at(&active_path()?)
}

pub fn save_active(active: &ActiveModel) -> Result<PathBuf, Box<dyn Error>> {
    let path = active_path()?;
    save_active_at(&path, active)?;
    Ok(path)
}

pub fn load_active_at(path: &Path) -> Result<Option<ActiveModel>, Box<dyn Error>> {
    if !path.exists() {
        return Ok(None);
    }
    let existing = fs::read_to_string(path)?;
    Ok(serde_json::from_str(&existing).ok())
}

pub fn save_active_at(path: &Path, active: &ActiveModel) -> Result<(), Box<dyn Error>> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut json_out = serde_json::to_string_pretty(active)?;
    json_out.push('\n');
    fs::write(path, json_out)?;
    Ok(())
}