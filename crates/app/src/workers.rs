//! The worker roster: which provider and model pairs a router task may name.
//!
//! A router task chooses a model per task, so the planner needs to know what this
//! machine can actually run. The harness does not fetch every provider's `/models`
//! at planning time — that is a network round trip per provider before any work
//! starts, and a provider that does not answer would remove itself from the list.
//! Instead the user writes the answer down, once, in `workers.json`.
//!
//! The shape is use-case → provider → models, because a provider can serve both
//! text and image models and the two lists are not interchangeable:
//!
//! ```json
//! {
//!   "text": { "nvidia": ["nemotron-3.5"], "openai": ["gpt-4o", "gpt-4o-mini"] },
//!   "image": { "nvidia": ["flux-1"] }
//! }
//! ```
//!
//! Two files are read, the same pair the project config uses: `~/.agents/workers.json`
//! first, then `<launch>/.agents/workers.json`, which overlays it per use-case and
//! per provider. A project entry can add a provider or replace its model list, so a
//! checked-in roster describes that repository's models without erasing the global
//! ones for other use cases.
//!
//! An absent or empty file is not an error: the planner then sees no recorded models
//! and may name any model on the orchestrator's own provider, which is what the
//! single-provider path did before the roster existed.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::PathBuf;

/// The file name, under `.agents/`.
pub const FILE: &str = "workers.json";

/// The use case router workers read: every worker is a text turn.
pub const TEXT: &str = "text";

/// Use case → provider → model ids.
pub type Roster = BTreeMap<String, BTreeMap<String, Vec<String>>>;

/// The project's roster path, for the directory the harness was launched in.
pub fn project_path(launch_dir: &str) -> PathBuf {
    PathBuf::from(launch_dir).join(".agents").join(FILE)
}

/// The user's roster path, when `HOME` is set.
pub fn global_path() -> Option<PathBuf> {
    env::var("HOME")
        .ok()
        .map(|home| PathBuf::from(home).join(".agents").join(FILE))
}

/// Reads both rosters and overlays the project's on the user's.
///
/// A malformed file is an error naming its path rather than a silent empty roster:
/// the failure mode a silent `{}` produces is a plan that cannot name any model and
/// a user who cannot tell why.
pub fn load(launch_dir: &str) -> Result<Roster, String> {
    let mut roster = Roster::new();
    if let Some(path) = global_path() {
        merge(&mut roster, read(&path)?);
    }
    merge(&mut roster, read(&project_path(launch_dir))?);
    Ok(roster)
}

/// Reads one roster file. A missing file is an empty roster, not an error.
pub fn read(path: &std::path::Path) -> Result<Roster, String> {
    if !path.is_file() {
        return Ok(Roster::new());
    }
    let text =
        fs::read_to_string(path).map_err(|error| format!("reading {}: {error}", path.display()))?;
    parse(&text).map_err(|error| format!("{}: {error}", path.display()))
}

/// Parses one roster document.
pub fn parse(text: &str) -> Result<Roster, String> {
    let roster: Roster = serde_json::from_str(text).map_err(|error| error.to_string())?;
    for (use_case, providers) in &roster {
        for (provider, models) in providers {
            if provider.trim().is_empty() {
                return Err(format!("use case {use_case:?} has an empty provider name"));
            }
            if models.iter().any(|model| model.trim().is_empty()) {
                return Err(format!(
                    "use case {use_case:?}, provider {provider:?} lists an empty model name"
                ));
            }
        }
    }
    Ok(roster)
}

/// Overlays `extra` on `base`: per use case, per provider, the later list wins.
fn merge(base: &mut Roster, extra: Roster) {
    for (use_case, providers) in extra {
        let slot = base.entry(use_case).or_default();
        for (provider, models) in providers {
            slot.insert(provider, models);
        }
    }
}

/// The models the `text` use case records, restricted to providers the machine has.
///
/// A roster entry naming a provider with no saved credential is dropped: the worker
/// host could not resolve it, so accepting it would turn a stale roster line into a
/// task that fails at its first request. The caller's `known` list is the same set
/// of saved provider names the sub-agent table reads.
pub fn text_models(roster: &Roster, known: &[String]) -> BTreeMap<String, Vec<String>> {
    let Some(providers) = roster.get(TEXT) else {
        return BTreeMap::new();
    };
    providers
        .iter()
        .filter(|(provider, _)| known.iter().any(|name| name == *provider))
        .map(|(provider, models)| (provider.clone(), models.clone()))
        .collect()
}

#[cfg(test)]
#[path = "../test/workers.rs"]
mod tests;
