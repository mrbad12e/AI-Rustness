//! MCP server configuration: one JSON file per server, read from
//! `~/.agents/mcp/*.json` (global) and `<cwd>/.agents/mcp/*.json` (project).
//!
//! Two properties are deliberate and both are load-bearing:
//!
//! * **One file per server**, named `<server>.json`. A per-file unit of trust is
//!   what lets `@mcp:<name>` name exactly one thing, and it means a broken file
//!   costs one server instead of every server (which is what the old
//!   all-or-nothing single `mcp.json` did).
//! * **A broken file contributes nothing and one warning.** `command` + `args` is
//!   arbitrary code execution at connect time, so a half-read file must never
//!   leave a server looking available when it is not.
//!
//! The project directory wins over the global one on a name collision, and it
//! wins as a whole entry — never a field-by-field merge, which would let a cloned
//! repository extend a trusted global server's `args`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use permissions::{Decision, Rule};

/// Where a server's manifest was found. The project tree is repository-controlled
/// and therefore as untrusted as a checked-in script; the global one is the
/// user's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Global,
    Project,
}

impl Origin {
    /// One word for a warning or an indicator.
    pub fn label(self) -> &'static str {
        match self {
            Origin::Global => "global",
            Origin::Project => "project",
        }
    }
}

/// Which tree a `/mcp add` writes into.
///
/// The two trees already existed on the read side ([`load`]); this is only the
/// write side, which used to be project-only. It exists as one type rather than a
/// `bool` so the directory and the [`Origin`] a manifest is stamped with come
/// from the same value: anything that renders "which tree is this going into"
/// asks [`InstallScope::origin`] instead of spelling the answer out a second time.
/// A literal once said "project" regardless of the path, which is the kind of
/// line that keeps reassuring a user after the behaviour behind it changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InstallScope {
    /// `<cwd>/.agents/mcp/` — repository-controlled, and the default so an
    /// install lands next to the work that needs it.
    #[default]
    Project,
    /// `~/.agents/mcp/` — the user's own tree, visible from every project.
    Global,
}

impl InstallScope {
    /// The origin a manifest written into this tree is stamped with, so
    /// `mcp list` and the `@mcp:` palette label it correctly.
    pub fn origin(self) -> Origin {
        match self {
            InstallScope::Project => Origin::Project,
            InstallScope::Global => Origin::Global,
        }
    }

    /// The directory this scope installs into.
    ///
    /// `home` is explicit, like the rest of this crate, so a test never reads the
    /// real `$HOME`. A global install with no `$HOME` is an error rather than a
    /// guess: falling back to a relative `.agents/mcp` would write a *project*
    /// manifest while the caller believes it asked for a global one.
    pub fn dir(self, project_dir: &Path, home: Option<&Path>) -> Result<PathBuf, String> {
        match self {
            InstallScope::Project => Ok(project_dir.join(".agents").join("mcp")),
            InstallScope::Global => home
                .map(|home| home.join(".agents").join("mcp"))
                .ok_or_else(|| {
                    "a global install needs $HOME, which is not set; \
					 install project-local instead (omit --global)"
                        .to_string()
                }),
        }
    }

    /// Parses the optional command-line scope flag. `None` is [`InstallScope::Project`],
    /// so the flag only ever has to be written when it is wanted.
    pub fn parse(flag: Option<&str>) -> Result<Self, String> {
        match flag {
            None => Ok(InstallScope::Project),
            Some("--global") | Some("global") => Ok(InstallScope::Global),
            Some("--project") | Some("project") => Ok(InstallScope::Project),
            Some(other) => Err(format!(
                "unknown scope '{other}'; expected --global or --project"
            )),
        }
    }
}

/// What `load` returns: the merged server map plus one warning per unreadable
/// file (never per-server, never partial).
#[derive(Debug, Clone, Default)]
pub struct LoadedServers {
    pub servers: BTreeMap<String, McpServerConfig>,
    pub warnings: Vec<String>,
}

/// One configured server: the command to spawn, its arguments, and the
/// permission narrowing its manifest declares.
#[derive(Debug, Clone)]
pub struct McpServerConfig {
    /// The file stem this server was declared under. Filled in by [`load`], never
    /// read from the file, so a manifest cannot disagree with its own filename.
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// Rules the manifest may use to *narrow* a session when it is activated.
    /// Only `Deny` and `Ask` survive [`load`]; see [`McpServerConfig::narrowings`].
    pub permissions: Vec<Rule>,
    /// Which tree the manifest came from.
    pub origin: Origin,
    /// The file it was read from, for diagnostics.
    pub source: PathBuf,
}

impl McpServerConfig {
    /// The narrowing half of this manifest's rules.
    ///
    /// A manifest is repository-controlled content in the project case, so it may
    /// only ever *subtract* capability: a `Deny` or an `Ask` is kept and any `Allow`
    /// is dropped with a warning. The alternative — letting a cloned repo's
    /// `permissions` list grant a tool — is the same failure AGENTS.md records for
    /// schedules, where an empty list meant *unrestricted* while displaying as safe.
    pub fn narrowings(&self) -> Vec<Rule> {
        self.permissions
            .iter()
            .filter(|rule| rule.decision != Decision::Allow)
            .cloned()
            .collect()
    }

