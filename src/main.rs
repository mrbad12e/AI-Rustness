mod chat_tui;
mod config;
mod dream;
mod mentions;
mod models;
mod mcp_cmd;
mod prompt;
mod repl;
mod schedule;
mod subagent;

use std::env;
use std::error::Error;
use std::path::PathBuf;
use std::process;
use std::time::Duration;

use crate::config::{
    ActiveModel, AgentsConfig, load_active, load_config, save_active, save_provider_config,
};
use crate::models::fetch_models;
use crate::prompt::prompt;
use crate::repl::{run_chat, run_once};
use chat::{SessionOptions, history_from_session, initial_history, system_prompt};
use reqwest::Client;
use store::{NewSession, Store};

#[derive(Default)]
struct Cli {
    db: Option<PathBuf>,
    list: bool,
    resume: Option<String>,
    rename: Option<(String, String)>,
    delete: Option<String>,
    thinking: Option<bool>,
    stream: Option<bool>,
    provider: Option<String>,
    prompt: Option<String>,
    choose: bool,
    tui: bool,
    /// `--schedules` lists jobs; `--schedule-add <name>` defines one.
    schedules: bool,
    schedule_add: Option<String>,
    schedule_mode: Option<String>,
    schedule_every: Option<i64>,
    schedule_task: Option<String>,
    /// Path to a JSON permission rule set for `--schedule-add` in `apply` mode.
    schedule_rules: Option<PathBuf>,
    schedule_enable: Option<String>,
    schedule_disable: Option<String>,
    schedule_delete: Option<String>,
    /// `--run-schedules` executes whatever is due, then exits. The intended caller
    /// is an external scheduler (cron, systemd timer, launchd).
    run_schedules: bool,
}

fn usage() -> &'static str {
    "Usage: my-rust-harness [OPTIONS]

Options:
  -l, --list                  List saved sessions and exit
  -r, --resume <ID>           Resume a session by id prefix or 'latest'
      --rename <ID> <TITLE>   Rename a session and exit
      --delete <ID>           Delete a session (and its messages) and exit
      --thinking              Enable extended thinking (the default)
      --no-thinking           Disable extended thinking for this session
      --stream                Stream responses (default for new sessions)
      --no-stream             Disable streamed responses
      --provider <NAME>       Use a saved provider for a new session
      --prompt <TEXT>         Send one prompt, save the turn, and exit
      --tui                   Use the full-screen terminal UI
      --choose                Show the provider/model menus even if a model is saved
      --db <PATH>             Database path (default: $HOME/.agents/harness.db)
      --schedules             List scheduled jobs and their last runs
      --schedule-add <NAME>   Define a job (reads task, mode, interval from stdin
                              or the flags below) and exit
      --schedule-mode <MODE>  'propose' (default) or 'apply' for --schedule-add
      --schedule-rules <PATH> JSON rule set for an 'apply' job (required by it),
                              e.g. a JSON array of objects with kind (ReadFile,
                              WriteFile, RunCommand, Network), pattern, and allow.
                              Without it, 'apply' is refused: an unattended job must
                              say exactly what it may do.
      --schedule-every <MIN>  Minutes between runs for --schedule-add (default 1440)
      --schedule-task <TEXT>  Task for --schedule-add (default: the dream pass)
      --schedule-enable <NAME> / --schedule-disable <NAME> / --schedule-delete <NAME>
      --run-schedules         Run every due job and exit (for cron/systemd)
  -h, --help                  Show this help"
}

