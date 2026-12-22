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
    /// Preferred model; `None` means keep the session's current model.
    pub model: Option<String>,
    /// Preferred provider; `None` means keep the session's current provider.
    pub provider: Option<String>,
    /// Human-readable description shown in `/agents`.
    pub description: String,
    /// Permissions granted to this agent when it runs tools. Older agent files
    /// predate this field, so it defaults to an empty (deny-by-default) list.
    #[serde(default)]
    pub permissions: Vec<Rule>,
    /// Thinking override for sub-agents run as this agent: `Some(false)` turns
    /// thinking off, `None` keeps the parent's setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<bool>,
    /// Reasoning effort override for sub-agents. `None` keeps the parent's level.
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
            description: description.to_string(),
            permissions: Vec::new(),
            thinking: None,
            effort: None,
            created_at: now.clone(),
            updated_at: now,
        })
    }

    /// Returns the on-disk path for this agent's definition file.
    pub fn path(&self, dir: &Path) -> PathBuf {
        dir.join(format!("{}.json", self.name))
    }
}

/// Validates an agent name to prevent path traversal and weird filenames.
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
    // Reject explicitly so the error explains the safe subset rather than only
    // naming the first offending character.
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

/// Unix seconds as a string: enough to sort agents without pulling in a time
/// crate.
pub(super) fn current_timestamp() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs().to_string())
        .unwrap_or_else(|_| "0".to_string())
}
