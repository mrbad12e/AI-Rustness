//! State and labels for the interactive agent creation form.

use permissions::Rule;

use super::util::default_permissions;

/// State for the interactive agent creation form (`/agents add` in the TUI).
#[derive(Debug, Clone, Default)]
pub struct AgentForm {
    pub step: AgentFormStep,
    pub name: String,
    pub description: String,
    /// `None` keeps the session default.
    pub model: Option<String>,
    pub provider: Option<String>,
    pub system_prompt: String,
    pub generating: bool,
    /// Permission rules selected at step 6.
    pub permissions: Vec<Rule>,
    /// Index of the highlighted permission row in step 6.
    pub permission_selected: usize,
    /// Error message shown at the top of the current step.
    pub error: Option<String>,
    /// Whether "allow all" is selected at the permissions step.
    pub allow_all: bool,
}

/// Which screen of the agent creation form is currently shown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AgentFormStep {
    /// Enter the agent's name.
    #[default]
    Name,
    /// Enter a brief description.
    Description,
    /// Enter a preferred model (blank = none).
    Model,
    /// Enter a preferred provider (blank = none).
    Provider,
    /// AI generates a system prompt from name + description; user reviews/edits.
    Generate,
    /// Review all fields before choosing permissions.
    Review,
    /// Choose which permissions to grant.
    Permissions,
    /// Form complete; the caller saves the agent.
    Done,
}

impl AgentForm {
    /// Starts a new form at the name step.
    pub fn start() -> Self {
        Self {
            step: AgentFormStep::Name,
            permissions: default_permissions(),
            ..Default::default()
        }
    }

    /// Returns the help line shown at the bottom of the current step.
    pub fn help(&self) -> String {
        match self.step {
            AgentFormStep::Name => {
                "Agent name (letters, digits, '-', '_', max 64 chars). Enter next, Esc cancel."
                    .to_string()
            }
            AgentFormStep::Description => {
                "Brief description (blank ok). Enter next, Shift-Enter newline, Esc cancel."
                    .to_string()
            }
            AgentFormStep::Model => {
                "Preferred model (blank = keep session default). Enter next, Esc cancel."
                    .to_string()
            }
            AgentFormStep::Provider => {
                "Preferred provider (blank = keep session default). Enter next, Esc cancel."
                    .to_string()
            }
            AgentFormStep::Generate => {
                "Edit the AI-generated prompt. Enter next, Shift-Enter newline, Esc cancel."
                    .to_string()
            }
            AgentFormStep::Review => {
                "Review everything. Enter choose permissions, ←/h back, Esc cancel.".to_string()
            }
            AgentFormStep::Permissions => {
                "↑/↓ move, Space toggle allow/deny, A toggle allow-all, Enter save, ←/h back, Esc cancel."
                    .to_string()
            }
            AgentFormStep::Done => "Ready to save. Press a key to create the agent and return.".to_string(),
        }
    }

    /// The step's name, shown in the form's title bar.
    pub fn step_label(&self) -> &'static str {
        self.step.label()
    }

    /// The step's position in the seven-step flow, for the header line.
    pub fn step_number(&self) -> usize {
        self.step.number()
    }
}

impl AgentFormStep {
    pub fn label(self) -> &'static str {
        match self {
            AgentFormStep::Name => "Name",
            AgentFormStep::Description => "Description",
            AgentFormStep::Model => "Preferred Model",
            AgentFormStep::Provider => "Preferred Provider",
            AgentFormStep::Generate => "System Prompt",
            AgentFormStep::Review => "Review",
            AgentFormStep::Permissions => "Permissions",
            AgentFormStep::Done => "Saved",
        }
    }

    pub fn number(self) -> usize {
        match self {
            AgentFormStep::Name => 1,
            AgentFormStep::Description => 2,
            AgentFormStep::Model => 3,
            AgentFormStep::Provider => 4,
            AgentFormStep::Generate => 5,
            AgentFormStep::Review => 6,
            AgentFormStep::Permissions | AgentFormStep::Done => 7,
        }
    }
}