fn parse_args() -> Result<Cli, String> {
    let mut cli = Cli::default();
    let mut args = env::args().skip(1);

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--db" => {
                cli.db = Some(PathBuf::from(
                    args.next()
                        .ok_or_else(|| "--db requires a path".to_string())?,
                ));
            }
            "--resume" | "-r" => {
                cli.resume =
                    Some(args.next().ok_or_else(|| {
                        "--resume requires an id, prefix, or 'latest'".to_string()
                    })?);
            }
            "--list" | "-l" => cli.list = true,
            "--schedules" => cli.schedules = true,
            "--schedule-enable" => {
                cli.schedule_enable =
                    Some(args.next().ok_or_else(|| {
                        "--schedule-enable requires a name".to_string()
                    })?);
            }
            "--schedule-disable" => {
                cli.schedule_disable =
                    Some(args.next().ok_or_else(|| {
                        "--schedule-disable requires a name".to_string()
                    })?);
            }
            "--schedule-delete" => {
                cli.schedule_delete =
                    Some(args.next().ok_or_else(|| {
                        "--schedule-delete requires a name".to_string()
                    })?);
            }
            "--run-schedules" => cli.run_schedules = true,
            "--schedule-add" => {
                cli.schedule_add =
                    Some(args.next().ok_or_else(|| {
                        "--schedule-add requires a name".to_string()
                    })?);
            }
            "--schedule-mode" => {
                cli.schedule_mode = Some(args.next().ok_or_else(|| {
                    "--schedule-mode requires 'propose' or 'apply'".to_string()
                })?);
            }
            "--schedule-every" => {
                cli.schedule_every = Some(
                    args.next()
                        .ok_or_else(|| "--schedule-every requires minutes".to_string())?
                        .parse()
                        .map_err(|_| "--schedule-every must be a number of minutes".to_string())?,
                );
            }
            "--schedule-rules" => {
                cli.schedule_rules = Some(PathBuf::from(
                    args.next()
                        .ok_or_else(|| "--schedule-rules requires a path".to_string())?,
                ));
            }
            "--schedule-task" => {
                cli.schedule_task = Some(args.next().ok_or_else(|| {
                    "--schedule-task requires text".to_string()
                })?);
            }
            "--thinking" => cli.thinking = Some(true),
            "--no-thinking" => cli.thinking = Some(false),
            "--stream" => cli.stream = Some(true),
            "--no-stream" => cli.stream = Some(false),
            "--choose" => cli.choose = true,
            "--tui" => cli.tui = true,
            "--provider" => {
                cli.provider = Some(
                    args.next()
                        .ok_or_else(|| "--provider requires a name".to_string())?,
                );
            }
            "--prompt" => {
                cli.prompt = Some(
                    args.next()
                        .ok_or_else(|| "--prompt requires text".to_string())?,
                );
            }
            "--rename" => {
                let target = args
                    .next()
                    .ok_or_else(|| "--rename requires an id and a title".to_string())?;
                let title = args
                    .next()
                    .ok_or_else(|| "--rename requires an id and a title".to_string())?;
                cli.rename = Some((target, title));
            }
            "--delete" => {
                cli.delete = Some(
                    args.next()
                        .ok_or_else(|| "--delete requires an id".to_string())?,
                );
            }
            "--help" | "-h" => {
                println!("{}", usage());
                process::exit(0);
            }
            _ if arg.starts_with("--db=") => {
                cli.db = Some(PathBuf::from(&arg["--db=".len()..]));
            }
            _ if arg.starts_with("--resume=") => {
                cli.resume = Some(arg["--resume=".len()..].to_string());
            }
            _ if arg.starts_with("--delete=") => {
                cli.delete = Some(arg["--delete=".len()..].to_string());
            }
            _ if arg.starts_with("--provider=") => {
                cli.provider = Some(arg["--provider=".len()..].to_string());
            }
            _ if arg.starts_with("--prompt=") => {
                cli.prompt = Some(arg["--prompt=".len()..].to_string());
            }
            other => return Err(format!("unknown argument: {}", other)),
        }
    }

    let actions = [
        cli.list,
        cli.resume.is_some(),
        cli.rename.is_some(),
        cli.delete.is_some(),
    ]
    .into_iter()
    .filter(|active| *active)
    .count();
    if actions > 1 {
        return Err("choose only one of --list, --resume, --rename, --delete".to_string());
    }
    if cli.resume.is_some() && (cli.provider.is_some() || cli.choose) {
        return Err("--provider and --choose only apply to new sessions, not --resume".to_string());
    }
    if cli.prompt.is_some() && (cli.list || cli.rename.is_some() || cli.delete.is_some()) {
        return Err("--prompt cannot be combined with --list, --rename, or --delete".to_string());
    }
    if cli.tui && cli.prompt.is_some() {
        return Err("choose one of --tui or --prompt".to_string());
    }
    if cli.tui && (cli.list || cli.rename.is_some() || cli.delete.is_some()) {
        return Err("--tui cannot be combined with --list, --rename, or --delete".to_string());
    }
    if cli.provider.as_deref().is_some_and(str::is_empty) {
        return Err("--provider must not be empty".to_string());
    }
    if cli
        .prompt
        .as_deref()
        .is_some_and(|text| text.trim().is_empty())
    {
        return Err("--prompt must not be empty".to_string());
    }
    Ok(cli)
}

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

