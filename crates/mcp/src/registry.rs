//! The McpHub: process-wide MCP client. Holds the server configs, a registry of
//! alias -> (server, real name, ToolSpec) routes, a `connected` map guarded so
//! concurrent calls to two tools of the same server serialize on a per-server
//! connect future, and a cached `tools()` list rebuilt only by `refresh()`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use serde_json::Value;
use tokio::sync::Mutex;

use super::{
	config::McpServerConfig, convert, McpServer,
};
use tools::ToolSpec;

/// One alias route: the server it belongs to, the server's REAL tool name (what
/// crosses the wire), and the `ToolSpec` offered to the model.
#[derive(Clone)]
pub struct Route {
	pub server: String,
	pub real_name: String,
	pub spec: ToolSpec,
}

/// One server's live connection state.
pub struct ConnectedServer {
	pub server: McpServer,
}

impl ConnectedServer {
	pub fn new(server: McpServer) -> Self {
		Self { server }
	}
}

pub struct McpHub {
	config: Vec<McpServerConfig>,
	warnings: RwLock<Vec<String>>,
	/// Guarded so concurrent calls to two tools of the same server serialize on
	/// a per-server connect future. A failed connect is not cached, so the next
	/// call retries.
	connected: Mutex<HashMap<String, Arc<Mutex<ConnectedServer>>>>,
	specs: RwLock<Vec<ToolSpec>>,
	routes: RwLock<HashMap<String, Route>>,
	discovered: RwLock<HashMap<String, Vec<String>>>,
	/// One background discovery at a time. Set before spawning and cleared when
	/// the task finishes, so a failed first pass is retried on a later turn
	/// instead of leaving MCP permanently empty.
	discovering: AtomicBool,
}

impl McpHub {
	pub fn from_configs(configs: Vec<McpServerConfig>, warnings: Vec<String>) -> Self {
		Self {
			config: configs.clone(),
			warnings: RwLock::new(warnings),
			connected: Mutex::new(HashMap::new()),
			specs: RwLock::new(Vec::new()),
			routes: RwLock::new(HashMap::new()),
			discovered: RwLock::new(
				configs
					.iter()
					.map(|c| (c.name.clone(), Vec::new()))
					.collect(),
			),
			discovering: AtomicBool::new(false),
		}
	}

	pub fn warnings(&self) -> Vec<String> {
		self.warnings.read().unwrap().clone()
	}

	/// Connect to `server` exactly once per process; concurrent calls serialize.
	/// A failed connect is not cached, so the next call retries.
	pub async fn connect_if_needed(&self, server: &str) -> Result<(), String> {
		let config = self
			.config
			.iter()
			.find(|c| c.name == server)
			.ok_or_else(|| format!("mcp: no such server {server}"))?;

		{
			let connected = self.connected.lock().await;
			if connected.contains_key(server) {
				return Ok(());
			}
		}

		let server_conn = McpServer::connect(config).await.map_err(|e| {
			format!("mcp: connecting to {server} failed: {e}")
		})?;

		let mut connected = self.connected.lock().await;
		if connected.contains_key(server) {
			return Ok(());
		}
		connected.insert(
			server.to_string(),
			Arc::new(Mutex::new(ConnectedServer::new(server_conn))),
		);
		Ok(())
	}

