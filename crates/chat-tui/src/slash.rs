use super::*;

pub(super) fn set_thinking(
    desired: bool,
    options: &mut SessionOptions,
    store: &mut Store,
    session: &Session,
    app: &mut App,
) -> Result<()> {
    options.thinking = desired;
    store.update_options(&session.id, &options.to_json())?;
    app.set_thinking(desired);
    app.apply(Update::Info(format!(
        "Thinking mode {}.",
        if desired { "ON" } else { "OFF" }
    )));
    Ok(())
}

pub(super) fn set_stream(
    desired: bool,
    options: &mut SessionOptions,
    store: &mut Store,
    session: &Session,
    app: &mut App,
) -> Result<()> {
    options.stream = desired;
    store.update_options(&session.id, &options.to_json())?;
    app.set_stream(desired);
    app.apply(Update::Info(format!(
        "Streaming mode {}.",
        if desired { "ON" } else { "OFF" }
    )));
    Ok(())
}

/// Reconciles the terminal's mouse reporting with the app's flag and says what
/// changed.
///
/// Ctrl-G and `/mouse` both end up here, so the app flag, the terminal mode, and
/// the message can never disagree: the flag is the single source of truth and the
/// terminal is only ever told what the app already believes.
pub(super) fn apply_mouse_capture(app: &mut App, terminal: &mut Terminal) {
    let enabled = app.mouse_capture();
    match terminal.set_mouse_capture(enabled) {
        Ok(()) => app.apply(Update::Info(if enabled {
            "Mouse capture ON: wheel scroll and click-to-collapse work; Ctrl-G or /mouse off releases the mouse for text selection.".to_string()
        } else {
            // The bypass matters: most terminals select natively while a
            // modifier is held, which is the option that never collides with an
            // editor binding. Inside tmux the harness's requests are proxied and
            // tmux keeps the drag for its own copy-mode, so Shift is required
            // there — hence the explicit caveat rather than a bare "Shift+drag".
            "Mouse capture OFF: drag to select and copy with the terminal; inside tmux hold Shift (tmux keeps the drag). /mouse on or Ctrl-G restores wheel/click handling.".to_string()
        })),
        Err(error) => {
            // Keep the UI flag in sync if the terminal rejected the change.
            app.set_mouse_capture(!enabled);
            app.apply(Update::Error(format!(
                "Could not change mouse capture: {}",
                error
            )));
        }
    }
}

/// Resolves a `/mouse [on|off]` argument against the current state and applies
/// it.
pub(super) fn set_mouse_capture(request: ToggleArg, app: &mut App, terminal: &mut Terminal) {
    let desired = match request {
        ToggleArg::Toggle => !app.mouse_capture(),
        ToggleArg::On => true,
        ToggleArg::Off => false,
        ToggleArg::Invalid(value) => {
            app.apply(Update::Error(format!(
                "Unknown value '{}'. Usage: /mouse [on|off]",
                value
            )));
            return;
        }
    };
    app.set_mouse_capture(desired);
    apply_mouse_capture(app, terminal);
}

