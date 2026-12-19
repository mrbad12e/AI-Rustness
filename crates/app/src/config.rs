use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::env;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize, Deserialize)]
pub struct ProviderConfig {
    /// Which wire format this provider speaks, in `chat_protocol::Dialect`'s
    /// spelling (`openai`, `anthropic`, `gemini`).
    ///
    /// This field used to be written as `"openai-compatible"` and then ignored by
    /// every request path. It now decides the URL, the auth header and the message
    /// shape, so it is read — and an absent or legacy value is resolved from
    /// `base_url` instead of being taken at its word (see
    /// [`ProviderConfig::dialect`]).
    #[serde(rename = "type", default)]
    pub provider_type: String,
    pub key: String,
    pub base_url: String,
}

impl ProviderConfig {
    /// The dialect this provider must be spoken to in.
    ///
    /// An explicit `type` wins; the legacy `openai-compatible` every provider used
    /// to be written as does not, because that spelling was a constant rather than
    /// an opinion — see `Dialect::resolve`.
    pub fn dialect(&self) -> chat_protocol::Dialect {
        chat_protocol::Dialect::resolve(&self.provider_type, &self.base_url)
    }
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
    Ok(credential_dir(&home).join("config.json"))
}

pub fn active_path() -> Result<PathBuf, Box<dyn std::error::Error>> {
    let home = env::var("HOME")?;
    Ok(credential_dir(&home).join("active.json"))
}

/// Where the provider credentials live: `~/.agents/credential/`.
///
/// One directory rather than two loose files, because that is the unit the
/// sandbox can hide. `bash` sees `~/.agents` through a `--tmpfs` mask with only
/// `skills/` re-bound, so anything left in this directory is unreadable from a
/// shell command — `python3 -c` included, which no path rule can stop.
///
/// Derived from `permissions::VAULT_DIR_SUFFIX` instead of repeating the layout,
/// so the sandbox mask, the deny rules, and this loader cannot disagree about
/// which directory holds the keys.
fn credential_dir(home: &str) -> PathBuf {
    PathBuf::from(home).join(permissions::VAULT_DIR_SUFFIX)
}

/// Carries a pre-`credential/` config forward, once.
///
/// Earlier versions stored `config.json` and `active.json` directly in
/// `~/.agents`. Leaving them there would silently drop the user's providers and
/// last-used model, which reads as "the harness forgot my API key". Moving them
/// is small but it must not copy the keys anywhere new, so the destination is
/// the credential directory the sandbox already hides.
///
/// The old `active.json` is deliberately *not* re-read from its old
/// location afterwards: `credentials_moved` is idempotent, so a second call is a
/// no-op once the file is gone.
pub fn migrate_legacy_credentials() -> Result<Vec<PathBuf>, Box<dyn std::error::Error>> {
    let home = env::var("HOME")?;
    let agents = PathBuf::from(&home).join(".agents");
    let mut moved = Vec::new();
    for name in ["config.json", "active.json"] {
        let old = agents.join(name);
        let new = credential_dir(&home).join(name);
        if !old.is_file() || new.exists() {
            continue;
        }
        if let Some(parent) = new.parent() {
            fs::create_dir_all(parent)?;
        }
        match fs::rename(&old, &new) {
            Ok(()) => moved.push(new),
            // A cross-device rename fails; copy then remove instead.
            Err(_) => {
                fs::copy(&old, &new)?;
                let _ = fs::remove_file(&old);
                moved.push(new);
            }
        }
    }
    Ok(moved)
}

pub fn load_config() -> Result<AgentsConfig, Box<dyn Error>> {
    let path = config_path()?;
    if !path.exists() {
        return Ok(HashMap::new());
    }
    let existing = fs::read_to_string(&path)?;
    Ok(serde_json::from_str(&existing).unwrap_or_default())
}

/// Saves a provider, naming its wire format from the base URL.
///
/// The dialect is written explicitly rather than left to be inferred later: the
/// user is asked for a name, a URL and a key, and `api.anthropic.com` is answer
/// enough to know which protocol to speak. Writing it here also means the file
/// states its own protocol, which is the thing the sandbox hides credentials
/// behind — so an operator editing it can see and correct the choice.
pub fn save_provider_config(
    provider_name: &str,
    base_url: &str,
    api_key: &str,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    save_provider_config_as(provider_name, base_url, api_key, None)
}

/// [`save_provider_config`] with an explicit dialect, for a user who needs to
/// force one on an OpenAI-compatible proxy. `None` infers it from `base_url`.
pub fn save_provider_config_as(
    provider_name: &str,
    base_url: &str,
    api_key: &str,
    dialect: Option<chat_protocol::Dialect>,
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

    let dialect = dialect.unwrap_or_else(|| chat_protocol::Dialect::infer(base_url));
    cfg.insert(
        provider_name.to_string(),
        ProviderConfig {
            // The canonical spelling, not the old constant: this field now decides
            // which protocol is spoken, so a wrong value is a 404 at the first turn
            // rather than a silently ignored setting.
            provider_type: dialect.as_str().to_string(),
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