/// Loads the MCP server declarations and installs the process-wide hub.
///
/// Deliberately does **not** connect: a mention (`@mcp:<name>`) is the connection
/// attempt, and the background discovery pass handles the rest, so startup only
/// parses JSON. A config problem is reported once and yields zero servers for that
/// file — never a partial load, because `command`+`args` is arbitrary code
/// execution at connect time and a half-read manifest would imply a server is
/// available when it is not.
fn install_mcp() {
    let project = PathBuf::from(chat::launch_dir());
    let home = home_dir().ok();
    let loaded = mcp::load(&project, home.as_deref());
    for warning in &loaded.warnings {
        eprintln!("! {warning}");
    }
    let servers: Vec<_> = loaded.servers.into_values().collect();
    if servers.is_empty() {
        // Nothing configured: install nothing, so `mcp::hub()` stays `None` and
        // the turn loop's MCP branch is unreachable. Cost when MCP is unused is
        // therefore zero.
        return;
    }
    // The manifest paths are the part a user needs to see: one server per file,
    // and the project tree outranks the global one.
    let names: Vec<&str> = servers.iter().map(|server| server.name.as_str()).collect();
    eprintln!(
        "mcp: {} server(s) configured ({}), connecting on first use",
        servers.len(),
        names.join(", ")
    );
    mcp::install(mcp::McpHub::from_configs(servers, loaded.warnings));
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max.saturating_sub(1)).collect();
    clipped.push('…');
    clipped
}

/// UUIDv7's first 8 hex chars only cover ~65 seconds, so show enough of the
/// timestamp plus version/random bits to keep ids distinct in `--list`.
fn short_session_id(id: &str) -> &str {
    id.get(..16).unwrap_or(id)
}

/// Resolve a schedule by exact name (names are unique), for the management flags.
fn find_schedule(store: &Store, name: &str) -> Result<store::Schedule, Box<dyn Error>> {
    let schedules = store.list_schedules()?;
    schedules
        .into_iter()
        .find(|schedule| schedule.name == name)
        .ok_or_else(|| format!("no schedule named '{name}'; run --schedules to list them").into())
}

/// Build a schedule from the CLI flags.
///
/// Defaults are the safe ones: `propose` mode and the built-in dream pass, which
/// cannot modify the working tree. `apply` mode with no rules is refused by the
/// store, and this function does not paper over that error.
/// Read and validate a permission rule set from a file.
///
/// Re-serializes the parsed rules instead of storing the file verbatim: that
/// guarantees the stored JSON deserializes back into the same
/// [`permissions::Rule`] values later, so a typo cannot create a job whose rules
/// silently fail to apply at run time (which would leave it running under the
/// policy default — the behaviour this check exists to prevent).
fn load_rule_file(path: &std::path::Path) -> Result<String, Box<dyn Error>> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("reading rules from {}: {error}", path.display()))?;
    let rules = store::validate_rules(&text).map_err(|error| {
        format!(
            "invalid rule set in {}: {error}\n\
             Expected a JSON array of {{\"kind\": ..., \"pattern\": ..., \"allow\": bool}} \
             objects, where kind is one of ReadFile, WriteFile, RunCommand, Network.",
            path.display()
        )
    })?;
    Ok(serde_json::to_string(&rules)?)
}


