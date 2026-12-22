//! File-backed storage for agent definitions.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use uuid::Uuid;

use crate::agent::current_timestamp;
use crate::{Agent, AgentScope, validate_name};

/// Default directory for agent definition files.
pub fn agent_dir() -> Result<PathBuf> {
    let home = std::env::var("HOME").context("HOME is not set")?;
    let dir = PathBuf::from(home).join(".agents").join("agents");
    Ok(dir)
}

/// File-backed storage for agent definitions.
#[derive(Debug, Clone)]
pub struct AgentStore {
    dir: PathBuf,
}

impl AgentStore {
    /// Opens (and creates if missing) the agent directory.
    pub fn open() -> Result<Self> {
        let dir = agent_dir()?;
        fs::create_dir_all(&dir)
            .with_context(|| format!("could not create agent directory {}", dir.display()))?;
        Ok(Self { dir })
    }

    /// Opens a store in the project's `.agents/agents` directory.
    /// The path is explicit so storage does not infer context from process cwd.
    pub fn for_project(project_root: &Path) -> Self {
        Self::at(project_root.join(".agents").join("agents"))
    }

    /// Resolves project-first for activation while preserving explicit stores for
    /// all writes. Project definitions shadow global definitions of the same name.
    pub fn resolve(
        project_root: &Path,
        global: &AgentStore,
        name: &str,
    ) -> Result<Option<(Agent, AgentScope)>> {
        validate_name(name)?;
        if let Some(agent) = Self::for_project(project_root).get(name)? {
            return Ok(Some((agent, AgentScope::Project)));
        }
        Ok(global.get(name)?.map(|agent| (agent, AgentScope::Global)))
    }

    /// Opens a store rooted at an explicit directory, without reading `$HOME`.
    /// The directory is created on save, not here.
    pub fn at(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// Returns the directory this store reads from and writes to.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Lists all agents, most recently updated first.
    pub fn list(&self) -> Result<Vec<Agent>> {
        let mut agents = Vec::new();
        let entries = fs::read_dir(&self.dir)
            .with_context(|| format!("could not read agent directory {}", self.dir.display()))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            match read_agent_file(&path) {
                Ok(agent) => agents.push(agent),
                Err(error) => {
                    eprintln!(
                        "warning: skipping malformed agent file {}: {}",
                        path.display(),
                        error
                    );
                }
            }
        }
        agents.sort_by(|left, right| {
            right
                .updated_at
                .cmp(&left.updated_at)
                .then_with(|| left.name.cmp(&right.name))
        });
        Ok(agents)
    }

    /// Loads a single agent by name.
    pub fn get(&self, name: &str) -> Result<Option<Agent>> {
        validate_name(name)?;
        let path = self.dir.join(format!("{}.json", name));
        if !path.exists() {
            return Ok(None);
        }
        read_agent_file(&path).map(Some)
    }

    /// Persists an agent, creating or overwriting its definition file. The
    /// stored `updated_at` is refreshed; the caller's copy is left untouched.
    pub fn save(&self, agent: &Agent) -> Result<()> {
        validate_name(&agent.name)?;
        fs::create_dir_all(&self.dir)
            .with_context(|| format!("could not create agent directory {}", self.dir.display()))?;

        let mut agent = agent.clone();
        agent.updated_at = current_timestamp();
        let mut json = serde_json::to_string_pretty(&agent)?;
        json.push('\n');

        // Write to a temporary file and rename so an interrupted save cannot
        // leave a half-written definition behind.
        let path = agent.path(&self.dir);
        let temporary = self
            .dir
            .join(format!(".{}.{}.json.tmp", agent.name, Uuid::now_v7()));
        fs::write(&temporary, json)
            .with_context(|| format!("could not write agent file for {}", agent.name))?;
        if let Err(error) = fs::rename(&temporary, &path) {
            let _ = fs::remove_file(&temporary);
            return Err(error)
                .with_context(|| format!("could not replace agent file {}", path.display()));
        }
        Ok(())
    }

    /// Deletes an agent by name. Returns `true` if a file was removed.
    pub fn delete(&self, name: &str) -> Result<bool> {
        validate_name(name)?;
        let path = self.dir.join(format!("{}.json", name));
        if !path.exists() {
            return Ok(false);
        }
        fs::remove_file(&path)
            .with_context(|| format!("could not delete agent file {}", path.display()))?;
        Ok(true)
    }
}

fn read_agent_file(path: &Path) -> Result<Agent> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("could not read agent file {}", path.display()))?;
    let agent: Agent = serde_json::from_str(&text)
        .with_context(|| format!("invalid agent JSON in {}", path.display()))?;
    validate_name(&agent.name)
        .with_context(|| format!("agent '{}' has an invalid name", agent.name))?;
    if path.file_stem().and_then(|stem| stem.to_str()) != Some(agent.name.as_str()) {
        bail!(
            "agent file {} declares name '{}'; the file name must match",
            path.display(),
            agent.name
        );
    }
    Ok(agent)
}
