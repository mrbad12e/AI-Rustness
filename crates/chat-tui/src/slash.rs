use super::*;
use commands::Command;

/// Applies one slash command.
///
/// Returns the work that needs the live loop — a turn, the model client, or a
/// confirmation — which [`ChatSession::run_command`] then performs. Commands that
/// are pure UI stay here.
impl ChatSession<'_> {
    pub(super) fn handle_command(&mut self, input: &str) -> Result<CommandOutcome> {
        let Some(command) = Command::parse(input) else {
            return Ok(CommandOutcome::None);
        };
        match command {
            Command::Compact => return Ok(CommandOutcome::Compact),
            Command::Dream => return Ok(CommandOutcome::Dream),
            // A bare `/memorize` is a usage error, not a silent pass: the task is
            // what the gather stage searches for.
            Command::Memorize(task) => {
                if task.trim().is_empty() {
                    self.app().apply(Update::Error(
                        "Usage: /memorize <task> — for example /memorize \"the bwrap sandbox fix\"."
                            .to_string(),
                    ));
                } else {
                    return Ok(CommandOutcome::Memorize(task));
                }
            }
            Command::Clear => return Ok(CommandOutcome::Clear),
            Command::Memory(action) => return Ok(CommandOutcome::Memory(action)),
            Command::Rewind => self.open_rewind(),
            Command::Init => return Ok(CommandOutcome::Init),
            Command::Doctor => return Ok(CommandOutcome::Doctor),
            Command::Embed(action) => return Ok(CommandOutcome::Embed(action)),
            Command::Export(request) => return Ok(CommandOutcome::Export(request)),
            Command::Import(path) => return Ok(CommandOutcome::Import(path)),
            Command::Review(path) => return Ok(CommandOutcome::Review(path)),
            Command::Loop(request) => {
                if request.task.trim().is_empty() {
                    self.app().apply(Update::Error(format!(
                        "Usage: /loop [<iterations>] <task> (iterations default {}, max {})",
                        commands::DEFAULT_LOOP_ITERATIONS,
                        commands::MAX_LOOP_ITERATIONS
                    )));
                } else {
                    return Ok(CommandOutcome::Loop(request));
                }
            }
            Command::History => {
                self.info(format!(
                    "{} messages in this session. Use ↑/↓, PgUp/PgDn, Shift-↑/↓, or Ctrl-Home/Ctrl-End to scroll. /sessions opens the session picker. Shift-Enter adds a newline to the input.",
                    self.history().len()
                ));
            }
            Command::Sessions => self.open_session_picker(),
            Command::Workflow(action) => {
                let Ok(store) = commands::WorkflowStore::default() else {
                    return Ok(CommandOutcome::None);
                };
                match action.report(&store, self.history()) {
                    commands::WorkflowReport::Info(text) => self.info(text),
                    commands::WorkflowReport::Error(text) => self.error(text),
                    commands::WorkflowReport::Draft { name, draft } => {
                        return Ok(CommandOutcome::WorkflowDraft { name, draft })
                    }
                    commands::WorkflowReport::Edit(workflow) => {
                        return Ok(CommandOutcome::WorkflowEdit(workflow))
                    }
                    commands::WorkflowReport::Remove(name) => {
                        self.info(format!(
                            "Remove workflow '{}'? Type 'y' to confirm, anything else to cancel.",
                            name
                        ));
                        return Ok(CommandOutcome::WorkflowRemove(name));
                    }
                    commands::WorkflowReport::Invoke(invocation) => {
                        return Ok(CommandOutcome::WorkflowInvoke(invocation));
                    }
                }
            }
            Command::Skill(subcommand) => {
                let Ok(store) = commands::SkillStore::default() else {
                    return Ok(CommandOutcome::None);
                };
                match subcommand.report(&store) {
                    commands::SkillReport::Info(text) => self.info(text),
                    commands::SkillReport::Error(text) => self.error(text),
                    commands::SkillReport::Edit(name) => {
                        return Ok(CommandOutcome::SkillEdit(name))
                    }
                    commands::SkillReport::Remove(name) => {
                        self.info(format!(
                            "Remove skill '{}' and its directory? Type 'y' to confirm, anything else to cancel.",
                            name
                        ));
                        return Ok(CommandOutcome::SkillRemove(name));
                    }
                    // The skill file is already read and the prompt composed; the
                    // caller runs the turn, because it owns the client and the loop.
                    commands::SkillReport::Invoke(invocation) => {
                        return Ok(CommandOutcome::SkillInvoke(invocation));
                    }
                }
            }
            Command::Agent(subcommand) => match subcommand {
                commands::AgentSubcommand::List => match agent_store_list(self.app()) {
                    Ok(()) => {}
                    Err(error) => {
                        self.error(format!("Could not list agents: {:#}", error));
                    }
                },
                commands::AgentSubcommand::Show(name) => match agent_store_show(&name, self.app()) {
                    Ok(()) => {}
                    Err(error) => {
                        self.error(format!("Could not show agent '{}': {:#}", name, error));
                    }
                },
                commands::AgentSubcommand::Activate(name) => {
                    return Ok(CommandOutcome::AgentActivated(name));
                }
                commands::AgentSubcommand::Add(name) => match agent_store_contains(&name) {
                    Ok(true) => self.info(format!(
                        "Agent '{}' already exists. Use /agents edit <name> in the REPL to change it.",
                        name
                    )),
                    Ok(false) => {
                        self.app().start_agent_form();
                        if let Some(form) = self.app().agent_form_mut() {
                            form.name = name.clone();
                            self.app().set_input(&name);
                        }
                    }
                    Err(error) => self.error(format!(
                        "Could not check for an existing agent named '{}': {:#}",
                        name, error
                    )),
                },
                // Removal and editing stay REPL-only: the form cannot edit an
                // existing agent's fields, and deleting one needs a confirmation
                // the TUI form has no screen for.
                commands::AgentSubcommand::Remove(_) | commands::AgentSubcommand::Edit(_) => {
                    self.info(
                        "Agent editing and removal are not yet available in the TUI. Use /agents in the REPL."
                            .to_string(),
                    );
                }
                commands::AgentSubcommand::Unknown(usage) => {
                    self.error(format!("Unknown agent command '{}'. Try /help.", usage));
                }
            },
            Command::New => {
                self.info("Starting a new conversation session...".to_string());
                return Ok(CommandOutcome::New);
            }
            Command::Help => {
                self.info(format!(
                    "{}\n\nTUI: Enter send · Shift-Enter newline · ↑↓/PgUp/PgDn scroll · Shift-↑/↓ half page · Ctrl-Home/End top/bottom · Ctrl-C quit · type / for commands\nDrag the main transcript to select and copy on release (OSC 52); Shift-drag keeps the terminal's native selection, and the side pane and scrollbar are excluded.",
                    help_text()
                ));
            }
            Command::Stream(request) => return self.toggle_stream(request),
            Command::Thinking(request) => return self.toggle_thinking(request),
            Command::Effort(level) => {
                if level.is_empty() {
                    let effort = self.options.effort.map_or_else(
                        || "provider default".to_string(),
                        |effort| effort.to_string(),
                    );
                    let note = if self.options.thinking {
                        self.options.effort.and_then(|_| {
                            chat::effective_effort_note(
                                chat::Dialect::parse(&self.session.dialect),
                                &self.session.base_url,
                                &self.session.model,
                                self.options.reasoning_adapter,
                                &self.options,
                            )
                        })
                    } else {
                        None
                    };
                    self.info(format!(
                        "Effort: {effort} (thinking {}).{}",
                        if self.options.thinking { "ON" } else { "OFF" },
                        note.map(|note| format!(" {note}.")).unwrap_or_default()
                    ));
                    return Ok(CommandOutcome::None);
                }

                let mut options = self.options.clone();
                options.set_effort(&level).map_err(anyhow::Error::msg)?;
                let id = self.session.id.clone();
                self.store().update_options(&id, &options.to_json())?;
                self.options = options;
                let thinking = self.options.thinking;
                self.app().set_thinking(thinking);
                self.sync_effort_status();
                let note = chat::effective_effort_note(
                    chat::Dialect::parse(&self.session.dialect),
                    &self.session.base_url,
                    &self.session.model,
                    self.options.reasoning_adapter,
                    &self.options,
                );
                self.info(commands::effort_confirmation(
                    level.to_ascii_lowercase().as_str(),
                    thinking,
                    note.as_deref(),
                ));
            }
            Command::Provider => return Ok(CommandOutcome::Provider),
            Command::Models => return Ok(CommandOutcome::Models),
            Command::Mcp(action) => return Ok(CommandOutcome::Mcp(action)),
            Command::Schedule(action) => return Ok(CommandOutcome::Schedule(action)),
            Command::Cost(action) => return Ok(CommandOutcome::Cost(action)),
            Command::Admin(action) => return Ok(CommandOutcome::Admin(action)),
            Command::Decide(n) => return Ok(CommandOutcome::Decide(n)),
            Command::Unknown(name) => {
                self.error(format!("Unknown command '{}'. Try /help.", name));
            }
        }

        Ok(CommandOutcome::None)
    }

    /// Persist a `/thinking` or `/stream` choice on the session row and mirror
    /// it to the screen.
    fn set_flag(&mut self, desired: bool, thinking: bool) -> Result<()> {
        if thinking {
            self.options.thinking = desired;
        } else {
            self.options.stream = desired;
        }
        let (id, json) = (self.session.id.clone(), self.options.to_json());
        self.store().update_options(&id, &json)?;
        if thinking {
            self.app().set_thinking(desired);
            self.sync_effort_status();
        } else {
            self.app().set_stream(desired);
        }
        if !thinking {
            self.info(format!(
                "Streaming mode {}.",
                if desired { "ON" } else { "OFF" }
            ));
            return Ok(());
        }
        let note = if desired {
            self.options.effort.map(|level| format!(" at {level}"))
        } else {
            None
        };
        self.info(match (desired, note) {
            (true, Some(note)) => format!("Thinking mode ON{}.", note),
            (true, None) => "Thinking mode ON (provider default effort).".to_string(),
            (false, Some(note)) => {
                format!("Thinking mode OFF; saved effort{note} will be restored when turned on.")
            }
            (false, None) => "Thinking mode OFF.".to_string(),
        });
        Ok(())
    }

    /// Resolve a `[on|off]` toggle argument against the current flag, refusing an
    /// unknown value rather than silently ignoring it.
    fn resolve_toggle(
        &mut self,
        request: ToggleArg,
        thinking: bool,
        usage: &str,
    ) -> Result<Option<bool>> {
        match request {
            ToggleArg::Toggle => Ok(Some(if thinking {
                !self.options().thinking
            } else {
                !self.options().stream
            })),
            ToggleArg::On => Ok(Some(true)),
            ToggleArg::Off => Ok(Some(false)),
            ToggleArg::Invalid(value) => {
                self.error(format!("Unknown value '{}'. Usage: {}", value, usage));
                Ok(None)
            }
        }
    }

    fn toggle_stream(&mut self, request: ToggleArg) -> Result<CommandOutcome> {
        if let Some(desired) = self.resolve_toggle(request, false, "/stream [on|off]")? {
            self.set_flag(desired, false)?;
        }
        Ok(CommandOutcome::None)
    }

    fn toggle_thinking(&mut self, request: ToggleArg) -> Result<CommandOutcome> {
        if let Some(desired) = self.resolve_toggle(
            request,
            true,
            "/thinking [on|off|none|minimal|low|medium|high|xhigh|max|default]",
        )? {
            self.set_flag(desired, true)?;
        }
        Ok(CommandOutcome::None)
    }
}

