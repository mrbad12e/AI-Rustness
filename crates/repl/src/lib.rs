//! Interactive REPL: reads prompts, dispatches slash commands, and drives one
//! chat turn at a time. All conversation logic lives in the `chat` crate.

use agents::{Agent, AgentStore};
use anyhow::Result;
use chat::{
    CancelToken, ChatMessage, ChatObserver, PrintObserver, Role, SessionOptions, Steering,
    initial_history, run_turn,
};
use commands::{Handled, handle, is_command, is_exit, print_history};
use permissions::{Approval, ApprovalRequest, Approver, DenyApprover};
use reqwest::Client;
use store::{NewMessage, NewSession, Session, Store};

use app::config::{self, AgentsConfig, load_config, save_provider_config};
use app::dream;
use app::mcp_cmd::{mcp_add, mcp_inspect, mcp_list, mcp_remove, mcp_search};
use app::memory::{edit_memory_by_prefix, memory_report, remove_memory_by_prefix, short_id};
use app::mentions::{self, expand_with_installed_agents};
use app::models::fetch_models_timeout;
use app::prompt::{prompt, prompt_or_eof};
use app::{prompt_parts, remember_active, short_session_id};
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;

mod agent_cli;
mod knowledge;
mod loop_run;
mod project;
mod provider;
mod review;
pub mod schedule;
mod session;
mod skill;
mod turn;
mod usage;

pub use agent_cli::*;
pub use knowledge::*;
pub use loop_run::*;
pub use project::*;
use provider::*;
use review::*;
pub use session::*;
use skill::*;
use turn::{StdinApprover, StdinDecisionResponder};
pub use usage::record_usage;

async fn handle_mcp(action: commands::McpAction) -> Result<String, String> {
    match action {
        commands::McpAction::Search(term) => mcp_search(&term).await,
        commands::McpAction::Inspect(name) => mcp_inspect(&name).await,
        commands::McpAction::Add { name, global } => {
            let scope = if global {
                app::mcp_cmd::Scope::Global
            } else {
                app::mcp_cmd::Scope::Project
            };
            mcp_add(&name, scope).await
        }
        commands::McpAction::List => mcp_list(),
        commands::McpAction::Remove(name) => mcp_remove(&name),
        commands::McpAction::Unknown(message) => Err(message),
    }
}

/// The skill invocation in a one-line prompt, or `None` when the prompt is
/// ordinary text.
///
/// Only `/skill` reaches this: every other `/`-command keeps its existing
/// meaning in `--prompt` (a literal message), and widening that here would make
/// `--prompt "/help"` a different program from today's.
fn skill_invocation_from_line(text: &str) -> Option<commands::SkillInvocation> {
    let store = commands::SkillStore::default().ok()?;
    match commands::Command::parse(text) {
        Some(commands::Command::Skill(subcommand)) => match subcommand.report(&store) {
            commands::SkillReport::Invoke(invocation) => Some(invocation),
            commands::SkillReport::Error(message) => {
                eprintln!("{}", message);
                None
            }
            // `list`, `show`, `edit`, `remove`: management, not a turn. Leaving
            // them as text would send `/skill list` to the model as prose.
            _ => {
                eprintln!(
                    "--prompt: only /skill:<name> <task> runs a skill; use the interactive \
                     session for /skill list, show, edit, and remove."
                );
                None
            }
        },
        _ => None,
    }
}

