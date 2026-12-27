//! `/doctor`: the checks that otherwise fail one at a time, mid-turn.
//!
//! Every check here is the *same* check the failing code path uses — the sandbox
//! lookup `bash` uses, the store's own write lock, the MCP loader, the provider
//! fetch — so a green line is evidence rather than a parallel implementation
//! agreeing with itself. `/doctor` never changes anything: the database check
//! takes and rolls back a lock, and the model check is a plain `/models` GET.

use std::path::{Path, PathBuf};

use reqwest::Client;
use store::{Session, Store};

use crate::config::{self, ActiveModel, AgentsConfig};
use crate::models::fetch_models_timeout;

/// How one check came out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    /// Usable, but something worth knowing (a broken MCP manifest costs one
    /// server, not the session).
    Warn,
    /// This part will fail when used.
    Fail,
}

/// One line of the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// The area checked, e.g. `sandbox`.
    pub name: &'static str,
    pub status: Status,
    pub detail: String,
}

impl Check {
    fn ok(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            status: Status::Ok,
            detail: detail.into(),
        }
    }

    fn warn(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            status: Status::Warn,
            detail: detail.into(),
        }
    }

    fn fail(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            status: Status::Fail,
            detail: detail.into(),
        }
    }
}

/// The local inputs, passed explicitly so a test never reads the real `$HOME`.
pub struct Local<'a> {
    pub config: &'a AgentsConfig,
    pub active: Option<&'a ActiveModel>,
    pub store: &'a Store,
    pub project: &'a Path,
    pub home: Option<&'a Path>,
}

pub(crate) fn tool_usage(store: &Store) -> Check {
    let rows = match store.recent_tool_results(500) {
        Ok(rows) => rows,
        Err(e) => return Check::warn("Tool usage", e.to_string()),
    };
    let mut totals = std::collections::BTreeMap::<&str, [usize; 4]>::new();
    for name in ["recall", "note_search", "memory_search", "semantic_search"] {
        totals.entry(name).or_default();
    }
    for (name, child, error, text) in &rows {
        let counts = totals.entry(name).or_default();
        counts[usize::from(*child)] += 1;
        if *error {
            counts[2] += 1;
        } else if let Some(body) = text.strip_prefix(&format!("[tool result: {name}]\n"))
            && tools::empty_search(name, body)
        {
            counts[3] += 1;
        }
    }
    let mut detail = format!(
        "last {} results across sessions (leader/child/errors/empty searches)",
        rows.len()
    );
    for (name, [leader, child, errors, empty]) in totals {
        detail.push_str(&format!("\n    {name}: {leader}/{child}/{errors}/{empty}"));
    }
    Check::ok("Tool usage", detail)
}

/// Runs every check that does not need the network.
pub fn local_checks(local: &Local<'_>) -> Vec<Check> {
    vec![
        check_sandbox(),
        check_providers(local.config, local.active),
        check_database(local.store),
        tool_usage(local.store),
        check_mcp(local.project, local.home),
    ]
}

/// Runs the local checks and then reaches the configured provider.
///
/// The network probe is last and is the only slow step (`fetch_models_timeout`
/// bounds it at ten seconds), so a dead endpoint cannot hide the local
/// diagnostics behind itself.
pub async fn run(client: &Client, store: &Store, session: &Session, api_key: &str) -> Vec<Check> {
    let config = config::load_config().unwrap_or_default();
    let active = config::load_active().ok().flatten();
    let project = PathBuf::from(chat::launch_dir());
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut checks = local_checks(&Local {
        config: &config,
        active: active.as_ref(),
        store,
        project: &project,
        home: home.as_deref(),
    });
    checks.push(check_model(client, session, api_key).await);
    checks
}

fn check_sandbox() -> Check {
    match tools::sandbox::availability() {
        Ok(detail) => Check::ok("sandbox", detail),
        Err(detail) => Check::fail("sandbox", detail),
    }
}