/// Outcome of handling a slash command in the TUI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CommandOutcome {
    None,
    Init,
    Compact,
    /// Curate notes into memory; the caller owns the model request.
    Dream,
    /// Consolidate and prune memory against this session's work; the caller owns
    /// the model request and the confirmation prompt.
    Memorize(String),
    /// Write `HANDOFF.md` and start a fresh session; the caller owns the turn and
    /// the reset.
    Clear,
    /// Show or prune curated memory; the caller owns the store.
    Memory(commands::MemoryAction),
    New,
    /// Activate an agent; carries the agent name.
    AgentActivated(String),
    /// Run the local diagnostics plus the model probe; the caller owns the
    /// client and prints the report as one replacing block.
    Doctor,
    /// Index the optional semantic search layer, or report its status; the caller
    /// owns the store, the endpoint and the client.
    Embed(commands::EmbedAction),
    /// Write this transcript to a file; carries the parsed request.
    Export(commands::ExportRequest),
    /// Start a new session from an exported transcript and adopt it; carries the
    /// file path.
    Import(PathBuf),
    /// Show the provider menu and switch when the user picks one.
    Provider,
    /// List the current provider's models.
    Models,
    /// Review code at the given path; carries the path (or None for cwd).
    Review(Option<String>),
    /// Run the task across several turns; the caller owns the turn runner.
    Loop(commands::LoopRequest),
    /// `/skill:<name> remove` is waiting for a `y` confirmation.
    SkillRemove(String),
    /// Open a skill's `SKILL.md` in `$EDITOR`; the caller owns the terminal.
    SkillEdit(String),
    /// `/workflow add` proposed a draft; the caller shows the review and takes
    /// the confirmation from the input line.
    WorkflowDraft {
        name: String,
        draft: commands::WorkflowDraft,
    },
    /// `/workflow edit` wants `$EDITOR` on the saved TOML; the caller owns the
    /// terminal release.
    WorkflowEdit(commands::Workflow),
    /// `/workflow remove` is waiting for a `y` confirmation.
    WorkflowRemove(String),
    /// Run a saved recipe through an ordinary turn; the caller owns the turn
    /// runner.
    WorkflowInvoke(commands::WorkflowInvocation),
    /// Run a turn under an installed skill; the caller owns the turn runner.
    SkillInvoke(commands::SkillInvocation),
    /// Discover or install an MCP server from the Official MCP Registry; the
    /// caller owns the registry client and manifest directory.
    Mcp(commands::McpAction),
    /// List, create, run, or inspect scheduled jobs; the caller owns the store and
    /// the model request `run` needs.
    Schedule(commands::ScheduleAction),
    /// Report token usage and its estimated cost; the caller owns the store and
    /// reads the price table from the project config.
    Cost(commands::CostAction),
    /// Report administrative-request settings and their audit trail; the caller
    /// owns the store and reads the user's config file.
    Admin(commands::AdminAction),
    /// Answer the pending decision by its number; the caller calls
    /// `decision::decision_api().answer_by_number(n)`.
    Decide(usize),
}
