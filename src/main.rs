mod cli;
mod effort;
mod schedule_cli;
mod sessions_cli;
mod startup;
mod subagent;
mod target;

use cli::{Cli, parse_args, usage};
use schedule_cli::{create_schedule, find_schedule, print_schedules, run_due_schedules};
use sessions_cli::print_sessions;
use startup::{
    install_mcp, install_project_config, install_swarm_decision, install_swarm_worker_host,
};
use target::{choose_new_target, install_fallbacks};

use std::env;
use std::error::Error;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::process;

use agents::AgentStore;
use app::config::{self, load_config};
use app::{prompt_parts, remember_active, short_session_id};
use chat::{SessionOptions, history_from_session, initial_history, system_prompt};
use commands::WorkflowStore;
use repl::{run_chat, run_once};
use store::{NewSession, Store};

const DEFAULT_WEB_PORT: u16 = 8787;
fn database_path(cli: &Cli) -> Result<PathBuf, Box<dyn Error>> {
    if let Some(path) = &cli.db {
        if path.as_os_str().is_empty() {
            return Err("--db path must not be empty".into());
        }
        return Ok(path.clone());
    }
    if let Ok(path) = env::var("MY_RUST_HARNESS_DB") {
        if !path.is_empty() {
            return Ok(PathBuf::from(path));
        }
    }
    Ok(home_dir()?.join(".agents").join("harness.db"))
}