fn create_schedule(
    store: &Store,
    cli: &Cli,
    name: &str,
) -> Result<store::Schedule, Box<dyn Error>> {
    let mode = store::Mode::parse(cli.schedule_mode.as_deref().unwrap_or("propose"))?;
    let every_minutes = cli.schedule_every.unwrap_or(24 * 60);
    let (kind, task) = match &cli.schedule_task {
        Some(task) => (store::Kind::Task, task.clone()),
        None => (
            store::Kind::Dream,
            "Curate old notes into long-term memory.".to_string(),
        ),
    };
    // An `apply` job can change the working tree with nobody watching, so it must
    // carry an explicit rule set. There is deliberately no implicit default: a
    // permissive fallback here is the one thing this feature must not do.
    let rules_json = match (mode, cli.schedule_rules.as_deref()) {
        (store::Mode::Apply, Some(path)) => load_rule_file(path)?,
        (store::Mode::Apply, None) => {
            return Err(
                "--schedule-mode apply needs --schedule-rules <PATH>: an unattended job that \
                 can change the working tree must say exactly what it may do. Use the default \
                 'propose' mode if you only want suggestions."
                    .into(),
            );
        }
        (store::Mode::Propose, Some(_)) => {
            // Not an error: rules are unused in propose mode. Say so rather than
            // silently ignoring the flag.
            eprintln!(
                "note: --schedule-rules is ignored in 'propose' mode; only 'apply' jobs \
                 consult their rule set"
            );
            "[]".to_string()
        }
        (store::Mode::Propose, None) => "[]".to_string(),
    };
    let schedule = store.add_schedule(&store::NewSchedule {
        name,
        task: &task,
        kind,
        mode,
        cwd: &chat::launch_dir(),
        every_minutes,
        rules_json: &rules_json,
        first_run_in_minutes: 0,
    })?;
    Ok(schedule)
}

fn print_schedules(store: &Store) -> Result<(), Box<dyn Error>> {
    let schedules = store.list_schedules()?;
    if schedules.is_empty() {
        println!(
            "No scheduled jobs. Add one with --schedule-add <NAME>: the default is the dream \
             pass, propose-only, running daily."
        );
        return Ok(());
    }
    for schedule in schedules {
        println!(
            "{:<24} {:<8} {:<9} every {:>5}m  next {}  {}",
            schedule.name,
            schedule.kind.as_str(),
            schedule.mode.as_str(),
            schedule.every_minutes,
            schedule.next_run_at,
            if schedule.enabled { "enabled" } else { "disabled" }
        );
        if !schedule.is_safe_unattended() {
            println!("    warning: apply mode with no permission rules");
        }
        for run in store.list_runs(&schedule.id, 3)? {
            let detail = if !run.error.is_empty() {
                run.error.replace('\n', " ")
            } else {
                run.summary.replace('\n', " ")
            };
            println!(
                "    {} {:<9} {}",
                run.started_at,
                run.status,
                clip(&detail, 90)
            );
        }
    }
    Ok(())
}

/// Run every due job, as an external scheduler would.
async fn run_due_schedules(
    client: &reqwest::Client,
    store: &mut Store,
) -> Result<(), Box<dyn Error>> {
    let now = store.now_iso()?;
    let due = store.due_schedules(&now)?;
    if due.is_empty() {
        return Ok(());
    }
    let active = config::load_active()
        .map_err(|error| format!("reading the last-used model: {error}"))?
        .ok_or_else(|| {
            "no last-used model is recorded; run the harness once interactively first".to_string()
        })?;
    let api_key = load_config()?
        .get(&active.provider)
        .map(|provider| provider.key.clone())
        .ok_or_else(|| {
            format!(
                "provider '{}' is not in ~/.agents/config.json",
                active.provider
            )
        })?;
    let mut outcomes = Vec::new();
    for schedule in due {
        let outcome = crate::schedule::run_schedule(client, store, &schedule, &api_key).await;
        outcomes.push((schedule, outcome));
    }
    for line in crate::schedule::summarize(&outcomes) {
        println!("{line}");
    }
    Ok(())
}

