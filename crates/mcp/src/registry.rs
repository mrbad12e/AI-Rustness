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
    McpServer,
    config::{McpServerConfig, Origin},
    convert,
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

        let server_conn = McpServer::connect(config)
            .await
            .map_err(|e| format!("mcp: connecting to {server} failed: {e}"))?;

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
        let mut discovered: HashMap<String, Vec<String>> = self.discovered.read().unwrap().clone();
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
    ///
    /// An alias that is not in the registry yet is **discovered on demand** rather
    /// than refused. The routes table is filled by the background pass, which a
    /// turn deliberately does not wait for, so a model that calls an `mcp__` tool
    /// on its very first turn (every fast, local model does) used to get
    /// `mcp: unknown tool` for a tool the harness had just granted. The grant on
    /// the session row is the user's decision that this alias exists, so the alias
    /// is enough to resolve it: `mcp__<server>__…` names the server, and one
    /// `refresh` pass registers every alias it lists.
    ///
    /// A server that is not configured at all still fails, and fails *before* any
    /// spawn: the alias's server prefix is checked against the config list first.
    pub async fn call(&self, alias: &str, args: &Value) -> Result<String, String> {
        let mut route = {
            let routes = self.routes.read().unwrap();
            routes.get(alias).cloned()
        };

        if route.is_none() {
            let server = alias
                .strip_prefix("mcp__")
                .and_then(|rest| rest.split("__").next())
                .ok_or_else(|| format!("mcp: unknown tool {alias}"))?
                .to_string();
            // Accept the sanitized spelling the alias carries, which is not
            // necessarily the manifest's own name (`ki-cad` -> `ki_cad`).
            let known = self
                .server_names()
                .into_iter()
                .find(|name| convert::sanitized(name) == server)
                .ok_or_else(|| format!("mcp: unknown tool {alias}"))?;
            self.refresh()
                .await
                .map_err(|error| format!("mcp: discovering {known} failed: {error}"))?;
            route = {
                let routes = self.routes.read().unwrap();
                routes.get(alias).cloned()
            };
        }

        let route = match route {
            Some(route) => route,
            None => {
                return Err(format!(
                    "mcp: unknown tool {alias} (the server did not list a tool with that name)"
                ));
            }
        };

        // Connect first if needed. Distinguish connection failures with the
        // `mcp: connecting to <server> failed:` prefix.
        self.connect_if_needed(&route.server)
            .await
            .map_err(|e| format!("mcp: connecting to {} failed: {e}", route.server))?;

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

        let call_result: convert::CallToolResult = serde_json::from_value(result)
            .map_err(|e| format!("mcp {}: bad result: {e}", route.server))?;
        convert::call_result_text(&call_result).map_err(|e| format!("mcp {}: {e}", route.server))
    }

    /// The manifest for one server, if it is configured.
    pub fn server_config(&self, server: &str) -> Option<&McpServerConfig> {
        self.config.iter().find(|config| config.name == server)
    }

    /// Every configured server name, sorted, for a palette or a `/mcp` listing.
    pub fn server_names(&self) -> Vec<String> {
        self.config
            .iter()
            .map(|config| config.name.clone())
            .collect()
    }

    /// The rules a mention of `server` should add to a session: one allow per tool
    /// it lists, plus the manifest's narrowings.
    ///
    /// Eager on purpose — this is the one place connection is *not* deferred. A
    /// mention says "use this server now", so waiting a turn for the lazy
    /// discovery pass would mean the model is told to use tools it was never
    /// offered. A failure comes back with the `connecting to <server> failed`
    /// prefix so the caller can tell it apart from a tool that ran and failed.
    pub async fn activate(
        &self,
        server: &str,
    ) -> Result<(super::activate::Activation, Origin), String> {
        let config = self
            .server_config(server)
            .ok_or_else(|| format!("mcp: no such server '{server}'"))?;
        let origin = config.origin;
        let narrowings = super::activate::tool_narrowings(&config.narrowings());

        let tools = self
            .discover_server(server)
            .await
            .map_err(|error| format!("mcp: connecting to {server} failed: {error}"))?;

        // Register the fresh specs so the very next turn offers them, without
        // waiting for the background pass. Replacing this server's entries first
        // keeps a re-activation from duplicating aliases.
        self.install_routes(server, &tools);

        let activation = super::activate::session_rules(server, &tools, &narrowings);
        Ok((activation, origin))
    }

    /// Replace one server's routes and specs with a freshly listed set.
    fn install_routes(&self, name: &str, tools: &[convert::McpTool]) {
        let previous: Vec<String> = self
            .discovered
            .read()
            .unwrap()
            .get(name)
            .cloned()
            .unwrap_or_default();

        let mut specs = self.specs.write().unwrap();
        let mut routes = self.routes.write().unwrap();
        let mut discovered = self.discovered.write().unwrap();

        specs.retain(|spec| !previous.iter().any(|alias| spec.name == alias.as_str()));
        let mut aliases = Vec::with_capacity(tools.len());
        for tool in tools {
            let spec = convert::tool_spec(name, tool);
            let alias = spec.name.to_string();
            routes.insert(
                alias.clone(),
                Route {
                    server: name.to_string(),
                    real_name: tool.name.clone(),
                    spec: spec.clone(),
                },
            );
            specs.push(spec);
            aliases.push(alias);
        }
        discovered.insert(name.to_string(), aliases);
    }
}