/// `$HOME`, the directory that owns global memory and the default database.
fn home_dir() -> Result<PathBuf, Box<dyn Error>> {
    Ok(PathBuf::from(env::var("HOME")?))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--router-worker")) {
        let path = PathBuf::from(env::args_os().nth(2).ok_or("missing worker database")?);
        subagent::install();
        let providers = config::load_config()?;
        chat::router::worker(&path, |parent| {
            let provider = providers.get(&parent.provider).ok_or_else(|| anyhow::anyhow!("router needs a saved provider"))?;
            anyhow::ensure!(provider.base_url == parent.base_url, "saved provider endpoint differs from session");
            Ok(provider.key.clone())
        }).await?;
        return Ok(());
    }
    let mut cli = match parse_args() {
        Ok(cli) => cli,
        Err(error) => {
            eprintln!("error: {}\n\n{}", error, usage());
            process::exit(2);
        }
    };

    if cli.web {
        // The dashboard needs only file-backed stores. It does not touch the
        // database, create a session, or call a provider.
        let config = web::Config {
            agents: AgentStore::open()?,
            workflows: WorkflowStore::default()?,
            project_dir: PathBuf::from(chat::launch_dir()),
            home: home_dir().ok(),
            port: cli.web_port.unwrap_or(DEFAULT_WEB_PORT),
            allow_remote: cli.web_allow_remote,
            token: env::var("HARNESS_WEB_TOKEN")
                .ok()
                .filter(|token| !token.is_empty()),
            open_browser: true,
        };
        web::run(config).await?;
        return Ok(());
    }

    let db_path = database_path(&cli)?;
    let mut store = Store::open(&db_path)?;
    // `--prompt` is unattended: `@swarm-god` activates the orchestrator persona
    // for an interactive session, so refuse locally before any provider or
    // credential is touched.
    if let Some(text) = &cli.prompt {
        if app::mentions::swarm_god_goal(text).is_some() {
            eprintln!("`@swarm-god` refused: --prompt is unattended; use the interactive session.");
            process::exit(2);
        }
    }
    // `--continue` names no id: it means "the newest conversation started here".
    // Resolved against the canonical working directory, the same spelling
    // `create_session` stores, so a resumed session only matches when the tools
    // would resolve against the same tree. Sub-agent children are excluded:
    // they are stored sessions, but not ones the user opened.
    if cli.continue_session {
        let cwd = env::current_dir()?.canonicalize()?.display().to_string();
        let id = store.latest_root_session_in(&cwd)?.ok_or_else(|| {
            format!(
                "no saved session to continue in {} (start one, or use --resume <id>)",
                cwd
            )
        })?;
        cli.resume = Some(id);
    }
    // The model's knowledge tools (`recall`, `note_*`, `memory_*`) reach the same
    // database. Set before any session runs; a second call is a no-op.
    tools::set_knowledge_db(&db_path);
    // Memory is files rather than rows, so the memory tools need their roots: the
    // launch directory for `project` entries and `$HOME` for `global` ones. Passed
    // explicitly so a test (or a future `--run-schedules` job with a different
    // cwd) can point them somewhere else without mutating the process environment.
    tools::set_memory_roots(chat::launch_dir(), home_dir()?);
    // Machine-wide knowledge installed by an administrator. Separate from the
    // roots above so a tools test never reads the host's `/etc`.
    tools::set_system_memory_root(store::system_memory_dir());
    // Delegation needs the provider table and the agent directory, neither of
    // which the chat crate owns. Installed before any turn can ask for it.
    subagent::install();
    // A swarm worker pins to the root provider/model: the host resolves saved
    // credentials so no key is written into the ledger. First call wins, like
    // every other process-wide handle.
    install_swarm_worker_host();
    // Older versions kept `config.json` and `active.json` directly in
    // `~/.agents`. Move them into `credential/` before anything reads them, so an
    // upgrade does not look like "the harness forgot my API key". Best effort:
    // a failure here must not stop a session that may not need the file.
    match config::migrate_legacy_credentials() {
        Ok(moved) if !moved.is_empty() => {
            for path in moved {
                eprintln!("moved credentials to {}", path.display());
            }
        }
        Ok(_) => {}
        Err(error) => eprintln!("warning: could not move the old credential files: {error}"),
    }
    // MCP servers are declared in `<cwd>/.agents/mcp.json` and
    // `~/.agents/mcp.json`. Only the config files are read here: the lazy-connect
    // decision means no server is spawned at startup, so a broken server cannot
    // delay every session. A missing/empty/unparseable file means zero servers
    // and a warning, never a partial load — `command`+`args` is arbitrary code
    // execution at connect time, so half a config must not look available.
    install_mcp();

    // The project/global config is read before any session exists: `disabled_tools`
    // has to be in place before the first turn builds its tool list, and the rest of
    // it (prices, model preference, retry budgets) is read where it is needed.
    let project_config = install_project_config();
    let background_subagents = project_config.config.background_subagents.unwrap_or(false);
    if background_subagents {
        eprintln!(
            "config: experimental background sub-agents are enabled for interactive root sessions"
        );
    }
    install_swarm_decision(&project_config.config);
    // Built *after* the config, because the identity it carries is part of it:
    // `chat::http` installs the `User-Agent` above, and a client built before that
    // would go out with the default for the whole run.
    let client = chat::http::client();

    if cli.list {
        print_sessions(&store)?;
        return Ok(());
    }
    // Explicit rather than automatic: the sweep deletes files, and a second
    // database in the same directory shares the asset store. A user who wants the
    // space back asks for it (see `docs/images.md`).
    if cli.gc_assets {
        let removed = store.gc_assets()?;
        println!("Reclaimed {} unused image asset file(s).", removed);
        return Ok(());
    }

    // Scheduling is handled before any provider/model resolution: these are
    // management actions, and `--run-schedules` is meant to be called by cron with
    // no terminal attached.
    if let Some(name) = &cli.schedule_delete {
        let schedule = find_schedule(&store, name)?;
        store.delete_schedule(&schedule.id)?;
        println!("Deleted schedule '{}' and its run history.", schedule.name);
        return Ok(());
    }
    if let Some(name) = &cli.schedule_enable {
        let schedule = find_schedule(&store, name)?;
        store.set_schedule_enabled(&schedule.id, true)?;
        println!("Enabled schedule '{}'.", schedule.name);
        return Ok(());
    }
    if let Some(name) = &cli.schedule_disable {
        let schedule = find_schedule(&store, name)?;
        store.set_schedule_enabled(&schedule.id, false)?;
        println!("Disabled schedule '{}'.", schedule.name);
        return Ok(());
    }
    if let Some(name) = &cli.schedule_add {
        let schedule = create_schedule(&store, &cli, name)?;
        println!(
            "Added schedule '{}' (mode {}, every {} min, first run {}).",
            schedule.name,
            schedule.mode.as_str(),
            schedule.every_minutes,
            schedule.next_run_at
        );
        if !schedule.is_safe_unattended() {
            println!("warning: this job can change the working tree and has no permission rules.");
        }
        return Ok(());
    }
    if cli.schedules {
        print_schedules(&store)?;
        return Ok(());
    }
    if cli.run_schedules {
        return run_due_schedules(&client, &mut store).await;
    }

    if let Some((target, title)) = &cli.rename {
        store.rename_session(target, title)?;
        println!("Renamed session '{}' to \"{}\".", target, title);
        return Ok(());
    }

    if let Some(target) = &cli.delete {
        store.delete_session(target)?;
        println!("Deleted session '{}'.", target);
        return Ok(());
    }

    let cfg = load_config()?;

    install_fallbacks(&project_config.config, &cfg);

    if let Some(target) = cli.resume.as_deref() {
        let mut loaded = store.load_session(target)?;
        let provider = loaded.session.provider.clone();
        let mut api_key = cfg
            .get(&provider)
            .map(|provider| provider.key.clone())
            .ok_or_else(|| {
                format!(
                    "provider '{}' is not in ~/.agents/config.json; cannot resume session {}",
                    provider, loaded.session.id
                )
            })?;

        let mut options =
            SessionOptions::from_json(&loaded.session.options_json).with_retry_overrides_from_env();
        let mut options_changed = false;
        if let Some(level) = &cli.effort {
            // A level the endpoint cannot express is not an error: the request
            // is clamped to the nearest level it does accept, and saying so here
            // is the difference between "xhigh did nothing" and "xhigh became
            // high". The saved session still records what was asked for.
            options.set_effort(level)?;
            effort::print_effort_note_for(
                chat::Dialect::parse(&loaded.session.dialect),
                &loaded.session.base_url,
                &loaded.session.model,
                &loaded.session.provider,
                &options,
            );
            options_changed = true;
        }
        if let Some(thinking) = cli.thinking
            && options.thinking != thinking
        {
            options.thinking = thinking;
            options_changed = true;
        }
        if let Some(stream) = cli.stream
            && options.stream != stream
        {
            options.stream = stream;
            options_changed = true;
        }
        if options_changed {
            store.update_options(&loaded.session.id, &options.to_json())?;
        }

        let cwd = env::current_dir()?.canonicalize()?;
        if cwd.to_string_lossy() != loaded.session.cwd {
            eprintln!(
                "warning: session was created in {} (current: {}); relative tool paths may not match.",
                loaded.session.cwd,
                cwd.display()
            );
        }

        println!(
            "Resuming session {} ({} messages, model '{}', created {}, updated {}).",
            loaded.session.id,
            loaded.messages.len(),
            loaded.session.model,
            loaded.session.created_at,
            loaded.session.updated_at
        );
        if !loaded.session.title.is_empty() {
            println!("Title: {}", loaded.session.title);
        }

        remember_active(
            &loaded.session.provider,
            &loaded.session.base_url,
            &loaded.session.model,
        );

        let (launch, global_instructions, memory, handoff) = prompt_parts(&store);
        let parts = chat::PromptParts {
            launch_dir: &launch,
            global_instructions: &global_instructions,
            memory: &memory,
            handoff: &handoff,
        };
        let (mut history, mut next_seq) =
            history_from_session(&loaded.session, &loaded.messages, &parts)?;
        match &cli.prompt {
            Some(text) => {
                run_once(
                    &client,
                    &mut loaded.session,
                    &api_key,
                    &options,
                    &mut history,
                    &mut next_seq,
                    &mut store,
                    text,
                )
                .await?;
            }
            None => {
                // The full-screen UI needs a terminal; a piped stdin (scripted
                // runs, tests) keeps the line REPL rather than failing at the
                // first draw.
                if std::io::stdin().is_terminal() {
                    chat_tui::run_chat(
                        &client,
                        &loaded.session,
                        &api_key,
                        &cfg,
                        &mut store,
                        options,
                        history,
                        next_seq,
                        background_subagents,
                    )
                    .await?;
                } else {
                    run_chat(
                        &client,
                        &loaded.session,
                        &mut api_key,
                        &cfg,
                        &mut store,
                        options,
                        history,
                        next_seq,
                        background_subagents,
                    )
                    .await?;
                }
            }
        }
        return Ok(());
    }

    let mut target = choose_new_target(&client, &cfg, &cli, &project_config.config).await?;

    let system_prompt = system_prompt();
    // Flags beat the config, which beats the built-in default. A field the config
    // does not name is left at `SessionOptions::default()`, so a project that sets
    // only `model` does not silently reset thinking or streaming.
    let project = &project_config.config;
    let mut options = SessionOptions {
        thinking: project.thinking.unwrap_or(true),
        effort: project.effort,
        stream: cli.stream.or(project.stream).unwrap_or(true),
        tool_choice: project
            .tool_choice
            .clone()
            .unwrap_or_else(|| SessionOptions::default().tool_choice),
        ..Default::default()
    };
    if let Some(level) = &cli.effort {
        options.set_effort(level)?;
        effort::print_effort_note_for(
            target.dialect,
            &target.base_url,
            &target.model,
            &target.provider,
            &options,
        );
    }
    if let Some(thinking) = cli.thinking {
        options.thinking = thinking;
    }
    // Assigned rather than folded into the struct literal above because the fields
    // are `#[serde(skip)]` and carry their own defaults; taking the config's value
    // only when it is present keeps that default visible.
    if let Some(attempts) = project.retry_attempts {
        options.retry_attempts = attempts;
    }
    if let Some(wait) = project.retry_max_wait_secs {
        options.retry_max_wait_secs = wait;
    }
    if let Some(timeout) = project.request_timeout_secs {
        options.request_timeout_secs = timeout;
    }
    // The in-memory value has to agree with what a resume will read back, so the
    // env overrides are applied before it is serialized — otherwise the first turn
    // and the second would use different budgets.
    let options = options.with_retry_overrides_from_env();
    let options_json = options.to_json();
    let cwd = env::current_dir()?.canonicalize()?.display().to_string();
    // A model whose provider reports no context window gets one from the config, if
    // it names that model: without it the gauge and the compaction thresholds have
    // only the conservative 512k fallback to work from.
    let context_window = target.context_window.or_else(|| {
        app::project::context_windows(project)
            .get(&target.model)
            .copied()
    });
    // The project's rules are prepended to the default profile, so a project's deny
    // is checked first — the ordering a first-match-wins policy requires.
    let project_rules = app::project::permission_rules(project)?;
    let mut rules = project_rules;
    rules.extend(permissions::default_session_rules(&cwd));
    let mut session = store.create_session(NewSession {
        provider: &target.provider,
        base_url: &target.base_url,
        model: &target.model,
        dialect: target.dialect.as_str(),
        cwd: &cwd,
        system_prompt: &system_prompt,
        options_json: &options_json,
        context_window: context_window.map_or(0, |window| window as i64),
        // The builder profile: project reads, asks before writes, shell replacements
        // denied, web tools allowed for the leader.
        permissions: &rules,
        ..NewSession::default()
    })?;
    remember_active(&target.provider, &target.base_url, &target.model);

    let short_id = short_session_id(&session.id);
    println!(
        "\nSaved session {} (resume with --resume {}).",
        session.id, short_id
    );

    let (launch, global_instructions, memory, handoff) = prompt_parts(&store);
    let parts = chat::PromptParts {
        launch_dir: &launch,
        global_instructions: &global_instructions,
        memory: &memory,
        handoff: &handoff,
    };
    let mut history = initial_history(&session, &parts);
    let mut next_seq = 1;
    match &cli.prompt {
        Some(text) => {
            run_once(
                &client,
                &mut session,
                &target.api_key,
                &options,
                &mut history,
                &mut next_seq,
                &mut store,
                text,
            )
            .await?;
        }
        None => {
            if std::io::stdin().is_terminal() {
                chat_tui::run_chat(
                    &client,
                    &session,
                    &target.api_key,
                    &cfg,
                    &mut store,
                    options,
                    history,
                    next_seq,
                    background_subagents,
                )
                .await?;
            } else {
                run_chat(
                    &client,
                    &session,
                    &mut target.api_key,
                    &cfg,
                    &mut store,
                    options,
                    history,
                    next_seq,
                    background_subagents,
                )
                .await?;
            }
        }
    }

    Ok(())
}

#[cfg(test)]
#[path = "../test/schedule_cli.rs"]
mod schedule_cli_tests;

#[cfg(test)]
#[path = "../test/subagent_host.rs"]
mod subagent_host_tests;