	/// List tools for every configured server (connecting as needed), rebuild
	/// the registry, and return all specs. Called only at a turn boundary.
	///
	/// A server that fails is reported and skipped; the other servers still
	/// contribute, and its previous routes are kept. Aborting the whole pass on
	/// the first failure would make one bad entry hide every good server — the
	/// opposite of the "broken server cannot delay every session" decision.
	pub async fn refresh(&self) -> Result<(), String> {
		let mut all_specs: Vec<ToolSpec> = self.specs.read().unwrap().clone();
		let mut all_routes: HashMap<String, Route> = self.routes.read().unwrap().clone();
		let mut discovered: HashMap<String, Vec<String>> =
			self.discovered.read().unwrap().clone();
		let mut new_warnings = Vec::new();
		let mut errors = Vec::new();

		for config in &self.config {
			let name = &config.name;
			let mcp_tools = match self.discover_server(name).await {
				Ok(tools) => tools,
				Err(error) => {
					errors.push(error);
					continue;
				}
			};

			// Replace this server's previous routes/specs with the fresh set.
			all_routes.retain(|_, route| route.server != *name);
			let stale: std::collections::HashSet<String> = discovered
				.get(name)
				.cloned()
				.unwrap_or_default()
				.into_iter()
				.collect();
			all_specs.retain(|spec| !stale.contains(spec.name.as_ref()));

			let mut server_tools = Vec::new();
			for tool in &mcp_tools {
				let spec = convert::tool_spec(name, tool);
				let alias = spec.name.to_string();
				let real_name = tool.name.clone();
				let route = Route {
					server: name.clone(),
					real_name: real_name.clone(),
					spec: spec.clone(),
				};
				all_specs.push(spec);
				server_tools.push(alias.clone());
				if all_routes.contains_key(&alias) {
					new_warnings.push(format!(
						"mcp: alias collision on '{alias}'; {name}::{real_name} overwrites previous"
					));
				}
				all_routes.insert(alias, route);
			}
			discovered.insert(name.clone(), server_tools);
		}

		{
			let mut warnings = self.warnings.write().unwrap();
			warnings.extend(new_warnings);
		}
		*self.specs.write().unwrap() = all_specs;
		*self.routes.write().unwrap() = all_routes;
		*self.discovered.write().unwrap() = discovered;
		if errors.is_empty() {
			Ok(())
		} else {
			Err(errors.join("; "))
		}
	}

	/// Connect and list one server's tools.
	async fn discover_server(&self, name: &str) -> Result<Vec<convert::McpTool>, String> {
		self.connect_if_needed(name).await?;
		let server = {
			let connected = self.connected.lock().await;
			let server = connected.get(name).unwrap();
			server.clone()
		};
		let mut server = server.lock().await;
		server
			.server
			.tools_list()
			.await
			.map_err(|e| format!("mcp: tools/list for {name} failed: {e}"))
	}

	/// Start one background discovery pass if none has succeeded or is running.
	///
	/// The turn loop calls this at a turn boundary: discovery must not block a
	/// turn (a broken server takes up to `MCP_CONNECT_TIMEOUT` to fail), so the
	/// first turn offers only the built-ins and the servers' tools appear from
	/// the next turn on. A failed pass clears the flag, so a later turn retries
	/// instead of leaving MCP permanently empty.
	pub fn ensure_discovered(&'static self) {
		if !self.specs.read().unwrap().is_empty() {
			return;
		}
		if self.discovering.swap(true, Ordering::AcqRel) {
			return;
		}
		tokio::spawn(async move {
			if let Err(error) = self.refresh().await {
				self.warnings.write().unwrap().push(error);
			}
			self.discovering.store(false, Ordering::Release);
		});
	}

	/// Take the warnings accumulated since the last call, so a turn can report a
	/// discovery failure once instead of staying silent about it.
	pub fn take_warnings(&self) -> Vec<String> {
		std::mem::take(&mut *self.warnings.write().unwrap())
	}

	/// Clone of the cached specs — cheap, no await, safe to call at a turn
	/// boundary. Empty when no hub is installed.
	pub fn tools(&self) -> Vec<ToolSpec> {
		self.specs.read().unwrap().clone()
	}

	/// Look an alias up in the registry and dispatch with the REAL tool name.
	/// If the server is not connected, connect FIRST; distinguish that failure
	/// with the `mcp: connecting to <server> failed:` prefix vs a call failure
	/// `mcp <server>: <code> <message>`.
	pub async fn call(&self, alias: &str, args: &Value) -> Result<String, String> {
		let route = {
			let routes = self.routes.read().unwrap();
			routes.get(alias).cloned()
		};
		let route = match route {
			Some(r) => r,
			None => return Err(format!("mcp: unknown tool {alias}")),
		};

		// Connect first if needed. Distinguish connection failures with the
		// `mcp: connecting to <server> failed:` prefix.
		self.connect_if_needed(&route.server).await.map_err(|e| {
			format!("mcp: connecting to {} failed: {e}", route.server)
		})?;

		let server = {
			let connected = self.connected.lock().await;
			let server = connected.get(&route.server).unwrap();
			server.clone()
		};
		let mut server = server.lock().await;

		let result = server
			.server
			.call_tool(&route.real_name, args)
			.await
			.map_err(|e| format!("mcp {}: {e}", route.server))?;

		let call_result: convert::CallToolResult =
			serde_json::from_value(result).map_err(|e| format!("mcp {}: bad result: {e}", route.server))?;
		convert::call_result_text(&call_result)
			.map_err(|e| format!("mcp {}: {e}", route.server))
	}
}
