mod subagent;

use std::env;
use std::error::Error;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::process;
use std::time::Duration;

use agents::AgentStore;
use app::config::{self, AgentsConfig, load_active, load_config, save_provider_config};
use app::models::fetch_models;
use app::prompt::prompt;
use app::{clip, prompt_parts, remember_active, short_session_id};
use chat::{SessionOptions, history_from_session, initial_history, system_prompt};
use commands::WorkflowStore;
use repl::{run_chat, run_once};
use reqwest::Client;
use store::{NewSession, Store};
use swarm::WorkerHost;

#[derive(Default)]
struct Cli {
    db: Option<PathBuf>,
    list: bool,
    /// `--gc-assets` deletes image files no message references, then exits.
    gc_assets: bool,
    resume: Option<String>,
    /// `--continue` resolves to the newest session started in this directory.
    continue_session: bool,
    rename: Option<(String, String)>,
    delete: Option<String>,
    thinking: Option<bool>,
    effort: Option<String>,
    stream: Option<bool>,
    provider: Option<String>,
    prompt: Option<String>,
    choose: bool,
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
    /// `--web` starts the local web dashboard instead of a chat session.
    web: bool,
    web_port: Option<u16>,
    web_allow_remote: bool,
}

const DEFAULT_WEB_PORT: u16 = 8787;
/// Prints what a chosen effort level actually becomes on this endpoint.
///
/// Silent when the level is sent verbatim, when the endpoint has no effort
/// control, or when thinking is off: a note on every command would be noise, and
/// the point is to speak only when the request differs from the request.
fn print_effort_note_for(
    dialect: chat::Dialect,
    base_url: &str,
    model: &str,
    provider: &str,
    options: &SessionOptions,
) {
    if let Some(note) = chat::effective_effort_note(
        dialect,
        provider,
        base_url,
        model,
        options.reasoning_adapter,
        options,
    ) {
        eprintln!("effort: {note}");
    }
}
fn usage() -> &'static str {
    "Usage: my-rust-harness [OPTIONS]

Options:
  -l, --list                  List saved sessions and exit
      --gc-assets             Delete image files no message references, and exit
  -r, --resume <ID>           Resume a session by id prefix or 'latest'
  -c, --continue              Continue the newest session started in this directory
      --rename <ID> <TITLE>   Rename a session and exit
      --delete <ID>           Delete a session (and its messages) and exit
      --effort LEVEL          Reasoning: none, minimal, low, medium, high, xhigh,
                              max, default or off
      --thinking              Enable extended thinking (the default)
      --no-thinking           Disable extended thinking for this session
      --stream                Stream responses (default for new sessions)
      --no-stream             Disable streamed responses
      --provider <NAME>       Use a saved provider for a new session
      --prompt <TEXT>         Send one prompt, save the turn, and exit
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
      --web                   Start the local web dashboard and exit (Ctrl-C stops)
      --web-port <PORT>       Port for --web (default 8787)
      --web-allow-remote      Bind 0.0.0.0 instead of 127.0.0.1. Remote access sends
                              local files over the network
  -h, --help                  Show this help