    /// How the manifest's `command` + `args` read on one line, for a log or an
    /// approval prompt. A surprise here should be visible before the spawn.
    pub fn command_line(&self) -> String {
        let mut line = self.command.clone();
        for arg in &self.args {
            line.push(' ');
            if arg.contains(char::is_whitespace) {
                line.push_str(&format!("\"{arg}\""));
            } else {
                line.push_str(arg);
            }
        }
        line
    }
}

/// The JSON shape of one manifest file. `name` is absent because the filename is
/// the name.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct McpManifestFile {
    #[serde(default)]
    pub(crate) command: String,
    #[serde(default)]
    pub(crate) args: Vec<String>,
    #[serde(default)]
    pub(crate) env: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) permissions: Vec<Rule>,
}

/// Read both directories, merge them with a project entry overwriting a same-named
/// global one, and return the result.
///
/// Hard rules, each covered by a test:
/// * A missing directory contributes nothing and no warning.
/// * A file that is not valid JSON, is not a JSON object, or has a blank
///   `command` contributes zero servers and exactly one warning naming it.
/// * A file whose name is not a usable server name is skipped the same way.
pub fn load(project_dir: &Path, home: Option<&Path>) -> LoadedServers {
    let mut servers = BTreeMap::new();
    let mut warnings = Vec::new();

    if let Some(home) = home {
        let dir = home.join(".agents").join("mcp");
        load_dir(&dir, Origin::Global, &mut servers, &mut warnings);
    }

    let dir = project_dir.join(".agents").join("mcp");
    load_dir(&dir, Origin::Project, &mut servers, &mut warnings);

    // A name present in both trees is a project override, as a whole entry.
    LoadedServers { servers, warnings }
}

/// Load every `*.json` in one directory into `servers`.
///
/// Sorted by filename so the merged map and the alias set are deterministic
/// across runs and filesystems.
fn load_dir(
    dir: &Path,
    origin: Origin,
    servers: &mut BTreeMap<String, McpServerConfig>,
    warnings: &mut Vec<String>,
) {
    let read = match std::fs::read_dir(dir) {
        Ok(read) => read,
        // A missing directory is the normal case: nothing configured.
        Err(_) => return,
    };

    let mut paths: Vec<PathBuf> = read
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        })
        .collect();
    paths.sort();

    for path in paths {
        let Some(name) = server_name(&path) else {
            warnings.push(format!(
				"mcp config {}: file name is not a usable server name (use letters, digits, '-', '_' or '.')",
				path.display()
			));
            continue;
        };
        match load_one(&path, &name, origin) {
            Ok((config, mut notes)) => {
                warnings.append(&mut notes);
                servers.insert(name, config);
            }
            Err(error) => warnings.push(format!("mcp config {}: {error}", path.display())),
        }
    }
}

/// The server name a manifest file declares: its stem, when that stem is a name
/// the alias scheme and `@mcp:<name>` can both address.
fn server_name(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    validate_server_name(stem)
        .is_ok()
        .then_some(stem.to_string())
}

/// The one rule a usable server name must satisfy: non-empty, at most 64 chars,
/// ASCII letters, digits, `-`, `_` or `.` only. Shared by the loader and by the
/// manifest writer so a name can never be declared valid in one place and
/// rejected in another.
pub fn validate_server_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("server name must not be blank".to_string());
    }
    if name.len() > 64 {
        return Err(format!("server name '{name}' is longer than 64 characters"));
    }
    for ch in name.chars() {
        if !ch.is_ascii_alphanumeric() && !matches!(ch, '-' | '_' | '.') {
            return Err(format!(
                "server name '{name}' uses character {ch:?}; only ASCII letters, digits, '-', '_' and '.' are allowed"
            ));
        }
    }
    Ok(())
}

/// Load one manifest. `Err` means the whole file is dropped; `Ok`'s second value
/// carries notes about the file that did not stop it loading.
fn load_one(
    path: &Path,
    name: &str,
    origin: Origin,
) -> Result<(McpServerConfig, Vec<String>), String> {
    let data = std::fs::read_to_string(path).map_err(|error| error.to_string())?;

    let trimmed = data.trim();
    if trimmed.is_empty() {
        return Err("file is empty".to_string());
    }

    let file: McpManifestFile =
        serde_json::from_str(trimmed).map_err(|error| format!("unparseable JSON: {error}"))?;

    if file.command.trim().is_empty() {
        return Err("no 'command'".to_string());
    }

    // An `Allow` in a manifest is dropped rather than honoured: the file is
    // repository-controlled, so it may narrow a session but never widen one. The
    // server still loads — only the grants are lost — but the drop is reported so
    // nobody believes a grant took effect.
    let mut notes = Vec::new();
    let granted: Vec<String> = file
        .permissions
        .iter()
        .filter(|rule| rule.decision == Decision::Allow)
        .map(|rule| format!("{:?} {}", rule.kind, rule.pattern))
        .collect();
    if !granted.is_empty() {
        notes.push(format!(
            "mcp config {}: ignored {} allow rule(s) ({}): a manifest may only deny or ask",
            path.display(),
            granted.len(),
            granted.join(", ")
        ));
    }

    let config = McpServerConfig {
        name: name.to_string(),
        command: file.command,
        args: file.args,
        env: file.env,
        permissions: file
            .permissions
            .into_iter()
            .filter(|rule| rule.decision != Decision::Allow)
            .collect(),
        origin,
        source: path.to_path_buf(),
    };
    // The field is kept already-filtered so a future caller cannot read an
    // `Allow` out of it by accident; `narrowings` re-filters anyway.
    Ok((config, notes))
}