/// Appends one user message and runs the tool loop with plain stdout output.
/// Shared by the REPL and the `--prompt` one-shot mode.
///
/// A `--prompt` naming a single `/skill:<name> <task>` line is run as that skill
/// invocation, so a skill is usable from a script or a schedule and not only
/// from the interactive loop. The spelling is strict on purpose: one command
/// line only, because `--prompt` sends everything else as ordinary text and
/// quietly changing that for some inputs would be worse than not supporting it.
#[allow(clippy::too_many_arguments)]
pub async fn run_once(
    client: &Client,
    session: &mut Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    text: &str,
) -> Result<()> {
    // `--prompt` never reads stdin, so an `ask` verdict fails closed here, and
    // `decision_ask` must fail *open*: with no responder and no listener
    // installed the process is not interactive, so the tool returns its
    // "no human is available" line instead of blocking for the default timeout.
    // Clearing both is what guarantees that for every one-shot caller
    // (`--prompt`, a schedule, `--tui --prompt`), even after an earlier turn in
    // the same process installed a responder.
    decision::decision_api().set_responder(None);
    decision::decision_api().set_listener(None);
    let mut approver = DenyApprover;
    let cancel = CancelToken::default();
    if let Some(invocation) = skill_invocation_from_line(text) {
        return run_skill(
            client,
            session,
            api_key,
            options,
            history,
            next_seq,
            store,
            invocation,
            &mut PrintObserver::default(),
            &mut approver,
            &cancel,
        )
        .await;
    }
    run_once_with(
        client,
        session,
        api_key,
        options,
        history,
        next_seq,
        store,
        text,
        &mut PrintObserver::default(),
        &mut approver,
        &Steering::default(),
        &cancel,
    )
    .await
}

/// Same as [`run_once`], but reports output through a custom observer (used by
/// the TUI so nothing writes to stdout behind the alternate screen).
#[allow(clippy::too_many_arguments)]
pub async fn run_once_with(
    client: &Client,
    session: &mut Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    text: &str,
    observer: &mut dyn ChatObserver,
    approver: &mut dyn Approver,
    steering: &Steering,
    cancel: &CancelToken,
) -> Result<()> {
    run_once_report(
        client, session, api_key, options, history, next_seq, store, text, observer, approver,
        steering, cancel,
    )
    .await
    .map(|_| ())
}

/// Same as [`run_once_with`], but hands back the [`chat::TurnReport`].
///
/// A normal interactive turn only needs the transcript; `/loop` also needs to
/// know whether the turn was cancelled, failed, and how many tool calls it ran,
/// so it can stop instead of spending its remaining iterations on the same
/// error.
#[allow(clippy::too_many_arguments)]
pub async fn run_once_report(
    client: &Client,
    session: &mut Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    text: &str,
    observer: &mut dyn ChatObserver,
    approver: &mut dyn Approver,
    steering: &Steering,
    cancel: &CancelToken,
) -> Result<chat::TurnReport> {
    // Resolve `@<name>` against the installed agents, not just the filesystem:
    // this is the path every normal turn takes, so using the plain expander here
    // made `@explorer` warn "no file, directory, or agent" even though the agent
    // existed and the `@` palette offered it.
    //
    // `@mcp:<name>` goes through the same call: it connects the server, attaches
    // what it listed, and adds the per-tool allow rules to the session (see
    // `mentions::expand_and_activate`). Session-scoped, so nothing is restored.
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let expanded = crate::mentions::expand_and_activate(text, &cwd, session, store).await;
    for warning in &expanded.warnings {
        observer.warning(warning);
    }

    // `@skill:<name> <task>` is an invocation, not a prompt: the expander removed
    // the token and handed back the skill, so the turn runs under its instructions.
    // Composing here rather than in each front end is what keeps the TUI and the
    // REPL on the same behaviour — this is the one path every typed turn takes.
    // A skill mention is expanded once: the block wraps the already-expanded task,
    // so text inside a `SKILL.md` is never re-read as a mention.
    let composed;
    let text = if let Some(skill) = expanded.skills.first() {
        composed = skill.prompt(&expanded.text);
        observer.info(&format!("Running skill '{}' from {}", skill.name, skill.path));
        composed.as_str()
    } else {
        expanded.text.as_str()
    };

    submit_turn(
        client, session, api_key, options, history, next_seq, store, text, observer, approver,
        steering, cancel,
    )
    .await
}

