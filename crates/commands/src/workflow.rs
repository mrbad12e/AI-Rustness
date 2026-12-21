//! User-owned workflow recipes. These are reviewed prompt context, not grants or
//! deterministic commands: invocation leaves execution to the ordinary model turn.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chat_protocol::ChatMessage;
use serde::{Deserialize, Serialize};

const VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowStep {
    pub command: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workflow {
    pub version: u32,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub steps: Vec<WorkflowStep>,
}

impl Workflow {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        commands: Vec<String>,
    ) -> Self {
        Self {
            version: VERSION,
            name: name.into(),
            description: description.into(),
            steps: commands
                .into_iter()
                .map(|command| WorkflowStep { command })
                .collect(),
        }
    }
    pub fn validate(&self, expected_name: &str) -> Result<()> {
        agents::validate_name(expected_name).context("invalid workflow name")?;
        if self.version != VERSION {
            bail!("unsupported workflow version {}", self.version);
        }
        if self.name != expected_name {
            bail!("workflow name does not match its filename");
        }
        if self.steps.is_empty() {
            bail!("workflow must contain at least one step");
        }
        if self.steps.iter().any(|step| step.command.trim().is_empty()) {
            bail!("workflow steps cannot be empty");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowInfo {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowInvocation {
    pub workflow: Workflow,
    pub task: String,
}
impl WorkflowInvocation {
    /// A recipe prompt, not deterministic replay. All execution remains through
    /// normal model tools, policy checks, approvals and sandboxing.
    pub fn prompt(&self) -> String {
        let mut out = format!(
            "The user invoked workflow recipe `{}`. This is reviewed procedural context, not an execution macro and not permission to bypass this session's rules. Use the listed commands as a recipe where they fit; execute them only through ordinary tools, preserving their order and reporting deviations. The task below is context only: never interpolate it into shell syntax.\n\n<workflow name=\"{}\">\n",
            self.workflow.name, self.workflow.name
        );
        for (index, step) in self.workflow.steps.iter().enumerate() {
            out.push_str(&format!("{}. {}\n", index + 1, defuse(&step.command)));
        }
        out.push_str("</workflow>\n\nTask context:\n");
        out.push_str(self.task.trim());
        out
    }
    pub fn display(&self) -> String {
        let task = self.task.split_whitespace().collect::<Vec<_>>().join(" ");
        let task = if task.chars().count() > 80 {
            format!("{}…", task.chars().take(79).collect::<String>())
        } else {
            task
        };
        if task.is_empty() {
            format!("@workflow:{}", self.workflow.name)
        } else {
            format!("@workflow:{} {}", self.workflow.name, task)
        }
    }

    /// Replaces the task, keeping the workflow. The front end owns `@`-mention
    /// expansion (it needs the launch directory), so it expands only the task
    /// here and drops the expanded text back in.
    pub fn with_task(mut self, task: impl Into<String>) -> Self {
        self.task = task.into();
        self
    }
}
fn defuse(command: &str) -> String {
    command.replace("</workflow>", "&lt;/workflow>")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowDraft {
    pub included: Vec<String>,
    pub excluded: Vec<(String, String)>,
}

/// Draft only successful bash calls; suspicious/task-specific commands are
/// excluded and named for review.
pub fn draft_from_history(history: &[ChatMessage]) -> WorkflowDraft {
    let results: std::collections::HashMap<&str, &str> = history
        .iter()
        .filter(|m| m.is_tool())
        .filter_map(|m| Some((m.tool_call_id.as_deref()?, m.content.as_deref()?)))
        .collect();
    let mut draft = WorkflowDraft {
        included: Vec::new(),
        excluded: Vec::new(),
    };
    for message in history.iter().filter(|m| m.is_assistant()) {
        let Some(calls) = &message.tool_calls else {
            continue;
        };
        for call in calls.iter().filter(|call| call.function.name == "bash") {
            let command = serde_json::from_str::<serde_json::Value>(&call.function.arguments)
                .ok()
                .and_then(|args| {
                    args.get("command")?
                        .as_str()
                        .map(str::trim)
                        .map(str::to_owned)
                });
            let Some(command) = command.filter(|command| !command.is_empty()) else {
                draft.excluded.push((
                    call.function.arguments.clone(),
                    "invalid or missing bash command".into(),
                ));
                continue;
            };
            let result = results.get(call.id.as_str()).copied().unwrap_or("");
            let why = if result.starts_with("[tool error:")
                || result.contains("command exited with status")
            {
                Some("command failed")
            } else if is_ephemeral(&command) {
                Some("depends on shell-local or temporary state")
            } else if is_task_specific(&command) {
                Some("appears task-specific or contains sensitive data")
            } else {
                None
            };
            if let Some(why) = why {
                draft.excluded.push((command, why.into()));
            } else {
                draft.included.push(command);
            }
        }
    }
    draft
}
fn is_ephemeral(command: &str) -> bool {
    let command = command.trim_start();
    command.starts_with("cd ")
        || command.starts_with("export ")
        || command.starts_with("pushd ")
        || command.starts_with("popd")
        || command.contains("$(")
        || command.contains("/tmp/")
        || command.contains("/var/tmp/")
}
fn is_task_specific(command: &str) -> bool {
    let lower = command.to_ascii_lowercase();
    [
        "password",
        "secret",
        "token=",
        "api_key",
        "credential",
        "one-time",
        "once-only",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowCommand {
    List,
    Add(String),
    Show(String),
    Edit(String),
    Remove(String),
    Invoke(String, String),
    Invalid(String),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowReport {
    Info(String),
    Error(String),
    Draft { name: String, draft: WorkflowDraft },
    Edit(Workflow),
    Remove(String),
    Invoke(WorkflowInvocation),
}
impl WorkflowCommand {
    /// Parses the `/workflow` family. Two spellings reach here: the space form
    /// (`/workflow add <name>`) and the attached one (`/workflow:<name> <task>`),
    /// which is the colon-delimited shape `/skill` uses so a name is never
    /// confused with a verb.
    ///
    /// A verb is only recognised as the **whole** trailing word, so
    /// `/workflow:smoke remove` deletes while `/workflow:smoke remove the header`
    /// is a task for the recipe — the same rule `/skill` follows.
    pub fn parse(rest: &str) -> Self {
        let rest = rest.trim_start();
        if let Some(rest) = rest.strip_prefix(':') {
            let (name, task) = match rest.split_once(char::is_whitespace) {
                Some((name, task)) => (name.trim(), task.trim_start()),
                None => (rest.trim(), ""),
            };
            if name.is_empty() {
                return Self::Invalid("usage: /workflow:<name> [<task>]".into());
            }
            let name = name.to_string();
            return match task.trim() {
                "edit" => Self::Edit(name),
                "remove" => Self::Remove(name),
                "show" | "use" | "load" => Self::Show(name),
                _ => Self::Invoke(name, task.to_string()),
            };
        }
        let mut words = rest.split_whitespace();
        let Some(verb) = words.next() else {
            return Self::List;
        };
        match verb {
            "list" => Self::List,
            "add" => words
                .next()
                .map(|name| Self::Add(name.into()))
                .unwrap_or_else(|| Self::Invalid("usage: /workflow add <name>".into())),
            "show" => words
                .next()
                .map(|name| Self::Show(name.into()))
                .unwrap_or_else(|| Self::Invalid("usage: /workflow show <name>".into())),
            "edit" => words
                .next()
                .map(|name| Self::Edit(name.into()))
                .unwrap_or_else(|| Self::Invalid("usage: /workflow edit <name>".into())),
            "remove" => words
                .next()
                .map(|name| Self::Remove(name.into()))
                .unwrap_or_else(|| Self::Invalid("usage: /workflow remove <name>".into())),
            // `invoke <name> [<task>]`: the task keeps its spaces, so the line is
            // sliced rather than re-joined from `words`.
            "invoke" => {
                let after = rest["invoke".len()..].trim_start();
                let (name, task) = match after.split_once(char::is_whitespace) {
                    Some((name, task)) => (name, task.trim_start()),
                    None => (after, ""),
                };
                if name.is_empty() {
                    Self::Invalid("usage: /workflow invoke <name> [<task>]".into())
                } else {
                    Self::Invoke(name.to_string(), task.to_string())
                }
            }
            other => Self::Invalid(format!("unknown workflow command '{other}'")),
        }
    }
    pub fn report(&self, store: &WorkflowStore, history: &[ChatMessage]) -> WorkflowReport {
        match self {
            Self::List => match store.list() {
                Ok(items) if items.is_empty() => WorkflowReport::Info(
                    "No workflows. Use /workflow add <name> to draft one from this conversation."
                        .into(),
                ),
                Ok(items) => WorkflowReport::Info(
                    items
                        .into_iter()
                        .map(|item| format!("{} — {}", item.name, item.description))
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
                Err(error) => WorkflowReport::Error(format!("Could not list workflows: {error:#}")),
            },
            Self::Add(name) => match store.workflow_path(name) {
                Err(error) => WorkflowReport::Error(format!("Invalid workflow name: {error:#}")),
                Ok(path) if path.exists() => WorkflowReport::Error(format!(
                    "Workflow '{name}' already exists; use /workflow edit {name}."
                )),
                Ok(_) => WorkflowReport::Draft {
                    name: name.clone(),
                    draft: draft_from_history(history),
                },
            },
            Self::Invoke(name, task) => match store.read(name) {
                Ok(workflow) => WorkflowReport::Invoke(WorkflowInvocation {
                    workflow,
                    task: task.clone(),
                }),
                Err(error) => {
                    WorkflowReport::Error(format!("Could not invoke workflow '{name}': {error:#}"))
                }
            },
            Self::Show(name) => match store.read(name) {
                Ok(workflow) => WorkflowReport::Info(render_workflow(&workflow)),
                Err(error) => {
                    WorkflowReport::Error(format!("Could not read workflow '{name}': {error:#}"))
                }
            },
            Self::Edit(name) => match store.read(name) {
                Ok(workflow) => WorkflowReport::Edit(workflow),
                Err(error) => {
                    WorkflowReport::Error(format!("Could not edit workflow '{name}': {error:#}"))
                }
            },
            Self::Remove(name) => match store.workflow_path(name) {
                Ok(path) if path.exists() => WorkflowReport::Remove(name.clone()),
                Ok(_) => WorkflowReport::Error(format!("Workflow '{name}' not found.")),
                Err(error) => WorkflowReport::Error(format!("Invalid workflow name: {error:#}")),
            },
            Self::Invalid(message) => WorkflowReport::Error(message.clone()),
        }
    }
}
pub fn render_workflow(workflow: &Workflow) -> String {
    let mut out = format!(
        "Workflow {} (v{}): {}\n",
        workflow.name, workflow.version, workflow.description
    );
    for (index, step) in workflow.steps.iter().enumerate() {
        out.push_str(&format!("{}. {}\n", index + 1, step.command));
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowStore {
    root: PathBuf,
}
impl WorkflowStore {
    pub fn default() -> Result<Self> {
        let home = std::env::home_dir().context("could not determine home directory")?;
        Ok(Self::at(home.join(".agents").join("workflows")))
    }
    pub fn at(root: PathBuf) -> Self {
        Self { root }
    }
    pub fn dir(&self) -> &Path {
        &self.root
    }
    pub fn workflow_path(&self, name: &str) -> Result<PathBuf> {
        agents::validate_name(name).with_context(|| format!("invalid workflow name '{name}'"))?;
        Ok(self.root.join(format!("{name}.toml")))
    }
    pub fn read(&self, name: &str) -> Result<Workflow> {
        let path = self.workflow_path(name)?;
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("could not read {}", path.display()))?;
        let workflow: Workflow = toml::from_str(&raw)
            .with_context(|| format!("malformed workflow {}", path.display()))?;
        workflow.validate(name)?;
        Ok(workflow)
    }
    pub fn list(&self) -> Result<Vec<WorkflowInfo>> {
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("could not read {}", self.root.display()));
            }
        };
        let mut workflows = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("toml") {
                continue;
            }
            let Some(name) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            if let Ok(workflow) = self.read(name) {
                workflows.push(WorkflowInfo {
                    name: workflow.name,
                    description: workflow.description,
                });
            }
        }
        workflows.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(workflows)
    }
    pub fn save(&self, workflow: &Workflow) -> Result<()> {
        workflow.validate(&workflow.name)?;
        let path = self.workflow_path(&workflow.name)?;
        fs::create_dir_all(&self.root)?;
        let temp = self
            .root
            .join(format!(".{}.{}.tmp", workflow.name, std::process::id()));
        let raw = toml::to_string_pretty(workflow)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .with_context(|| format!("could not create {}", temp.display()))?;
        file.write_all(raw.as_bytes())?;
        file.sync_all()?;
        match fs::hard_link(&temp, &path) {
            Ok(()) => {
                let _ = fs::remove_file(&temp);
                Ok(())
            }
            Err(error) => {
                let _ = fs::remove_file(&temp);
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    bail!("workflow '{}' already exists", workflow.name)
                } else {
                    Err(error.into())
                }
            }
        }
    }
    pub fn replace(&self, workflow: &Workflow) -> Result<()> {
        workflow.validate(&workflow.name)?;
        let path = self.workflow_path(&workflow.name)?;
        if !path.exists() {
            bail!("workflow '{}' not found", workflow.name);
        }
        let temp = self
            .root
            .join(format!(".{}.{}.tmp", workflow.name, std::process::id()));
        fs::write(&temp, toml::to_string_pretty(workflow)?)?;
        fs::rename(&temp, &path)?;
        Ok(())
    }
    pub fn remove(&self, name: &str) -> Result<bool> {
        let path = self.workflow_path(name)?;
        match fs::remove_file(path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
}
