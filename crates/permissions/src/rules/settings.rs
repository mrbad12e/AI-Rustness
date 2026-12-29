//! Project-scoped permission settings.
//!
//! Rules and interactive project approvals are stored together in
//! `<cwd>/.agents/settings.json`.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::rules::{AccessGrant, ActionKind, Decision, Rule};

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
struct Document {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    deny: Vec<RuleSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ask: Vec<RuleSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    allow: Vec<RuleSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    access: Vec<AccessGrant>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct RuleSpec {
    pub kind: ActionKind,
    pub pattern: String,
}

impl RuleSpec {
    fn with(&self, decision: Decision) -> Rule {
        Rule::new(self.kind.clone(), &self.pattern, decision)
    }
}

#[derive(Debug, Clone)]
pub struct ProjectSettings {
    pub project: std::path::PathBuf,
}

impl ProjectSettings {
    pub fn new(project_dir: &Path) -> Self {
        Self {
            project: project_dir.join(".agents").join("settings.json"),
        }
    }

    pub fn load_project(&self) -> Settings {
        Settings::from_file(&self.project, "project settings")
    }

    pub fn record_allowance(
        &self,
        kind: &ActionKind,
        pattern: &str,
    ) -> Result<std::path::PathBuf, String> {
        let mut document = self.read_for_write(&self.project)?;
        document.allow_rule(kind, pattern);
        document.write(&self.project)
    }

    pub fn record_access_grant(&self, grant: &AccessGrant) -> Result<std::path::PathBuf, String> {
        let mut document = self.read_for_write(&self.project)?;
        document.merge_access(grant);
        document.write(&self.project)
    }

    fn read_for_write(&self, path: &Path) -> Result<Document, String> {
        match std::fs::read_to_string(path) {
            Ok(data) if data.trim().is_empty() => Ok(Document::default()),
            Ok(data) => serde_json::from_str::<Document>(&data)
                .map_err(|error| format!("{}: {error}", path.display())),
            Err(_) => Ok(Document::default()),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub deny: Vec<Rule>,
    pub ask: Vec<Rule>,
    pub allow: Vec<Rule>,
    pub access: Vec<AccessGrant>,
    pub warnings: Vec<String>,
}

impl Settings {
    pub fn from_file(path: &Path, label: &str) -> Self {
        let Ok(data) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        if data.trim().is_empty() {
            return Self::default();
        }
        match parse(&data) {
            Ok(document) => Self::from_document(&document),
            Err(error) => Self {
                warnings: vec![format!("{label} {}: {error}", path.display())],
                ..Self::default()
            },
        }
    }

    pub fn rules(&self) -> Vec<Rule> {
        self.allow
            .iter()
            .chain(self.deny.iter())
            .chain(self.ask.iter())
            .cloned()
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.allow.is_empty() && self.deny.is_empty() && self.ask.is_empty()
    }

    fn from_document(document: &Document) -> Self {
        Self {
            deny: document
                .deny
                .iter()
                .map(|spec| spec.with(Decision::Deny))
                .collect(),
            ask: document
                .ask
                .iter()
                .map(|spec| spec.with(Decision::Ask))
                .collect(),
            allow: document
                .allow
                .iter()
                .map(|spec| spec.with(Decision::Allow))
                .collect(),
            access: document.access.clone(),
            warnings: Vec::new(),
        }
    }
}

impl Document {
    fn allow_rule(&mut self, kind: &ActionKind, pattern: &str) {
        let spec = RuleSpec {
            kind: kind.clone(),
            pattern: pattern.to_string(),
        };
        if !self.allow.contains(&spec) {
            self.allow.push(spec);
        }
    }

    fn merge_access(&mut self, grant: &AccessGrant) {
        match self
            .access
            .iter_mut()
            .find(|existing| existing.path == grant.path)
        {
            Some(existing) => existing.write |= grant.write,
            None => self.access.push(grant.clone()),
        }
    }

    fn write(&self, path: &Path) -> Result<std::path::PathBuf, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("{}: {error}", parent.display()))?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|error| format!("serializing {}: {error}", path.display()))?;
        std::fs::write(path, format!("{json}\n"))
            .map_err(|error| format!("{}: {error}", path.display()))?;
        Ok(path.to_path_buf())
    }
}

pub fn load_settings(project_dir: &Path) -> Settings {
    ProjectSettings::new(project_dir).load_project()
}

pub fn load_user_approvals(project_dir: &Path) -> Settings {
    load_settings(project_dir)
}

pub fn path_for(project_dir: &Path) -> std::path::PathBuf {
    ProjectSettings::new(project_dir).project
}

pub fn user_approval_path(project_dir: &Path) -> std::path::PathBuf {
    path_for(project_dir)
}

pub fn record_allowance(
    project_dir: &Path,
    kind: &ActionKind,
    pattern: &str,
) -> Result<std::path::PathBuf, String> {
    ProjectSettings::new(project_dir).record_allowance(kind, pattern)
}

pub fn record_access_grant(
    project_dir: &Path,
    grant: &AccessGrant,
) -> Result<std::path::PathBuf, String> {
    ProjectSettings::new(project_dir).record_access_grant(grant)
}

fn parse(data: &str) -> Result<Document, String> {
    serde_json::from_str::<Document>(data).map_err(|error| {
        let hint = if error.to_string().contains("unknown field") {
            " (settings may contain 'deny', 'ask', 'allow', and 'access')"
        } else {
            ""
        };
        format!("{error}{hint}")
    })
}

#[cfg(test)]
#[path = "../../test/settings.rs"]
mod tests;