/// Build the generated part of the system prompt for this run: the launch
/// directory the tools resolve against, and the memory that applies to it.
///
/// Memory is re-read from `<launch>/.agents/memory/` and `~/.agents/memory/` each
/// time a history is built, so `memory_add` during a session is visible to the next
/// one without a restart, an edit made in an editor is picked up by the next turn,
/// and a `--resume` elsewhere picks up that project's entries. A directory that
/// cannot be read degrades to "no memory" rather than failing the session: recall
/// is an enhancement, not a prerequisite.
pub(crate) fn prompt_parts(_store: &Store) -> (String, String) {
    prompt_parts_for(_store, &chat::launch_dir())
}

/// [`prompt_parts`] with an explicit directory, so a test can point it at a temp
/// project instead of the real launch directory.
pub(crate) fn prompt_parts_for(_store: &Store, launch_dir: &str) -> (String, String) {
    let memory = store::MemoryStore::new(launch_dir);
    (
        launch_dir.to_string(),
        store::render_memory_block(&memory.all()),
    )
}

fn print_sessions(store: &Store) -> Result<(), Box<dyn Error>> {
    // Sub-agent child sessions are deliberately not listed: they are evidence a
    // human can resume by id, not sessions the user started.
    let sessions = store.list_root_sessions(50)?;
    if sessions.is_empty() {
        println!("No saved sessions.");
        return Ok(());
    }

    println!(
        "{:<16}  {:<24}  {:>4}  {:<30}  {}",
        "ID", "UPDATED", "MSGS", "MODEL", "TITLE"
    );
    for session in sessions {
        let short_id = short_session_id(&session.id);
        println!(
            "{:<16}  {:<24}  {:>4}  {:<30}  {}",
            short_id,
            session.updated_at,
            session.message_count,
            clip(&session.model, 30),
            clip(&session.title, 60)
        );
    }
    Ok(())
}

fn prompt_provider_details() -> Result<(String, String, String), Box<dyn Error>> {
    let provider_name = prompt("Input provider name:")?;
    let base_url = prompt("Input base url:")?;
    let api_key = prompt("Input api key:")?;
    Ok((provider_name, base_url, api_key))
}

fn choose_provider(cfg: &AgentsConfig) -> Result<(String, String, String), Box<dyn Error>> {
    if cfg.is_empty() {
        println!("No saved providers found. Please enter provider details:");
        let (provider_name, base_url, api_key) = prompt_provider_details()?;
        let saved_path = save_provider_config(&provider_name, &base_url, &api_key)?;
        println!("Saved config to {}", saved_path.display());
        return Ok((provider_name, base_url, api_key));
    }

    println!("\nAvailable providers:");
    for (idx, name) in cfg.keys().enumerate() {
        println!("[{}] {}", idx, name);
    }
    println!("[N] Add another provider");

    let choice = prompt("\nChoose an option (index or 'N' for new):")?;
    if choice.eq_ignore_ascii_case("n") || choice.eq_ignore_ascii_case("new") {
        let (provider_name, base_url, api_key) = prompt_provider_details()?;
        let saved_path = save_provider_config(&provider_name, &base_url, &api_key)?;
        println!("Saved config to {}", saved_path.display());
        Ok((provider_name, base_url, api_key))
    } else {
        let idx: usize = choice.parse().map_err(|_| "Invalid option")?;
        let (name, provider) = cfg.iter().nth(idx).ok_or("Invalid provider index")?;
        Ok((
            name.clone(),
            provider.base_url.clone(),
            provider.key.clone(),
        ))
    }
}

struct ChosenModel {
    id: String,
    context_window: Option<usize>,
}

