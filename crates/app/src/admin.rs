//! The `[administration]` settings, and the `/admin` report.
//!
//! **Only the user's own file is read here.** `app::project` merges a project's
//! `.agents/config.toml` over the user's, which is right for a model pin or a
//! price table and wrong for this section: a repository must never be able to
//! switch on "the model may ask a human to install packages". So this module
//! reads `$HOME/.agents/config.toml` and nothing else, and the front ends pass
//! the same value to `tools::set_admin_settings`, which is what the turn, the
//! tool catalog and `/admin` all consult.
//!
//! Reading the file twice (here and in `project::load`) is deliberate. The two
//! parses have different failure policies — an unknown project key is ignored so
//! a newer binary's file still loads — and this one is separately allowed to say
//! "administration stays off" while the rest of the file works.

use std::path::{Path, PathBuf};

use anyhow::Result;
use permissions::AdminSettings;
use serde::Deserialize;
use store::{ADMIN_HISTORY_LIMIT, AdminRecord, Store};

/// How many rows `/admin history` prints.
pub const ADMIN_HISTORY_LONG: usize = 50;

/// The loaded settings plus what the user should know about them.
pub struct LoadedAdmin {
    pub settings: AdminSettings,
    pub warnings: Vec<String>,
    /// The file that was read, whether or not it existed.
    pub path: PathBuf,
}

/// `$HOME/.agents/config.toml`.
pub fn user_config_path(home: &Path) -> PathBuf {
    home.join(".agents").join(crate::project::CONFIG_FILE)
}

/// The schema of the one section this module owns.
#[derive(Deserialize)]
struct UserConfig {
    #[serde(default)]
    administration: Option<AdminSettings>,
}