/// Applies one slash command to the UI. Returns `true` when the caller should
/// run `/compact` (it needs the chat client and the live history).
pub(super) fn handle_command(
    input: &str,
    options: &mut SessionOptions,
    store: &mut Store,
    session: &Session,
    app: &mut App,
    history_len: usize,
    terminal: &mut Terminal,
) -> Result<CommandOutcome> {
    let Some(command) = Command::parse(input) else {
        return Ok(CommandOutcome::None);
    };

    match command {
        Command::Compact => return Ok(CommandOutcome::Compact),
        Command::Dream => return Ok(CommandOutcome::Dream),
        // A bare `/memorize` is a usage error, not a silent pass: the task is what
        // the gather stage searches for.
        Command::Memorize(task) => {
            if task.trim().is_empty() {
                app.apply(Update::Error(
                    "Usage: /memorize <task> — for example /memorize \"the bwrap sandbox fix\"."
                        .to_string(),
                ));
            } else {
                return Ok(CommandOutcome::Memorize(task));
            }
        }
        Command::Clear => return Ok(CommandOutcome::Clear),
        Command::Memory(action) => return Ok(CommandOutcome::Memory(action)),
        Command::Rewind => open_rewind(store, &session.id, app),
        Command::Init => {
            match repl::init_project() {
                Ok(path) => app.apply(Update::Info(format!(
                    "Project instructions initialized at {}. Edit that file to describe the project for coding agents.",
                    path.display()
                ))),
                Err(error) => app.apply(Update::Error(format!(
                    "Could not initialize project: {}",
                    error
                ))),
            }
        }
        Command::Doctor => return Ok(CommandOutcome::Doctor),
        Command::Export(request) => return Ok(CommandOutcome::Export(request)),
        Command::Import(path) => return Ok(CommandOutcome::Import(path)),
        Command::Review(path) => return Ok(CommandOutcome::Review(path)),
        Command::Loop(request) => {
            if request.task.trim().is_empty() {
                app.apply(Update::Error(format!(
                    "Usage: /loop [<iterations>] <task> (iterations default {}, max {})",
                    commands::DEFAULT_LOOP_ITERATIONS,
                    commands::MAX_LOOP_ITERATIONS
                )));
            } else {
                return Ok(CommandOutcome::Loop(request));
            }
        }
        Command::History => {
            app.apply(Update::Info(format!(
                "{} messages in this session. Use ↑/↓, PgUp/PgDn, Shift-↑/↓, or Ctrl-Home/Ctrl-End to scroll. /sessions opens the session picker. Shift-Enter adds a newline to the input.",
                history_len
            )));
        }
        Command::Sessions => {
            open_session_picker(store, app);
        }
        Command::Skill(subcommand) => match commands::skill_report(&subcommand) {
            commands::SkillReport::Info(text) => app.apply(Update::Info(text)),
            commands::SkillReport::Error(text) => app.apply(Update::Error(text)),
            commands::SkillReport::Edit(name) => return Ok(CommandOutcome::SkillEdit(name)),
            commands::SkillReport::Remove(name) => {
                app.apply(Update::Info(format!(
                    "Remove skill '{}' and its directory? Type 'y' to confirm, anything else to cancel.",
                    name
                )));
                return Ok(CommandOutcome::SkillRemove(name));
            }
            // The skill file is already read and the prompt composed; the caller
            // runs the turn, because it owns the client and the live event loop.
            commands::SkillReport::Invoke(invocation) => {
                return Ok(CommandOutcome::SkillInvoke(invocation));
            }
        },
        Command::Agent(subcommand) => match subcommand {
            commands::AgentSubcommand::List => {
                match agent_store_list(app) {
                    Ok(()) => {}
                    Err(error) => app.apply(Update::Error(format!(
                        "Could not list agents: {:#}",
                        error
                    ))),
                }
            }
            commands::AgentSubcommand::Show(name) => {
                match agent_store_show(&name, app) {
                    Ok(()) => {}
                    Err(error) => app.apply(Update::Error(format!(
                        "Could not show agent '{}': {:#}",
                        name, error
                    ))),
                }
            }
            commands::AgentSubcommand::Activate(name) => {
                return Ok(CommandOutcome::AgentActivated(name));
            }
            commands::AgentSubcommand::Add(name) => match agent_store_contains(&name) {
                Ok(true) => app.apply(Update::Info(format!(
                    "Agent '{}' already exists. Use /agents edit <name> in the REPL to change it.",
                    name
                ))),
                Ok(false) => {
                    app.start_agent_form();
                    // Seed the name field with the name from the command line.
                    if let Some(form) = app.agent_form_mut() {
                        form.name = name.clone();
                        app.set_input(&name);
                    }
                }
                Err(error) => app.apply(Update::Error(format!(
                    "Could not check for an existing agent named '{}': {:#}",
                    name, error
                ))),
            },
            commands::AgentSubcommand::Remove(_name) => {
                app.apply(Update::Info(
                    "Agent removal is not yet available in the TUI. Use /agents remove <name> in the REPL."
                        .to_string(),
                ));
            }
            commands::AgentSubcommand::Edit(_name) => {
                app.apply(Update::Info(
                    "Agent editing is not yet available in the TUI. Use /agents edit <name> in the REPL."
                        .to_string(),
                ));
            }
            commands::AgentSubcommand::Unknown(usage) => {
                app.apply(Update::Error(format!(
                    "Unknown agent command '{}'. Try /help.",
                    usage
                )));
            }
        },
        Command::New => {
            app.apply(Update::Info("Starting a new conversation session...".to_string()));
            return Ok(CommandOutcome::New);
        }
        Command::Help => {
            app.apply(Update::Info(format!(
                "{}\n\nTUI: Enter send · Shift-Enter newline · ↑↓/PgUp/PgDn scroll · Shift-↑/↓ half page · Ctrl-Home/End top/bottom · Ctrl-C quit · type / for commands\nMouse: /mouse off (or Ctrl-G) releases capture so drag selects and copies; Shift+drag always bypasses capture, including inside tmux",
                help_text()
            )));
        }
        Command::Stream(ToggleArg::Toggle) => {
            set_stream(!options.stream, options, store, session, app)?;
        }
        Command::Stream(ToggleArg::On) => {
            set_stream(true, options, store, session, app)?;
        }
        Command::Stream(ToggleArg::Off) => {
            set_stream(false, options, store, session, app)?;
        }
        Command::Stream(ToggleArg::Invalid(value)) => {
            app.apply(Update::Error(format!(
                "Unknown value '{}'. Usage: /stream [on|off]",
                value
            )));
        }
        Command::Thinking(ToggleArg::Toggle) => {
            set_thinking(!options.thinking, options, store, session, app)?;
        }
        Command::Thinking(ToggleArg::On) => {
            set_thinking(true, options, store, session, app)?;
        }
        Command::Thinking(ToggleArg::Off) => {
            set_thinking(false, options, store, session, app)?;
        }
        Command::Thinking(ToggleArg::Invalid(value)) => {
            app.apply(Update::Error(format!(
                "Unknown value '{}'. Usage: /thinking [on|off]",
                value
            )));
        }
        Command::Mouse(request) => set_mouse_capture(request, app, terminal),
        Command::Provider => return Ok(CommandOutcome::Provider),
        Command::Models => return Ok(CommandOutcome::Models),
        Command::Mcp(action) => return Ok(CommandOutcome::Mcp(action)),
        Command::Schedule(action) => {
            return Ok(CommandOutcome::Schedule(action));
        }
        Command::Cost(action) => return Ok(CommandOutcome::Cost(action)),
        Command::Decide(n) => return Ok(CommandOutcome::Decide(n)),
        Command::Unknown(name) => {
            app.apply(Update::Error(format!(
                "Unknown command '{}'. Try /help.",
                name
            )));
        }
    }

    Ok(CommandOutcome::None)
}

/// Outcome of handling a slash command in the TUI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CommandOutcome {
    None,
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
    /// Answer the pending decision by its number; the caller calls
    /// `decision::decision_api().answer_by_number(n)`.
    Decide(usize),
}