async fn choose_model(
    client: &Client,
    base_url: &str,
    api_key: &str,
) -> Result<ChosenModel, Box<dyn Error>> {
    let models_res = fetch_models(client, base_url, api_key).await?;

    println!("\nAvailable models:");
    for (idx, model) in models_res.data.iter().enumerate() {
        println!("[{}] {}", idx, model.id);
    }

    let chosen_idx_str = prompt("\nChoose model index to chat (default 0):")?;
    let chosen_idx: usize = chosen_idx_str.parse().unwrap_or(0);
    let chosen = models_res
        .data
        .get(chosen_idx)
        .ok_or("Invalid model index")?;
    Ok(ChosenModel {
        id: chosen.id.clone(),
        context_window: chosen.context_window(),
    })
}

/// Best-effort lookup of the chosen model's context window. Providers that do
/// not implement `/models` (or omit the field) simply leave it unknown, so this
/// never blocks or fails a session; the timeout keeps a hung server from
/// delaying startup.
async fn lookup_context_window(
    client: &Client,
    base_url: &str,
    api_key: &str,
    model: &str,
) -> Option<usize> {
    // `fetch_models` may also query the provider's management API for limits,
    // so allow it the same 10s budget as the interactive `/models` command.
    let response = tokio::time::timeout(
        Duration::from_secs(10),
        fetch_models(client, base_url, api_key),
    )
    .await
    .ok()?
    .ok()?;
    response
        .data
        .into_iter()
        .find(|item| item.id == model)
        .and_then(|item| item.context_window())
}

struct NewTarget {
    provider: String,
    base_url: String,
    api_key: String,
    model: String,
    context_window: Option<usize>,
}

/// Resolves the provider/model for a new session, preferring `active.json` so
/// startup is non-interactive once a model has been used.
async fn choose_new_target(
    client: &Client,
    cfg: &AgentsConfig,
    cli: &Cli,
) -> Result<NewTarget, Box<dyn Error>> {
    let active = if cli.choose { None } else { load_active()? };

    let explicit_provider = match &cli.provider {
        Some(name) => {
            let provider = cfg.get(name).ok_or_else(|| {
                format!(
                    "provider '{}' is not in ~/.agents/config.json; run with --choose to add it",
                    name
                )
            })?;
            let saved_model = active
                .as_ref()
                .filter(|active| active.provider == *name)
                .map(|active| active.model.clone());
            Some((
                name.clone(),
                provider.base_url.clone(),
                provider.key.clone(),
                saved_model,
            ))
        }
        None => None,
    };

    let (provider, base_url, api_key, active_model) =
        if let Some((provider, base_url, api_key, saved_model)) = explicit_provider {
            (provider, base_url, api_key, saved_model)
        } else if let Some(active) = active
            .as_ref()
            .filter(|active| cfg.contains_key(&active.provider))
        {
            let provider = &cfg[&active.provider];
            (
                active.provider.clone(),
                provider.base_url.clone(),
                provider.key.clone(),
                Some(active.model.clone()),
            )
        } else {
            let (provider, base_url, api_key) = choose_provider(cfg)?;
            (provider, base_url, api_key, None)
        };

    let (model, context_window) = if let Some(model) =
        active_model.filter(|model| !model.is_empty())
    {
        println!(
            "Using saved model '{}' from provider '{}' (--choose to pick another).",
            model, provider
        );
        let window = lookup_context_window(client, &base_url, &api_key, &model).await;
        (model, window)
    } else {
        let chosen = choose_model(client, &base_url, &api_key).await?;
        (chosen.id, chosen.context_window)
    };

    Ok(NewTarget {
        provider,
        base_url,
        api_key,
        model,
        context_window,
    })
}

