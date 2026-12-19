//! File-backed per-provider, per-model reasoning effort capabilities.
//!
//! Project entries override user entries. Metadata is the only source of named
//! levels; request adapters translate resolved selections to each wire format.
use chat_protocol::ThinkingEffort;
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default)]
pub struct File {
    providers: std::collections::HashMap<String, Provider>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum FileFormat {
    Wrapped {
        providers: std::collections::HashMap<String, Provider>,
    },
    Direct(std::collections::HashMap<String, Provider>),
}

impl<'de> Deserialize<'de> for File {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let providers = match FileFormat::deserialize(deserializer)? {
            FileFormat::Wrapped { providers } => providers,
            FileFormat::Direct(providers) => providers,
        };
        Ok(Self { providers })
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct Provider {
    #[serde(default)]
    models: std::collections::HashMap<String, Model>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Model {
    #[serde(default)]
    efforts: Vec<String>,
    #[serde(default)]
    docs: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelEfforts {
    pub levels: Vec<ThinkingEffort>,
    pub docs: Option<String>,
}

/// Merge `$HOME/.agents/efforts.json` and `<cwd>/.agents/efforts.json`.
/// Invalid files are ignored so optional capability metadata cannot block chat.
fn load() -> File {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let cwd = std::env::current_dir().ok();
    let mut merged = File::default();
    for path in [
        home.as_ref().map(|path| path.join(".agents/efforts.json")),
        home.as_ref().map(|path| path.join(".agents/api.json")),
        cwd.as_ref().map(|path| path.join(".agents/efforts.json")),
        cwd.as_ref().map(|path| path.join(".agents/api.json")),
        cwd.as_ref().map(|path| path.join("api.json")),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(file) = read(&path) {
            for (name, provider) in file.providers {
                let target = merged.providers.entry(name).or_default();
                target.models.extend(provider.models);
            }
        }
    }
    merged
}

fn read(path: &Path) -> Option<File> {
    let contents = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&contents).ok()
}

fn parse_efforts(values: &[&str]) -> Vec<ThinkingEffort> {
    let mut levels: Vec<_> = values
        .iter()
        .filter_map(|value| ThinkingEffort::parse(value))
        .collect();
    levels.sort();
    levels.dedup();
    levels
}

impl File {
    fn model_efforts(&self, provider: &str, model: &str) -> Option<ModelEfforts> {
        let entry = self.providers.get(provider)?.models.get(model)?;
        let levels = parse_efforts(&entry.efforts.iter().map(String::as_str).collect::<Vec<_>>());
        Some(ModelEfforts {
            levels,
            docs: entry.docs.clone(),
        })
    }
}

pub fn model_efforts(provider: &str, model: &str) -> Option<ModelEfforts> {
    load().model_efforts(provider, model)
}

pub fn supported_efforts(provider: &str, model: &str) -> Vec<ThinkingEffort> {
    model_efforts(provider, model)
        .map(|entry| entry.levels)
        .unwrap_or_default()
}

/// Resolve a saved/CLI/agent selection through the same metadata used by the UI.
/// Missing or empty metadata leaves the provider's default effort in charge.
pub(crate) fn resolve(
    entry: Option<&ModelEfforts>,
    requested: ThinkingEffort,
) -> Option<ThinkingEffort> {
    entry?
        .levels
        .iter()
        .copied()
        .min_by_key(|level| (level.rank().abs_diff(requested.rank()), level.rank()))
}

pub(crate) fn request_options(
    provider: &str,
    model: &str,
    options: &chat_protocol::SessionOptions,
) -> chat_protocol::SessionOptions {
    let mut options = options.clone();
    if options.thinking {
        let entry = model_efforts(provider, model);
        options.effort = options
            .effort
            .and_then(|level| resolve(entry.as_ref(), level));
    }
    options
}

pub fn effort_note(provider: &str, model: &str, requested: ThinkingEffort) -> Option<String> {
    let entry = model_efforts(provider, model);
    let Some(sent) = resolve(entry.as_ref(), requested) else {
        return Some("no reasoning effort levels configured; using provider default (edit ~/.agents/api.json)".into());
    };
    let entry = entry?;
    if sent == requested {
        None
    } else {
        Some(format!(
            "sent as {sent}: configured levels {}{}",
            entry
                .levels
                .iter()
                .map(|level| level.as_str())
                .collect::<Vec<_>>()
                .join("/"),
            entry
                .docs
                .as_deref()
                .map(|url| format!("; {url}"))
                .unwrap_or_default()
        ))
    }
}

#[cfg(test)]
#[path = "../test/effort_registry.rs"]
mod tests;
