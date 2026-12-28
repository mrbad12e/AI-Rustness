use std::path::PathBuf;

use agents::AgentStore;
use app::config::load_config;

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