/// Records the model for the next new session without failing the current one.
fn remember_active(provider: &str, base_url: &str, model: &str) {
    let active = ActiveModel {
        provider: provider.to_string(),
        base_url: base_url.to_string(),
        model: model.to_string(),
    };
    if let Err(error) = save_active(&active) {
        eprintln!("warning: could not save ~/.agents/active.json: {}", error);
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let cli = match parse_args() {
        Ok(cli) => cli,
        Err(error) => {
            eprintln!("error: {}\n\n{}", error, usage());
            process::exit(2);
        }
    };

    let client = reqwest::Client::new();
    let db_path = database_path(&cli)?;
    let mut store = Store::open(&db_path)?;
    // The model's knowledge tools (`recall`, `note_*`, `memory_*`) reach the same
    // database. Set before any session runs; a second call is a no-op.
    tools::set_knowledge_db(&db_path);
    // Memory is files rather than rows, so the memory tools need their roots: the
    // launch directory for `project` entries and `$HOME` for `global` ones. Passed
    // explicitly so a test (or a future `--run-schedules` job with a different
    // cwd) can point them somewhere else without mutating the process environment.
    tools::set_memory_roots(chat::launch_dir(), home_dir()?);
    // Delegation needs the provider table and the agent directory, neither of
    // which the chat crate owns. Installed before any turn can ask for it.
    subagent::install();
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

    if cli.list {
        print_sessions(&store)?;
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
            println!(
                "warning: this job can change the working tree and has no permission rules."
            );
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

        let (launch, memory) = prompt_parts(&store);
        let parts = chat::PromptParts {
            launch_dir: &launch,
            memory: &memory,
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
                if cli.tui {
                    chat_tui::run_chat(
                        &client,
                        &loaded.session,
                        &api_key,
                        &cfg,
                        &mut store,
                        options,
                        history,
                        next_seq,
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
                    )
                    .await?;
                }
            }
        }
        return Ok(());
    }

    let mut target = choose_new_target(&client, &cfg, &cli).await?;

    let system_prompt = system_prompt();
    let options = SessionOptions {
        thinking: cli.thinking.unwrap_or(true),
        stream: cli.stream.unwrap_or(true),
        ..Default::default()
    };
    let options_json = options.to_json();
    let cwd = env::current_dir()?.canonicalize()?.display().to_string();
    let mut session = store.create_session(NewSession {
        provider: &target.provider,
        base_url: &target.base_url,
        model: &target.model,
        cwd: &cwd,
        system_prompt: &system_prompt,
        options_json: &options_json,
        context_window: target.context_window.map_or(0, |window| window as i64),
        // The builder profile: project reads, asks before writes, shell replacements
        // denied, web tools allowed for the leader.
        permissions: &permissions::default_session_rules(&cwd),
        ..NewSession::default()
    })?;
    remember_active(&target.provider, &target.base_url, &target.model);

    let short_id = short_session_id(&session.id);
    println!(
        "\nSaved session {} (resume with --resume {}).",
        session.id, short_id
    );

    let (launch, memory) = prompt_parts(&store);
    let parts = chat::PromptParts {
        launch_dir: &launch,
        memory: &memory,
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
            if cli.tui {
                chat_tui::run_chat(
                    &client,
                    &session,
                    &target.api_key,
                    &cfg,
                    &mut store,
                    options,
                    history,
                    next_seq,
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
                )
                .await?;
            }
        }
    }

    Ok(())
}

#[cfg(test)]
#[path = "../test/active.rs"]
mod tests;

#[cfg(test)]
#[path = "../test/mention_adapter.rs"]
mod mention_adapter_tests;

#[cfg(test)]
#[path = "../test/memory.rs"]
mod memory_tests;

#[cfg(test)]
#[path = "../test/approver.rs"]
mod approver_tests;

#[cfg(test)]
#[path = "../test/schedule_cli.rs"]
mod schedule_cli_tests;

#[cfg(test)]
#[path = "../test/migrate.rs"]
mod migrate_tests;

#[cfg(test)]
#[path = "../test/subagent_host.rs"]
mod subagent_host_tests;

#[cfg(test)]
#[path = "../test/mcp_cmd.rs"]
mod mcp_cmd_tests;
