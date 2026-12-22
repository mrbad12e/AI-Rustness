use std::path::PathBuf;

use agents::AgentStore;
use app::config::load_config;
use swarm::WorkerHost;

fn home_dir() -> Option<PathBuf> {
    crate::home_dir().ok()
}

/// Loads MCP declarations without connecting; connections remain lazy on mention.
pub(super) fn install_mcp() {
    let project = PathBuf::from(chat::launch_dir());
    let home = home_dir();
    let loaded = mcp::load(&project, home.as_deref());
    for warning in &loaded.warnings {
        eprintln!("! {warning}");
    }
    let servers: Vec<_> = loaded.servers.into_values().collect();
    if servers.is_empty() {
        return;
    }
    let names: Vec<&str> = servers.iter().map(|server| server.name.as_str()).collect();
    eprintln!(
        "mcp: {} server(s) configured ({}), connecting on first use",
        servers.len(),
        names.join(", ")
    );
    mcp::install(mcp::McpHub::from_configs(servers, loaded.warnings));
}

/// Loads project configuration and installs process-wide settings before any turn.
pub(super) fn install_project_config() -> app::project::Loaded {
    let home = home_dir();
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
            permissions::AdminMode::OsManaged => eprintln!(
                "config: administrative requests enabled (os-managed) — request_admin runs the \
                 exact operation with `sudo -n`; only a rule in your sudo policy can allow it"
            ),
            permissions::AdminMode::Privileged => eprintln!(
                "config: administrative requests enabled (privileged) — request_admin runs one \
                 command line you approve, with `sudo -n`; your sudo policy must allow it too"
            ),
        }
    }
    let thresholds = app::project::thresholds(&loaded.config);
    if thresholds != context::Thresholds::default() && context::set_thresholds(thresholds) {
        eprintln!(
            "config: compacting at {}% (critical {}%), keeping {} recent messages",
            thresholds.warn_percent, thresholds.critical_percent, thresholds.keep_recent
        );
    } else {
        context::set_thresholds(thresholds);
    }
    chat::cache::apply_ttl_from_env(loaded.config.cache_ttl_secs);
    if let Some(ttl) = chat::cache::ttl() {
        eprintln!("config: response caching enabled (TTL {}s)", ttl.as_secs());
    }
    if let Some(agent) = loaded.config.user_agent.as_deref()
        && chat::http::set_user_agent(agent)
    {
        eprintln!("config: User-Agent {}", chat::http::user_agent());
    }
    install_image_provider(&loaded.config);
    match app::semantic::install(
        std::path::Path::new(&chat::launch_dir()),
        std::env::var_os("HOME").map(PathBuf::from).as_deref(),
    ) {
        Ok(Some(config)) => eprintln!("config: semantic search via {}", config.describe()),
        Ok(None) => {}
        Err(error) => eprintln!("! embedding: {error:#}; semantic_search is unavailable"),
    }
    loaded
}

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

struct SwarmWorkerHost;

impl WorkerHost for SwarmWorkerHost {
    fn resolve(&self, spec: &swarm::WorkerSpec) -> Result<swarm::WorkerTarget, String> {
        let config = load_config().map_err(|error| format!("loading swarm providers: {error}"))?;
        let provider = config.get(&spec.provider).ok_or_else(|| {
            format!(
                "provider '{}' is not in ~/.agents/credential/config.json; a swarm worker \
                     needs a saved endpoint",
                spec.provider
            )
        })?;
        let agent = AgentStore::open()
            .ok()
            .and_then(|store| store.get(&spec.agent).ok().flatten());
        let (persona, permissions) = match agent {
            Some(agent) => (agent.system_prompt, agent.permissions),
            None => (String::new(), Vec::new()),
        };
        Ok(swarm::WorkerTarget {
            provider: spec.provider.clone(),
            base_url: provider.base_url.clone(),
            model: spec.model.clone(),
            dialect: provider.dialect().as_str().to_string(),
            api_key: provider.key.clone(),
            agent: spec.agent.clone(),
            persona,
            global_instructions: app::read_system_instructions(),
            permissions,
        })
    }
}

pub(super) fn install_swarm_worker_host() {
    let _ = swarm::set_worker_host(Box::new(SwarmWorkerHost));
}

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

pub(super) fn install_swarm_decision(project: &app::project::ProjectConfig) {
    let setting = project
        .swarm
        .as_ref()
        .and_then(|swarm| swarm.decision.as_ref());
    if let Some(setting) = setting
        && let Err(error) = setting.validate()
    {
        eprintln!("! swarm.decision: {error}; the decision layer is disabled");
        return;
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