/// Reads the user's `[administration]` section.
///
/// No home directory means no configuration and therefore no administration: the
/// feature is off unless a file that only the user can write says otherwise.
pub fn load(home: Option<&Path>) -> LoadedAdmin {
    let Some(home) = home else {
        return LoadedAdmin {
            settings: AdminSettings::default(),
            warnings: vec![
                "administration: HOME is not set, so administrative requests stay disabled"
                    .to_string(),
            ],
            path: PathBuf::from("<no home>"),
        };
    };
    let path = user_config_path(home);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return LoadedAdmin {
                settings: AdminSettings::default(),
                warnings: Vec::new(),
                path,
            };
        }
        Err(error) => {
            return LoadedAdmin {
                settings: AdminSettings::default(),
                warnings: vec![format!(
                    "administration: could not read {} ({error}), so administrative requests stay disabled",
                    path.display()
                )],
                path,
            };
        }
    };
    let parsed: UserConfig = match toml::from_str(&text) {
        Ok(parsed) => parsed,
        Err(error) => {
            return LoadedAdmin {
                settings: AdminSettings::default(),
                warnings: vec![format!(
                    "administration: {} could not be parsed ({error}), so administrative requests \n \
					 stay disabled; the rest of the file is read separately",
                    path.display()
                )],
                path,
            };
        }
    };
    let settings = parsed.administration.unwrap_or_default();
    let mut warnings = Vec::new();
    if permissions::AdminMode::parse(&settings.mode).is_none() {
        warnings.push(format!(
            "administration: unknown mode '{}'; the supported modes are 'manual' and \
			 'os-managed'",
            settings.mode
        ));
    }
    // `os-managed` runs a fixed command, so a manager this build cannot drive is
    // a request that would fail at the moment it matters. Reported at startup
    // rather than then, because the user can still fix the file.
    let manager = settings.package_manager.trim();
    if !manager.is_empty()
        && !manager.eq_ignore_ascii_case("auto")
        && tools::PackageManager::parse(manager).is_none()
    {
        warnings.push(format!(
            "administration: package_manager '{manager}' is not one this build knows (auto, {}); \
			 os-managed requests will be refused until it is fixed",
            tools::PackageManager::ALL
                .iter()
                .map(|manager| manager.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let unknown = settings.unknown_operations();
    if !unknown.is_empty() {
        warnings.push(format!(
            "administration: these allowed_operations are not operations this build knows: {}",
            unknown.join(", ")
        ));
    }
    // `privileged` mode with no programs is enabled but inert: every request is
    // refused. Said at startup so it is not discovered by a model reporting that
    // administration "does not work".
    if settings.mode() == permissions::AdminMode::Privileged && settings.programs().is_empty() {
        warnings.push(
            "administration: mode is 'privileged' but privileged_programs is empty, so no \
			 privileged command may be requested; list the programs the model may ask for"
                .to_string(),
        );
    }
    let unknown_programs = settings.unknown_programs();
    if !unknown_programs.is_empty() {
        warnings.push(format!(
            "administration: these privileged_programs are not bare program names and are \
			 ignored (a path or an option can never be run): {}",
            unknown_programs.join(", ")
        ));
    }
    LoadedAdmin {
        settings,
        warnings,
        path,
    }
}

/// What `/admin` should print.
pub enum Report {
    /// The settings, and the newest requests.
    Status,
    /// More of the newest requests.
    History,
}

/// Renders the `/admin` report as lines.
///
/// `session` scopes the history to the presented conversation when present; the
/// settings are always the whole process's, because that is what the turn reads.
pub fn report(
    store: &Store,
    settings: &AdminSettings,
    path: &Path,
    session: Option<&str>,
    report: &Report,
) -> Result<Vec<String>> {
    let limit = match report {
        Report::Status => ADMIN_HISTORY_LIMIT,
        Report::History => ADMIN_HISTORY_LONG,
    };
    let rows = match session {
        Some(session) => store.admin_history_for(session, limit)?,
        None => store.admin_history(limit)?,
    };
    let mut lines = vec![String::from("Administration")];
    lines.push(rule("Administration"));
    lines.push(format!(
        "Enabled             {}",
        if settings.enabled { "yes" } else { "no" }
    ));
    lines.push(format!(
        "Mode                {} ({})",
        settings.mode().as_str(),
        settings.mode().describe()
    ));
    if settings.mode() == permissions::AdminMode::OsManaged {
        lines.push("Privileged runs     sudo -n; the host's sudoers policy decides".to_string());
    }
    if settings.mode() == permissions::AdminMode::Privileged {
        lines
            .push("Privileged runs     sudo -n, one approved command line per request".to_string());
        let programs = settings.programs();
        lines.push(format!(
            "Programs            {}",
            if programs.is_empty() {
                "none, so every privileged request is refused".to_string()
            } else {
                programs.join(", ")
            }
        ));
    }
    lines.push(format!("Request timeout     {}s", settings.timeout_secs()));
    lines.push(format!(
        "Operations          {}",
        settings
            .operations()
            .iter()
            .map(|operation| operation.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    ));
    lines.push("Persistent grants   never".to_string());
    lines.push("Subagents           disabled".to_string());
    lines.push("Scheduled tasks     disabled".to_string());
    lines.push(format!("Config              {}", path.display()));
    lines.push(String::new());
    lines.push(format!(
        "Recent requests{}",
        if session.is_some() {
            " (this session)"
        } else {
            " (whole database)"
        }
    ));
    lines.push(rule("Recent requests"));
    if rows.is_empty() {
        lines.push("No administrative request has been recorded.".to_string());
    } else {
        for row in rows {
            lines.push(history_line(&row));
        }
    }
    lines.push(String::new());
    lines.push(
        "An approval covers one request only. It grants no privilege: the agent never receives \
		 administrative authority."
            .to_string(),
    );
    Ok(lines)
}

/// One history row: `14:32  install_package  libssl-dev  user_reported_completed`.
fn history_line(row: &AdminRecord) -> String {
    format!(
        "{}  {}  {}  {}",
        clock(&row.created_at),
        row.operation,
        row.target,
        row.outcome
    )
}

/// The `HH:MM` of an RFC 3339 timestamp, or the whole string if it is not one.
fn clock(timestamp: &str) -> String {
    let bytes = timestamp.as_bytes();
    if bytes.len() >= 16 && bytes.get(10) == Some(&b'T') {
        timestamp[11..16].to_string()
    } else {
        timestamp.to_string()
    }
}

fn rule(title: &str) -> String {
    "─".repeat(title.chars().count().max(20))
}