fn check_providers(config: &AgentsConfig, active: Option<&ActiveModel>) -> Check {
    let path = config::config_path()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| "~/.agents/credential/config.json".to_string());
    if config.is_empty() {
        return Check::fail(
            "providers",
            format!("no providers configured in {path}; run /provider to add one"),
        );
    }
    let count = config.len();
    let Some(active) = active else {
        return Check::warn(
            "providers",
            format!(
                "{count} provider(s) in {path}, but no last-used model is recorded; \
                 a new session will ask which to use"
            ),
        );
    };
    let Some(provider) = config.get(&active.provider) else {
        return Check::fail(
            "providers",
            format!(
                "the last-used provider '{}' is not in {path}; run /provider",
                active.provider
            ),
        );
    };
    if provider.key.trim().is_empty() {
        return Check::fail(
            "providers",
            format!(
                "'{}' has no API key in {path}; run /provider to replace it",
                active.provider
            ),
        );
    }
    if !provider.base_url.starts_with("http://") && !provider.base_url.starts_with("https://") {
        return Check::fail(
            "providers",
            format!(
                "'{}' has base URL '{}', which is not an http(s) URL",
                active.provider, provider.base_url
            ),
        );
    }
    Check::ok(
        "providers",
        format!(
            "{count} provider(s) in {path}; '{}' is the last used and has a key",
            active.provider
        ),
    )
}

fn check_database(store: &Store) -> Check {
    let path = store.path().display().to_string();
    match store.verify_writable() {
        Ok(()) => Check::ok("database", format!("writable at {path}")),
        Err(error) => Check::fail("database", format!("not writable at {path}: {error:#}")),
    }
}

fn check_mcp(project: &Path, home: Option<&Path>) -> Check {
    let loaded = mcp::load(project, home);
    if loaded.warnings.is_empty() {
        if loaded.servers.is_empty() {
            return Check::ok("mcp", "no servers configured (project or global)");
        }
        return Check::ok(
            "mcp",
            format!(
                "{} server(s) configured, no manifest warnings",
                loaded.servers.len()
            ),
        );
    }
    let first = loaded
        .warnings
        .first()
        .map(String::as_str)
        .unwrap_or("a manifest could not be read");
    Check::warn(
        "mcp",
        format!(
            "{} manifest warning(s) among {} server(s); first: {first}",
            loaded.warnings.len(),
            loaded.servers.len()
        ),
    )
}

async fn check_model(client: &Client, session: &Session, api_key: &str) -> Check {
    if session.model.trim().is_empty() {
        return Check::warn("model", "the session has no model name");
    }
    if session.base_url.trim().is_empty() {
        return Check::fail("model", "the session has no provider base URL");
    }
    let dialect = chat::Dialect::parse(&session.dialect);
    match fetch_models_timeout(client, &session.base_url, api_key, dialect).await {
        Ok(models) => {
            if models.data.iter().any(|item| item.id == session.model) {
                Check::ok(
                    "model",
                    format!(
                        "'{}' is listed by {}",
                        session.model,
                        session.base_url.trim_end_matches('/')
                    ),
                )
            } else {
                Check::warn(
                    "model",
                    format!(
                        "{} answered, but '{}' is not in its model list; a turn may still work",
                        session.base_url.trim_end_matches('/'),
                        session.model
                    ),
                )
            }
        }
        Err(error) => {
            let base = session.base_url.trim_end_matches('/');
            let detail = error.to_string();
            // `/models` is optional in practice: a gateway that proxies chat
            // completions may not expose it. A 404/405 there is not evidence
            // that a turn will fail, so it must not send the user chasing a
            // dead provider.
            if detail.contains("404") || detail.contains("405") {
                Check::warn(
                    "model",
                    format!(
                        "{base} answered, but it does not expose /models ({detail}); a turn may still work"
                    ),
                )
            } else {
                Check::fail("model", format!("could not reach {base}: {detail}"))
            }
        }
    }
}

/// The report, one line per row with a summary header.
///
/// The header counts by status so the first line (the transcript block's title in
/// the TUI) already answers "is anything wrong?".
pub fn report_lines(checks: &[Check]) -> Vec<String> {
    let ok = checks
        .iter()
        .filter(|check| check.status == Status::Ok)
        .count();
    let warn = checks
        .iter()
        .filter(|check| check.status == Status::Warn)
        .count();
    let fail = checks
        .iter()
        .filter(|check| check.status == Status::Fail)
        .count();
    let mut lines = vec![format!(
        "Doctor — {ok} ok, {warn} warning(s), {fail} failed"
    )];
    for check in checks {
        let tag = match check.status {
            Status::Ok => "ok  ",
            Status::Warn => "warn",
            Status::Fail => "fail",
        };
        lines.push(format!("  [{tag}] {}: {}", check.name, check.detail));
    }
    if fail == 0 && warn == 0 {
        lines.push("  Everything checked looks usable.".to_string());
    } else if fail > 0 {
        lines.push("  Fix the failed checks first; /doctor changes nothing itself.".to_string());
    }
    lines
}
