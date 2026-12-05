//! MCP server configuration: loading `<cwd>/.agents/mcp.json` and
//! `~/.agents/mcp.json`, merging with project-overrides-global, and never
//! doing a partial load of a broken file.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

/// What `load` returns: the merged server map plus one warning per unreadable
/// file (never per-server, never partial).
#[derive(Debug, Clone, Default)]
pub struct LoadedServers {
	pub servers: BTreeMap<String, McpServerConfig>,
	pub warnings: Vec<String>,
}

/// The top-level shape of an `mcp.json` file: a `servers` map keyed by name.
#[derive(Debug, Clone, Deserialize)]
pub struct McpFile {
	pub servers: BTreeMap<String, McpServerConfig>,
}

/// One configured server: the command to spawn and its arguments.
#[derive(Debug, Clone, Deserialize)]
pub struct McpServerConfig {
	/// The map key this server was declared under. Filled in by [`load`], never
	/// read from the file, so it must not be required during deserialization.
	#[serde(default)]
	pub name: String,
	#[serde(default)]
	pub command: String,
	#[serde(default)]
	pub args: Vec<String>,
	#[serde(default)]
	pub env: BTreeMap<String, String>,
}

/// Read both config files (project then global), merge them with the project
/// entry overwriting a same-named global one, and return the result.
///
/// Hard rules:
/// * A missing file contributes nothing and no warning.
/// * An empty file, unparseable JSON, a wrong-shaped root, or a server missing
///   `command` makes that *file* contribute zero servers and exactly one
///   warning naming the path and the error — never a partial load of that
///   file.
/// * An empty `command` (after trim) is rejected like a missing one.
pub fn load(project_dir: &Path, home: Option<&Path>) -> LoadedServers {
	let mut servers = BTreeMap::new();
	let mut warnings = Vec::new();

	if let Some(home) = home.and_then(|h| h.to_str()) {
		let home_path = Path::new(home).join(".agents").join("mcp.json");
		let loaded = load_one(&home_path);
		match loaded {
			Ok(file_servers) => {
				servers.extend(file_servers);
			}
			Err(error) => {
				warnings.push(format!("mcp config {}: {error}", home_path.display()));
			}
		}
	}

	let project_path = project_dir.join(".agents").join("mcp.json");
	let loaded = load_one(&project_path);
	match loaded {
		Ok(file_servers) => {
			// Project overwrites same-named global entries.
			servers.extend(file_servers);
		}
		Err(error) => {
			warnings.push(format!("mcp config {}: {error}", project_path.display()));
		}
	}

	LoadedServers { servers, warnings }
}

/// Load one file. `Err` means the whole file is dropped: empty, unparseable,
/// wrong shape, or any server without a usable `command`.
fn load_one(path: &Path) -> Result<BTreeMap<String, McpServerConfig>, String> {
	let data = match std::fs::read_to_string(path) {
		Ok(data) => data,
		// A missing file contributes nothing and no warning.
		Err(_) => return Ok(BTreeMap::new()),
	};

	let trimmed = data.trim();
	if trimmed.is_empty() {
		return Err("file is empty".to_string());
	}

	let file: McpFile = match serde_json::from_str(trimmed) {
		Ok(file) => file,
		Err(error) => return Err(format!("unparseable JSON: {error}")),
	};

	let mut out = BTreeMap::new();
	for (name, mut config) in file.servers {
		config.name = name.clone();
		if config.command.trim().is_empty() {
			return Err(format!("server '{name}' has no 'command'"));
		}
		out.insert(name, config);
	}

	Ok(out)
}