Environment:
  HARNESS_WEB_TOKEN           Token required in the Authorization header for
                              every /api request to the dashboard. If unset, no
                              token is checked. A token is recommended on shared
                              machines."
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
            "--continue" | "-c" => cli.continue_session = true,
            "--list" | "-l" => cli.list = true,
            "--gc-assets" => cli.gc_assets = true,
            "--schedules" => cli.schedules = true,
            "--schedule-enable" => {
                cli.schedule_enable = Some(
                    args.next()
                        .ok_or_else(|| "--schedule-enable requires a name".to_string())?,
                );
            }
            "--schedule-disable" => {
                cli.schedule_disable = Some(
                    args.next()
                        .ok_or_else(|| "--schedule-disable requires a name".to_string())?,
                );
            }
            "--schedule-delete" => {
                cli.schedule_delete = Some(
                    args.next()
                        .ok_or_else(|| "--schedule-delete requires a name".to_string())?,
                );
            }
            "--run-schedules" => cli.run_schedules = true,
            "--web" => cli.web = true,
            "--web-allow-remote" => cli.web_allow_remote = true,
            "--web-port" => {
                cli.web_port = Some(
                    args.next()
                        .ok_or_else(|| "--web-port requires a port number".to_string())?
                        .parse()
                        .map_err(|_| "--web-port must be a number".to_string())?,
                );
            }
            "--schedule-add" => {
                cli.schedule_add = Some(
                    args.next()
                        .ok_or_else(|| "--schedule-add requires a name".to_string())?,
                );
            }
            "--schedule-mode" => {
                cli.schedule_mode =
                    Some(args.next().ok_or_else(|| {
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
                cli.schedule_rules =
                    Some(PathBuf::from(args.next().ok_or_else(|| {
                        "--schedule-rules requires a path".to_string()
                    })?));
            }
            "--schedule-task" => {
                cli.schedule_task = Some(
                    args.next()
                        .ok_or_else(|| "--schedule-task requires text".to_string())?,
                );
            }
            "--effort" => {
                let value = args.next().ok_or("--effort requires a level")?;
                SessionOptions::default().set_effort(&value)?;
                cli.effort = Some(value);
                cli.thinking = None;
            }
            "--thinking" => cli.thinking = Some(true),
            "--no-thinking" => cli.thinking = Some(false),
            "--stream" => cli.stream = Some(true),
            "--no-stream" => cli.stream = Some(false),
            "--choose" => cli.choose = true,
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
            _ if arg.starts_with("--web-port=") => {
                cli.web_port = Some(
                    arg["--web-port=".len()..]
                        .parse()
                        .map_err(|_| "--web-port must be a number".to_string())?,
                );
            }
            other => return Err(format!("unknown argument: {}", other)),
        }
    }

    if cli.resume.is_some() && cli.continue_session {
        return Err("--resume and --continue both name the session to open".to_string());
    }
    let actions = [
        cli.list,
        cli.resume.is_some() || cli.continue_session,
        cli.rename.is_some(),
        cli.delete.is_some(),
        cli.web,
    ]
    .into_iter()
    .filter(|active| *active)
    .count();
    if actions > 1 {
        return Err(
            "choose only one of --list, --resume/--continue, --rename, --delete, --web".to_string(),
        );
    }
    if !cli.web && (cli.web_port.is_some() || cli.web_allow_remote) {
        return Err("--web-port and --web-allow-remote require --web".to_string());
    }
    if (cli.resume.is_some() || cli.continue_session) && (cli.provider.is_some() || cli.choose) {
        return Err(
            "--provider and --choose only apply to new sessions, not --resume/--continue"
                .to_string(),
        );
    }
    if cli.prompt.is_some() && (cli.list || cli.rename.is_some() || cli.delete.is_some() || cli.web)
    {
        return Err(
            "--prompt cannot be combined with --list, --rename, --delete, or --web".to_string(),
        );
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

/// Loads `.agents/config.toml` (project, then global) and applies what is
/// process-wide.
///
/// Everything else the file sets is read where it is needed — the price table by
/// `/cost`, the options by session creation — because those are per-call values. The
/// disabled-tool list is different: it has to be in place before the first turn
/// builds its tool list, so it is installed here.
///
/// A warning goes to stderr rather than stopping the run: a committed project config
/// is shared code, and a typo in it must not make the harness unusable for everyone
/// who checks the repository out.
fn install_project_config() -> app::project::Loaded {
    let home = home_dir().ok();
    let loaded = app::project::load(std::path::Path::new(&chat::launch_dir()), home.as_deref());
    for warning in &loaded.warnings {
        eprintln!("! {warning}");
    }
    if tools::set_disabled_tools(loaded.config.disabled_tools.clone()) {
        let disabled = &loaded.config.disabled_tools;
        if !disabled.is_empty() {
            eprintln!(
                "config: {} tool(s) disabled by .agents/config.toml ({})",
                disabled.len(),
                disabled.join(", ")
            );
        }
    }
    // Administrative requests are process-wide, and read from the **user's** file
    // only: a project may narrow access, never grant it, and "the model may ask a
    // human to install packages" is not a setting a checked-out repository should
    // be able to turn on. A refusal here is silent because the model is told the
    // feature is disabled when it tries to use it.
    let admin = app::admin::load(home.as_deref());
    for warning in &admin.warnings {
        eprintln!("! {warning}");
    }
    let admin_enabled = admin.settings.enabled;
    let admin_mode = admin.settings.mode();
    tools::set_admin_settings(admin.settings);
    if admin_enabled {
        match admin_mode {
            permissions::AdminMode::Manual => eprintln!(
                "config: administrative requests enabled (manual mode) — request_admin asks you, \
                 runs nothing itself, and grants the model no privilege"
            ),
            // The sentence names the authority, because in this mode the harness
            // really does run the command: what bounds it is the sudoers rule and
            // nothing else.
            permissions::AdminMode::OsManaged => eprintln!(
                "config: administrative requests enabled (os-managed) — request_admin runs the \
                 exact operation with `sudo -n`; only a rule in your sudo policy can allow it"
            ),
            // Level 3: the model names a program and its argv, and nothing runs
            // until a person approves that exact command line. Both sentences are
            // printed because both controls are real, and neither replaces the
            // other.
            permissions::AdminMode::Privileged => eprintln!(
                "config: administrative requests enabled (privileged) — request_admin runs one \
                 command line you approve, with `sudo -n`; your sudo policy must allow it too"
            ),
        }
    }
    // The compaction thresholds are process-wide for the same reason: the gauge,
    // the level and the compaction itself must all consult one set.
    let thresholds = app::project::thresholds(&loaded.config);
    if thresholds != context::Thresholds::default() && context::set_thresholds(thresholds) {
        eprintln!(
            "config: compacting at {}% (critical {}%), keeping {} recent messages",
            thresholds.warn_percent, thresholds.critical_percent, thresholds.keep_recent
        );
    } else {
        // Even when the file says nothing, install the defaults: `thresholds()` then
        // has a value from startup rather than from the first caller to ask.
        context::set_thresholds(thresholds);
    }
    // The response cache TTL is process-wide: the cache is a single in-memory
    // store, so the TTL must be set once at startup rather than per session.
    chat::cache::apply_ttl_from_env(loaded.config.cache_ttl_secs);
    if let Some(ttl) = chat::cache::ttl() {
        eprintln!("config: response caching enabled (TTL {}s)", ttl.as_secs());
    }
    // The client identity is process-wide for the same reason: it is installed
    // before the one `reqwest::Client` this run uses is built, so a turn, its
    // `/models` lookup and its compaction cannot present different identities to
    // the same gateway. A gateway that gates on the header answers `403`, so the
    // value is reported rather than kept silent.
    if let Some(agent) = loaded.config.user_agent.as_deref()
        && chat::http::set_user_agent(agent)
    {
        eprintln!("config: User-Agent {}", chat::http::user_agent());
    }
    install_image_provider(&loaded.config);
    // The embedding endpoint for the optional semantic search, installed before any
    // turn can call `semantic_search`. A failure here is a warning, not a refusal: the
    // keyword tools are the default path and a bad `[embedding]` section must not stop
    // a session.
    match app::semantic::install(
        std::path::Path::new(&chat::launch_dir()),
        std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .as_deref(),
    ) {
        Ok(Some(config)) => eprintln!("config: semantic search via {}", config.describe()),
        Ok(None) => {}
        Err(error) => eprintln!("! embedding: {error:#}; semantic_search is unavailable"),
    }
    loaded
}

/// Hands `generate_image` its endpoint, model and default directory.
///
/// The key comes from `~/.agents/credential/config.json`, resolved by the
/// provider name the `[image]` section names — never from the project file, which
/// is safe to commit. A provider that is missing or unreadable is reported and
/// leaves the tool in its "not configured" state rather than failing the run: a
/// project that only adds a price table must keep working.
fn install_image_provider(config: &app::project::ProjectConfig) {
    let Some(setting) = &config.image else {
        return;
    };
    let providers = match app::config::load_config() {
        Ok(providers) => providers,
        Err(error) => {
            eprintln!("! image: could not read the provider config: {error}");
            return;
        }
    };
    let Some(provider) = providers.get(&setting.provider) else {
        eprintln!(
            "! image: no provider named '{}' in ~/.agents/credential/config.json; \
             generate_image is unavailable",
            setting.provider
        );
        return;
    };
    // A relative directory is relative to the launch directory, the same rule every
    // other tool path follows; resolving it here means the tool never has to guess.
    let dir = std::path::Path::new(&setting.dir);
    let dir = if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        std::path::Path::new(&chat::launch_dir()).join(dir)
    };
    tools::configure_images(Some(tools::ImageConfig {
        base_url: setting
            .base_url
            .clone()
            .unwrap_or_else(|| provider.base_url.clone()),
        adapter: setting.adapter,
        api_key: provider.key.clone(),
        model: setting.model.clone(),
        size: setting.size.clone(),
        dir,
    }));
    eprintln!(
        "config: image generation via {} ({}, {})",
        setting.provider, setting.model, setting.size
    );
}

/// Resolve a schedule by exact name (names are unique), for the management flags.
fn find_schedule(store: &Store, name: &str) -> Result<store::Schedule, Box<dyn Error>> {
    Ok(app::schedule::find(store, name)?)
}

/// Build a schedule from the CLI flags.
///
/// Defaults are the safe ones: `propose` mode and the built-in dream pass, which
/// cannot modify the working tree. `apply` mode with no rules is refused by the
/// shared creation path, and this function does not paper over that error.
fn create_schedule(
    store: &Store,
    cli: &Cli,
    name: &str,
) -> Result<store::Schedule, Box<dyn Error>> {
    // Read and validate the rule file here, and hand the *re-serialized* form to
    // `app::schedule::create`: the store re-parses it, so a typo cannot create a job
    // whose rules silently fail to apply at run time (which would leave it running
    // under the policy default — the behaviour this check exists to prevent). The
    // reader already names the path and the accepted kinds, so its error is passed
    // through unchanged rather than wrapped a second time.
    let rules_json = match cli.schedule_rules.as_deref() {
        Some(path) => Some(app::schedule::load_rule_file(path)?),
        None => None,
    };
    let created = app::schedule::create(
        store,
        &app::schedule::NewJob {
            name,
            task: cli.schedule_task.as_deref(),
            mode: cli.schedule_mode.as_deref(),
            every_minutes: cli.schedule_every,
            rules_json: rules_json.as_deref(),
            cwd: &chat::launch_dir(),
        },
    )?;
    // `create` reports what it ignored rather than printing, so the flags and the
    // slash command describe the same job the same way.
    for warning in &created.warnings {
        eprintln!("note: {warning}");
    }
    Ok(created.schedule)
}

fn print_schedules(store: &Store) -> Result<(), Box<dyn Error>> {
    // The same formatter `/schedule list` uses: a job that reads as safe in one and
    // unsafe in the other would be worse than no listing at all.
    for line in app::schedule::report_lines(store)? {
        println!("{line}");
    }
    Ok(())
}

/// Run every due job, as an external scheduler would.
async fn run_due_schedules(
    client: &reqwest::Client,
    store: &mut Store,
) -> Result<(), Box<dyn Error>> {
    let now = store.now_iso()?;
    if store.due_schedules(&now)?.is_empty() {
        return Ok(());
    }
    let api_key = active_api_key()?;
    let outcomes = repl::schedule::run_due_schedules(client, store, &api_key).await?;
    for line in repl::schedule::summarize(&outcomes) {
        println!("{line}");
    }
    Ok(())
}

/// Resolve worker targets from saved providers at attempt time.
struct SwarmWorkerHost;

impl WorkerHost for SwarmWorkerHost {
    fn resolve(&self, spec: &swarm::WorkerSpec) -> Result<swarm::WorkerTarget, String> {
        // Providers may be migrated or added after startup.
        let config = load_config().map_err(|error| format!("loading swarm providers: {error}"))?;
        let provider = config.get(&spec.provider).ok_or_else(|| {
            format!(
                "provider '{}' is not in ~/.agents/credential/config.json; a swarm worker \
                     needs a saved endpoint",
                spec.provider
            )
        })?;

        let dialect = provider.dialect();
        let base_url = provider.base_url.clone();
        let api_key = provider.key.clone();

        // The persona and rules, when the plan named an installed agent. The
        // worker's own prompt sits beside this; this is only the agent's
        // instructions and the policy its JSON declares.
        let agent = AgentStore::open()
            .ok()
            .and_then(|store| store.get(&spec.agent).ok().flatten());
        // Empty rules mean "no profile named", not "unrestricted": the worker then
        // keeps the capability rules `scope::compile` produced. The worker bounds
        // them with the orchestrator's denies before writing them on the session.
        let (persona, permissions) = match agent {
            Some(agent) => (agent.system_prompt, agent.permissions),
            None => (String::new(), Vec::new()),
        };

        Ok(swarm::WorkerTarget {
            provider: spec.provider.clone(),
            base_url,
            model: spec.model.clone(),
            dialect: dialect.as_str().to_string(),
            api_key,
            agent: spec.agent.clone(),
            persona,
            global_instructions: app::read_system_instructions(),
            permissions,
        })
    }
}

/// Installs `SwarmWorkerHost` at startup, before any turn can start a worker.
fn install_swarm_worker_host() {
    // First call wins: the host is resolved once per process.
    let _ = swarm::set_worker_host(Box::new(SwarmWorkerHost));
}

/// Resolves the decision endpoint from saved credentials. The model or a project
/// roster never picks it; only the host configuration does.
struct HostDecisionResolver;

impl swarm::decision::DecisionEndpointResolver for HostDecisionResolver {
    fn resolve(
        &self,
        selection: &swarm::decision::EndpointSelection,
    ) -> Result<swarm::decision::ResolvedEndpoint, anyhow::Error> {
        let config = load_config()
            .map_err(|error| anyhow::anyhow!("loading decision providers: {error}"))?;
        let provider = config.get(&selection.provider).ok_or_else(|| {
            anyhow::anyhow!(
                "provider '{}' is not in ~/.agents/credential/config.json; the swarm \
                 decision layer needs a saved endpoint",
                selection.provider
            )
        })?;
        if provider.key.is_empty() {
            anyhow::bail!(
                "provider '{}' has no API key in ~/.agents/credential/config.json",
                selection.provider
            );
        }
        let session = swarm::decision::endpoint::session_for(
            selection,
            &provider.base_url,
            provider.dialect().as_str(),
            &chat::launch_dir(),
        );
        Ok(swarm::decision::ResolvedEndpoint {
            session,
            api_key: provider.key.clone(),
        })
    }
}

/// Installs the host-selected decision layer from `[swarm.decision]` (default:
/// NVIDIA Nemotron 3.5 Decision 8B). Invalid settings disable the layer with a
/// warning rather than guessing another endpoint.
fn install_swarm_decision(project: &app::project::ProjectConfig) {
    let setting = project
        .swarm
        .as_ref()
        .and_then(|swarm| swarm.decision.as_ref());
    if let Some(setting) = setting {
        if let Err(error) = setting.validate() {
            eprintln!("! swarm.decision: {error}; the decision layer is disabled");
            return;
        }
    }
    let defaults = swarm::DecisionSettings::default();
    let settings = match setting {
        Some(setting) => swarm::DecisionSettings {
            provider: setting.provider.clone(),
            model: setting.model.clone(),
            effort: setting.effort,
            wire: match setting.wire.as_deref() {
                Some("chat") => Some(swarm::DecisionWire::Chat),
                Some("decisions") => Some(swarm::DecisionWire::Decisions),
                _ => None,
            },
            max_rounds: setting.max_rounds.unwrap_or(defaults.max_rounds),
            max_replans: setting.max_replans.unwrap_or(defaults.max_replans),
            max_retries_per_task: setting
                .max_retries_per_task
                .unwrap_or(defaults.max_retries_per_task),
        },
        None => defaults,
    };
    match swarm::decision::install(settings.clone(), Box::new(HostDecisionResolver)) {
        Ok(()) => eprintln!(
            "config: swarm decision via {} / {}",
            settings.provider.as_deref().unwrap_or("(root)"),
            settings.model.as_deref().unwrap_or("(root)")
        ),
        Err(error) => eprintln!("! swarm decision layer not installed: {error}"),
    }
}

/// The key for whichever provider the last session used.
fn active_api_key() -> Result<String, Box<dyn Error>> {
    let active = config::load_active()
        .map_err(|error| format!("reading the last-used model: {error}"))?
        .ok_or_else(|| {
            "no last-used model is recorded; run the harness once interactively first".to_string()
        })?;
    load_config()?
        .get(&active.provider)
        .map(|provider| provider.key.clone())
        .ok_or_else(|| {
            format!(
                "provider '{}' is not in ~/.agents/config.json",
                active.provider
            )
            .into()
        })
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
    /// The wire format the chosen provider speaks, resolved from its `type` and
    /// base URL. Carried into the session row so every later request speaks the
    /// protocol the endpoint actually implements.
    dialect: chat::Dialect,
}

/// Resolves the provider/model for a new session.
///
/// Precedence, highest first: `--provider`, the project config's `model`/`provider`,
/// `active.json`, then the interactive menus. The config sits *above* `active.json`
/// on purpose — a repository that pins a model must get it for a new session even
/// though some other model was used last, which is what makes a committed preference
/// mean anything. `--choose` clears all of them, because it is an explicit request to
/// be asked.
async fn choose_new_target(
    client: &Client,
    cfg: &AgentsConfig,
    cli: &Cli,
    project: &app::project::ProjectConfig,
) -> Result<NewTarget, Box<dyn Error>> {
    // The pair the config names: `(provider, model)`, either of which may be absent.
    // Resolved separately because a file may pin only the provider (keep whatever
    // model, on that endpoint) or only the model (find its provider).
    let (config_provider, config_model) = if cli.choose {
        (None, None)
    } else {
        (project.provider.clone(), project.model.clone())
    };
    let active = if cli.choose { None } else { load_active()? };

    // Whichever provider wins, the model has to be the one belonging to it: a
    // config model pinned under a `--provider` flag would otherwise be requested
    // from an endpoint that has never heard of it.
    let chosen_provider = match (&cli.provider, &config_provider) {
        (Some(name), _) => Some(name.clone()),
        (None, Some(name)) => Some(name.clone()),
        (None, None) => active
            .as_ref()
            .map(|active| active.provider.clone())
            .filter(|name| cfg.contains_key(name)),
    };

    let Some(provider_name) = chosen_provider else {
        let (provider, base_url, api_key) = choose_provider(cfg)?;
        let chosen = choose_model(client, &base_url, &api_key).await?;
        // A provider added just now may not be in `cfg` yet: `choose_provider`
        // writes it, so the dialect is whatever it wrote. Reading it back rather
        // than inferring again keeps one authority for the decision.
        let dialect = cfg
            .get(&provider)
            .map(|provider| provider.dialect())
            .unwrap_or_else(|| chat::Dialect::infer(&base_url));
        return Ok(NewTarget {
            provider,
            base_url,
            api_key,
            model: chosen.id,
            context_window: chosen.context_window,
            dialect,
        });
    };

    let provider = cfg.get(&provider_name).ok_or_else(|| {
        format!(
            "provider '{}' is not in ~/.agents/config.json; run with --choose to add it",
            provider_name
        )
    })?;
    let base_url = provider.base_url.clone();
    let api_key = provider.key.clone();
    let dialect = provider.dialect();

    // The model: the config wins, then the last-used model *on this provider* (a
    // model saved for a different provider is not a preference here), then a menu.
    let model = config_model.or_else(|| {
        active
            .as_ref()
            .filter(|active| active.provider == provider_name)
            .map(|active| active.model.clone())
            .filter(|model| !model.is_empty())
    });

    let (model, context_window) = match model {
        Some(model) => {
            println!(
                "Using model '{}' from provider '{}' (--choose to pick another).",
                model, provider_name
            );
            let window = lookup_context_window(client, &base_url, &api_key, &model).await;
            (model, window)
        }
        None => {
            let chosen = choose_model(client, &base_url, &api_key).await?;
            (chosen.id, chosen.context_window)
        }
    };

    Ok(NewTarget {
        provider: provider_name,
        base_url,
        api_key,
        model,
        context_window,
        dialect,
    })
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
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

    // Resolve the fallback chain from the project config and the credentials.
    // Each entry names a provider in `~/.agents/credential/config.json` and
    // optionally a model; an unknown provider is warned and skipped, so one
    // typo does not disable the whole chain.
    {
        let mut resolved = Vec::new();
        for entry in &project_config.config.fallback {
            let Some(cred) = cfg.get(&entry.provider) else {
                eprintln!(
                    "config: fallback provider '{}' is not in ~/.agents/config.json; skipped",
                    entry.provider
                );
                continue;
            };
            let model = entry
                .model
                .clone()
                .unwrap_or_else(|| project_config.config.model.clone().unwrap_or_default());
            if model.is_empty() {
                eprintln!(
                    "config: fallback provider '{}' has no model (and no project model is set); skipped",
                    entry.provider
                );
                continue;
            }
            resolved.push(chat::FallbackTarget {
                provider: entry.provider.clone(),
                base_url: cred.base_url.clone(),
                model,
                api_key: cred.key.clone(),
                // A fallback may be a different vendor, so its protocol travels
                // with it; the turn loop switches the session's dialect and
                // endpoint together.
                dialect: cred.dialect(),
            });
        }
        if !resolved.is_empty() {
            let names: Vec<String> = resolved
                .iter()
                .map(|f| format!("{}:{}", f.provider, f.model))
                .collect();
            eprintln!(
                "config: {} fallback provider(s) configured ({})",
                resolved.len(),
                names.join(", ")
            );
        }
        chat::set_fallbacks(resolved);
    }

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
            print_effort_note_for(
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
        print_effort_note_for(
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
#[path = "../test/schedule_cli.rs"]
mod schedule_cli_tests;

#[cfg(test)]
#[path = "../test/subagent_host.rs"]
mod subagent_host_tests;