/// Appends an already-composed user message and runs the turn over it.
///
/// Split out of [`run_once_report`] because a `/skill` invocation hands over a
/// finished prompt: the skill's `SKILL.md`, the task, and the expanded
/// attachments are assembled by the caller, and running the `@` expander over
/// the result would treat text inside the skill file as mentions.
#[allow(clippy::too_many_arguments)]
pub async fn submit_turn(
    client: &Client,
    session: &mut Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    text: &str,
    observer: &mut dyn ChatObserver,
    approver: &mut dyn Approver,
    steering: &Steering,
    cancel: &CancelToken,
) -> Result<chat::TurnReport> {
    history.push(ChatMessage::new(Role::USER, text.to_string()));
    store.append_message(&session.id, *next_seq, &NewMessage::user(text))?;
    *next_seq += 1;

    run_turn(
        client, session, api_key, options, history, next_seq, store, observer, approver, steering,
        cancel,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn run_chat(
    client: &Client,
    session: &Session,
    api_key: &mut String,
    cfg: &AgentsConfig,
    store: &mut Store,
    mut options: SessionOptions,
    mut history: Vec<ChatMessage>,
    mut next_seq: i64,
) -> Result<()> {
    let mut current_session = session.clone();
    print_history(&history);
    println!(
        "Chatting with model '{}' (session {}, thinking: {}, stream: {}, native tools: ON). Type /help for commands, /quit to exit.",
        current_session.model,
        current_session.id,
        if options.thinking { "ON" } else { "OFF" },
        if options.stream { "ON" } else { "OFF" }
    );

    loop {
        // A closed stdin ends the session the same way `/quit` does. Treating
        // EOF as a blank line made scripted runs print `You:` forever.
        let Some(user_msg) = prompt_or_eof("\nYou: ")? else {
            break;
        };
        if is_exit(&user_msg) {
            break;
        }
        if user_msg.trim().is_empty() {
            continue;
        }
        if is_command(&user_msg) {
            let mut cx = commands::CommandContext::new(
                &mut options,
                store,
                &current_session,
                &history,
            )?;
            match handle(&user_msg, &mut cx)? {
                Handled::Compact => {
                    compact_history(
                        client,
                        &current_session,
                        api_key.as_str(),
                        &mut history,
                        next_seq,
                        store,
                        &mut PrintObserver::default(),
                    )
                    .await?;
                }
                Handled::Memory(commands::MemoryAction::List) => {
                    let memory = store::MemoryStore::new(chat::launch_dir());
                    for line in memory_report(&memory)? {
                        PrintObserver::default().info(&line);
                    }
                }
                Handled::Memory(commands::MemoryAction::Path) => {
                    for scope in ["project", "global"] {
                        match store::memory_dir(scope, &chat::launch_dir()) {
                            Ok(dir) => PrintObserver::default()
                                .info(&format!("{} memory: {}", scope, dir.display())),
                            Err(error) => PrintObserver::default()
                                .error(&format!("{} memory: {:#}", scope, error)),
                        }
                    }
                }
                Handled::Memory(commands::MemoryAction::Edit(id, body)) => {
                    let memory = store::MemoryStore::new(chat::launch_dir());
                    match edit_memory_by_prefix(&memory, &id, &body) {
                        Ok(edited) => PrintObserver::default().info(&format!(
                            "Edited memory {}.",
                            short_id(&edited)
                        )),
                        Err(error) => PrintObserver::default()
                            .error(&format!("Could not edit memory: {:#}", error)),
                    }
                }
                Handled::Memory(commands::MemoryAction::EditFile(id)) => {
                    // The REPL has no editor loop, so it names the file: editing
                    // memory does not require a command, only an editor.
                    let memory = store::MemoryStore::new(chat::launch_dir());
                    match memory.find(&id) {
                        Ok(Some(entry)) => PrintObserver::default().info(&format!(
                            "Edit {} in your editor, then it applies on the next turn.\n  {}",
                            short_id(&entry.id),
                            entry.path
                        )),
                        Ok(None) => PrintObserver::default().error(&format!(
                            "no memory matches '{}'; run /memory to see the ids",
                            id
                        )),
                        Err(error) => PrintObserver::default()
                            .error(&format!("Could not resolve memory: {:#}", error)),
                    }
                }
                Handled::Memory(commands::MemoryAction::Remove(id)) => {
                    let memory = store::MemoryStore::new(chat::launch_dir());
                    match remove_memory_by_prefix(&memory, &id) {
                        Ok(removed) => PrintObserver::default().info(&format!(
                            "Removed memory {}.",
                            short_id(&removed)
                        )),
                        Err(error) => PrintObserver::default()
                            .error(&format!("Could not remove memory: {:#}", error)),
                    }
                }
                Handled::Dream => {
                    let mut observer = PrintObserver::default();
                    let mut usage = None;
                    let dreamed = crate::dream::run_dream(
                        client,
                        &current_session,
                        api_key.as_str(),
                        store,
                        &chat::launch_dir(),
                        0,
                        &mut observer,
                        &mut usage,
                    )
                    .await;
                    record_usage(store, &current_session, store::RequestKind::Dream, usage, &mut observer);
                    match dreamed {
                        Ok(report) => {
                            for line in crate::dream::report_lines(&report) {
                                observer.info(&line);
                            }
                        }
                        Err(error) => observer
                            .error(&format!("Dreaming failed: {:#}", error)),
                    }
                }
                Handled::Memorize(task) => {
                    let mut observer = PrintObserver::default();
                    // The confirmation is asked on stdin, for the same reason
                    // `/skill remove` asks: these are file rewrites on memory the
                    // user may have written by hand, and `.agents/` is git-ignored
                    // so there is no diff to fall back on.
                    //
                    // The plan is printed from the collect side of the callback and
                    // the answer is read on stdin directly, so the observer is not
                    // borrowed while `run_memorize` holds it.
                    let mut show_plan = |lines: &[String]| -> Result<()> {
                        for line in lines {
                            println!("{line}");
                        }
                        Ok(())
                    };
                    match run_memorize(
                        client,
                        &current_session,
                        api_key.as_str(),
                        store,
                        &history,
                        &task,
                        &mut observer,
                        &mut show_plan,
                        &mut || {
                            print!("Apply this plan? [y/N]: ");
                            io::stdout().flush()?;
                            let mut answer = String::new();
                            io::stdin().read_line(&mut answer)?;
                            Ok(matches!(
                                answer.trim().to_ascii_lowercase().as_str(),
                                "y" | "yes"
                            ))
                        },
                    )
                    .await
                    {
                        Ok(_) => {}
                        Err(error) => observer.error(&format!("Memorizing failed: {:#}", error)),
                    }
                }
                Handled::Clear => {
                    let mut observer = PrintObserver::default();
                    let launch_dir = chat::launch_dir();
                    // 1. Seed the skeleton so the model's edits have unambiguous
                    //    targets, then let the model revise it in an ordinary turn:
                    //    `str_replace` there is gated by this session's
                    //    `ask_tool("str_replace")` rule, so every section edit is
                    //    approved by the user. That is the safety property — the
                    //    file is the only record of the session, and a single blind
                    //    whole-file write is what would lose it.
                    match app::handoff::clear_prepare(&launch_dir) {
                        Ok((existing, seeded)) => {
                            if seeded {
                                observer.info(
                                    "Seeded HANDOFF.md with the section template; the model will \
                                     fill it in with reviewed edits.",
                                );
                            }
                            let prompt = app::handoff::clear_prompt(&existing, seeded);
                            let mut approver = StdinApprover;
                            let cancel = CancelToken::default();
                            submit_turn(
                                client,
                                &mut current_session,
                                api_key.as_str(),
                                &options,
                                &mut history,
                                &mut next_seq,
                                store,
                                &prompt,
                                &mut observer,
                                &mut approver,
                                &Steering::default(),
                                &cancel,
                            )
                            .await?;
                            // 2. Read the file back. "The model said it wrote it"
                            //    is not evidence, and resetting on an unverified
                            //    handoff would destroy the session it describes.
                            match app::handoff::clear_finish(
                                &launch_dir,
                                &app::handoff::fact_sections(&history),
                            ) {
                                Ok(outcome) => {
                                    observer.info(&format!(
                                        "Handoff written to {} ({} chars{}).",
                                        outcome.path,
                                        outcome.chars,
                                        if outcome.facts_appended {
                                            ", with the files and commands appended"
                                        } else {
                                            ""
                                        }
                                    ));
                                    // 3. Only now is the old context expendable.
                                    let system_prompt = chat::system_prompt();
                                    let new_session = store.create_session(NewSession {
                                        provider: &current_session.provider,
                                        base_url: &current_session.base_url,
                                        model: &current_session.model,
                                        cwd: &current_session.cwd,
                                        system_prompt: &system_prompt,
                                        options_json: &options.to_json(),
                                        context_window: current_session.context_window,
                                        permissions: &permissions::default_session_rules(
                                            &current_session.cwd,
                                        ),
                                        ..NewSession::default()
                                    })?;
                                    let options_json = new_session.options_json.clone();
                                    options = SessionOptions::from_json(&options_json)
                                        .with_retry_overrides_from_env();
                                    let model = new_session.model.clone();
                                    println!(
                                        "\nStarted new session {} (resume with --resume {}).",
                                        new_session.id,
                                        short_session_id(&new_session.id)
                                    );
                                    current_session = new_session;
                                    // The handoff was just written, so this rebuild
                                    // is what carries the work into the fresh
                                    // session.
                                    let (launch_dir, memory, handoff) =
                                        crate::prompt_parts(store);
                                    history = initial_history(
                                        &current_session,
                                        &chat::PromptParts {
                                            launch_dir: &launch_dir,
                                            memory: &memory,
                                            handoff: &handoff,
                                        },
                                    );
                                    next_seq = 1;
                                    println!(
                                        "Chatting with model '{}' (session {}, thinking: {}, stream: {}, native tools: ON). Type /help for commands, /quit to exit.",
                                        model,
                                        current_session.id,
                                        if options.thinking { "ON" } else { "OFF" },
                                        if options.stream { "ON" } else { "OFF" }
                                    );
                                }
                                Err(error) => observer.error(&format!(
                                    "The handoff is not usable yet, so this session was kept: \
                                     {:#}",
                                    error
                                )),
                            }
                        }
                        Err(error) => observer.error(&format!(
                            "Could not prepare HANDOFF.md: {:#}",
                            error
                        )),
                    }
                }
                Handled::AgentActivated(agent_name) => {
                    activate_agent(
                        &agent_name,
                        &mut current_session,
                        &mut history,
                        &mut next_seq,
                        api_key,
                        &options,
                        cfg,
                        store,
                        &mut PrintObserver::default(),
                    )?;
                }
                Handled::AgentAdd(agent_name) => {
                    add_agent(&agent_name, &mut PrintObserver::default())?;
                }
                Handled::AgentEdit(agent_name) => {
                    edit_agent(&agent_name, &mut PrintObserver::default())?;
                }
                Handled::Provider => {
                    handle_provider_command(
                        client,
                        &mut current_session,
                        api_key,
                        &options,
                        &mut history,
                        &mut next_seq,
                        store,
                        &mut PrintObserver::default(),
                    )
                    .await?;
                }
                Handled::Models => {
                    list_models_command(
                        client,
                        &current_session,
                        api_key.as_str(),
                        &mut PrintObserver::default(),
                    )
                    .await;
                }
                Handled::Review(path) => {
                    let mut approver = StdinApprover;
                    decision::decision_api().set_responder(Some(Arc::new(StdinDecisionResponder)));
                    let cancel = CancelToken::default();
                    review_code(
                        client,
                        &mut current_session,
                        api_key.as_str(),
                        &mut options,
                        &mut history,
                        &mut next_seq,
                        store,
                        path.as_deref(),
                        &mut PrintObserver::default(),
                        &mut approver,
                        &cancel,
                    )
                    .await?;
                }
                Handled::Loop(request) => {
                    decision::decision_api().set_responder(Some(Arc::new(StdinDecisionResponder)));
                    run_loop(
                        client,
                        &mut current_session,
                        api_key.as_str(),
                        &options,
                        &mut history,
                        &mut next_seq,
                        store,
                        request,
                    )
                    .await?;
                }
                Handled::SkillInvoke(invocation) => {
                    let mut approver = StdinApprover;
                    decision::decision_api().set_responder(Some(Arc::new(StdinDecisionResponder)));
                    let cancel = CancelToken::default();
                    run_skill(
                        client,
                        &mut current_session,
                        api_key.as_str(),
                        &options,
                        &mut history,
                        &mut next_seq,
                        store,
                        invocation,
                        &mut PrintObserver::default(),
                        &mut approver,
                        &cancel,
                    )
                    .await?;
                }
                Handled::Decide(n) => {
                    let api = decision::decision_api();
                    match (api.newest_pending(), n) {
                        // Bare `/decide` (and a non-numeric argument) shows what
                        // is waiting, with the numbering `/decide <n>` accepts.
                        (Ok(Some(pending)), 0) => {
                            println!("Pending: {}", pending.question);
                            for label in decision::DecisionApi::option_labels(&pending) {
                                println!("  {label}");
                            }
                            println!("Answer it with /decide <n>.");
                        }
                        (Ok(Some(pending)), n) => match api.answer_by_number(n) {
                            Ok(decision) => {
                                let chosen = decision
                                    .answer
                                    .and_then(|i| decision.options.get(i))
                                    .cloned()
                                    .unwrap_or_default();
                                println!("Decided: {chosen}");
                            }
                            Err(error) => {
                                println!("Could not decide {}: {error:#}", pending.id.short());
                            }
                        },
                        (Ok(None), _) => println!("No pending decision."),
                        (Err(error), _) => println!("Could not read decisions: {error:#}"),
                    }
                },
                Handled::New => {
                    let system_prompt = chat::system_prompt();
                    let new_session = store.create_session(NewSession {
                        provider: &current_session.provider,
                        base_url: &current_session.base_url,
                        model: &current_session.model,
                        cwd: &current_session.cwd,
                        system_prompt: &system_prompt,
                        options_json: &options.to_json(),
                        context_window: current_session.context_window,
                        // A fresh session gets the builder profile: project reads, asks before
                        // writes, shell replacements denied, web tools allowed.
                        permissions: &permissions::default_session_rules(&current_session.cwd),
                        // A user session has no parent and no agent persona.
                        ..NewSession::default()
                    })?;
                    let options_json = new_session.options_json.clone();
                    let options = SessionOptions::from_json(&options_json).with_retry_overrides_from_env();
                    let model = new_session.model.clone();
                    let short_id = short_session_id(&new_session.id);
                    println!(
                        "\nStarted new session {} (resume with --resume {}).",
                        new_session.id, short_id
                    );
                    current_session = new_session;
                    let (launch_dir, memory, handoff) = crate::prompt_parts(store);
                    history = initial_history(
                        &current_session,
                        &chat::PromptParts {
                            launch_dir: &launch_dir,
                            memory: &memory,
                            handoff: &handoff,
                        },
                    );
                    next_seq = 1;
                    println!(
                        "Chatting with model '{}' (session {}, thinking: {}, stream: {}, native tools: ON). Type /help for commands, /quit to exit.",
                        model,
                        current_session.id,
                        if options.thinking { "ON" } else { "OFF" },
                        if options.stream { "ON" } else { "OFF" }
                    );
                }
                Handled::Done => {}
                Handled::Init => {
                    match init_project() {
                        Ok(path) => {
                            println!("Project instructions initialized at {}.", path.display());
                            println!("Edit that file to describe the project for coding agents.");
                        }
                        Err(error) => println!("Could not initialize project: {}", error),
                    }
                }
                Handled::Doctor => {
                    // The model probe is the only slow step and `run` bounds it;
                    // the local checks are already complete when it starts.
                    let checks =
                        app::doctor::run(client, store, &current_session, api_key.as_str()).await;
                    for line in app::doctor::report_lines(&checks) {
                        PrintObserver::default().info(&line);
                    }
                }
                Handled::Export(request) => {
                    let dir = PathBuf::from(chat::launch_dir());
                    match app::transcript::export(
                        &current_session,
                        &history,
                        request.format,
                        request.path.as_deref(),
                        &dir,
                    ) {
                        Ok(outcome) => PrintObserver::default().info(&format!(
                            "Exported {} message(s) as {} to {} ({} chars).",
                            outcome.messages,
                            outcome.format.label(),
                            outcome.path.display(),
                            outcome.chars
                        )),
                        Err(error) => PrintObserver::default()
                            .error(&format!("Could not export the transcript: {:#}", error)),
                    }
                }
                Handled::Import(path) => {
                    match app::transcript::import(
                        store,
                        &current_session,
                        &options.to_json(),
                        &path,
                    ) {
                        Ok(outcome) => {
                            for warning in &outcome.warnings {
                                PrintObserver::default().warning(warning);
                            }
                            // Adopt the imported session the way /new adopts a
                            // fresh one: reload it so history, seq numbering and
                            // the stored prompt are the ones the next turn will
                            // replay, rather than a hand-built copy.
                            let loaded = store.load_session(&outcome.session.id)?;
                            let (launch_dir, memory, handoff) = crate::prompt_parts(store);
                            let parts = chat::PromptParts {
                                launch_dir: &launch_dir,
                                memory: &memory,
                                handoff: &handoff,
                            };
                            let (loaded_history, loaded_seq) = chat::history_from_session(
                                &loaded.session,
                                &loaded.messages,
                                &parts,
                            )?;
                            current_session = loaded.session;
                            history = loaded_history;
                            next_seq = loaded_seq;
                            println!(
                                "Imported {} message(s) into new session {} (resume with --resume {}).",
                                outcome.messages,
                                current_session.id,
                                short_session_id(&current_session.id)
                            );
                        }
                        Err(error) => PrintObserver::default().error(&format!(
                            "Could not import {}: {:#}",
                            path.display(),
                            error
                        )),
                    }
                }
                Handled::Schedule(action) => {
                    let mut observer = PrintObserver::default();
                    // `run` is the one verb that needs the chat client, so it is
                    // separated here rather than inside the command layer: the TUI
                    // reaches the same `run_named`, which is what keeps a manual
                    // run and a due run the same operation.
                    match crate::schedule::handle(store, &action, &chat::launch_dir()) {
                        Ok(crate::schedule::Action::Lines(lines)) => {
                            for line in lines {
                                observer.info(&line);
                            }
                        }
                        Ok(crate::schedule::Action::Run(name)) => {
                            match crate::schedule::run_named(
                                client,
                                store,
                                &name,
                                api_key.as_str(),
                            )
                            .await
                            {
                                Ok(lines) => {
                                    for line in lines {
                                        observer.info(&line);
                                    }
                                }
                                Err(error) => {
                                    observer.error(&format!("Running '{name}' failed: {error:#}"))
                                }
                            }
                        }
                        Err(error) => observer.error(&format!("{error:#}")),
                    }
                }
                Handled::Cost(action) => {
                    let home = std::env::var_os("HOME").map(PathBuf::from);
                    match app::cost_report::report(
                        store,
                        &action,
                        Some(&current_session.id),
                        &chat::launch_dir(),
                        home.as_deref(),
                    ) {
                        Ok(lines) => {
                            for line in lines {
                                PrintObserver::default().info(&line);
                            }
                        }
                        Err(error) => PrintObserver::default()
                            .error(&format!("Could not report cost: {:#}", error)),
                    }
                }
                Handled::Mcp(action) => {
                    // `run_chat` is already async, so this must be awaited: a
                    // nested `Runtime::new().block_on` panicked with "Cannot
                    // start a runtime from within a runtime" for every `/mcp`
                    // subcommand, which is how `/mcp` came to look broken.
                    match handle_mcp(action).await {
                        Ok(text) => println!("{text}"),
                        Err(error) => eprintln!("mcp error: {error}"),
                    }
                }
            }
            continue;
        }

        let mut approver = StdinApprover;
        decision::decision_api().set_responder(Some(Arc::new(StdinDecisionResponder)));
        let cancel = CancelToken::default();
        run_once_with(
            client,
            &mut current_session,
            api_key.as_str(),
            &options,
            &mut history,
            &mut next_seq,
            store,
            &user_msg,
            &mut PrintObserver::default(),
            &mut approver,
            &Steering::default(),
            &cancel,
        )
        .await?;
    }

    Ok(())
}

