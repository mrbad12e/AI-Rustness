//! Named assistant persona definitions and name validation.

use anyhow::{Result, bail};
use chat_protocol::ThinkingEffort;
use permissions::Rule;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Origin of a resolved agent definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentScope {
    Project,
    Global,
}

/// A named assistant persona.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agent {
    /// Filesystem-safe identifier, e.g. `code-reviewer`.
    pub name: String,
    /// Instructions fed to the model as the system prompt.
    pub system_prompt: String,
    /// Preferred model; `None` keeps the session's current model.
    pub model: Option<String>,
    /// Preferred provider; `None` keeps the session's current provider.
    pub provider: Option<String>,
    /// Ordered provider/model alternatives used after retryable request failures.
    /// `None` inherits the process-wide fallback list; `Some([])` disables it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallbacks: Option<Vec<super::AgentFallback>>,
    /// Shown in `/agents`.
    pub description: String,
    /// Deny-by-default; agent files that predate the field get an empty list.
    #[serde(default)]
    pub permissions: Vec<Rule>,
    /// Sub-agent thinking override; `None` keeps the parent's setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<bool>,
    /// Sub-agent reasoning-effort override; `None` keeps the parent's level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<ThinkingEffort>,
    pub created_at: String,
    pub updated_at: String,
}

impl Agent {
    pub fn new(name: &str, system_prompt: &str, description: &str) -> Result<Self> {
        validate_name(name)?;
        let now = current_timestamp();
        Ok(Self {
            name: name.to_string(),
            system_prompt: system_prompt.to_string(),
            model: None,
            provider: None,
            fallbacks: None,
            description: description.to_string(),
            permissions: Vec::new(),
            thinking: None,
            effort: None,
            created_at: now.clone(),
            updated_at: now,
        })
    }

    /// Path of this agent's definition file inside `dir`.
    pub fn path(&self, dir: &Path) -> PathBuf {
        dir.join(format!("{}.json", self.name))
    }
}

/// Rejects names that would escape the agent directory or confuse a shell.
pub fn validate_name(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("agent name must not be empty");
    }
    if name.len() > 64 {
        bail!("agent name must be at most 64 characters");
    }
    if name == "." || name == ".." {
        bail!("agent name '{}' is reserved", name);
    }
    // Named explicitly so the error states the safe subset instead of only the
    // first offending character.
    if name.contains('/') || name.contains('\\') || name.contains('\0') {
        bail!("agent name must not contain '/', '\\\\', or NUL");
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        bail!(
            "agent name '{}' may only contain ASCII letters, digits, '-', and '_'",
            name
        );
    }
    Ok(())
}

/// Unix seconds as a string: enough to sort agents, without a time crate.
pub(super) fn current_timestamp() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs().to_string())
        .unwrap_or_else(|_| "0".to_string())
}
