//! MCP client: connects to external stdio MCP servers and exposes their tools.
//!
//! The client is hand-rolled over tokio (newline-delimited JSON-RPC) because
//! `rmcp` is unavailable offline. See `.agents/knowledge/mcp-spec-reference.md`
//! for the wire protocol.
//!
//! Servers are declared one file per server under `~/.agents/mcp/` and
//! `<cwd>/.agents/mcp/`, and a session reaches them by naming one in a prompt:
//! `@mcp:<name>` activates that server's tools for the rest of the session.

use std::sync::OnceLock;
use std::time::Duration;

mod activate;
mod config;
mod convert;
mod manifest;
mod registry;
mod registry_api;
mod server;

pub use activate::{
    Activation, already_active, is_useful, summary as activation_summary, tool_narrowings,
};
pub use config::{
    InstallScope, LoadedServers, McpServerConfig, Origin, load, validate_server_name,
};
pub use convert::{alias, call_result_text, split_alias, tool_spec};
pub use manifest::{remove_manifest, validate_env_value, write_manifest, write_manifest_rules};
pub use registry::{McpHub, Route};
pub use registry_api::{
    Class, EnvVar, Package, RegistryServer, Remote, classify, local_name, parse_detail, parse_list,
};
pub use server::{JsonRpcPeer, McpServer};

/// The wire types the scripted test server manipulates directly.
#[cfg(test)]
pub use convert::{CallToolResult, ContentBlock, McpTool, McpToolsList};

/// Whether a tool name is an MCP alias rather than a built-in.
///
/// Built-in tools are all bare `snake_case`, so the `mcp__` prefix collides with
/// nothing. This is the single place the turn loop's routing decision and the
/// tests agree on.
pub fn is_mcp_tool(name: &str) -> bool {
    name.starts_with("mcp__")
}

/// Per-call budget for `tools/call` (below sandbox COMMAND_TIMEOUT=300s because
/// an MCP call is interactive and non-interruptible — `CancelToken` is only
/// checked at tool boundaries, so this timeout is the only bound on a hung
/// stdio server).
pub const MCP_CALL_TIMEOUT: Duration = Duration::from_secs(120);

/// Connect budget covering spawn + initialize + first `tools/list`, so a bad
/// `command` fails fast at turn start rather than burning the whole call budget.
pub const MCP_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// Process-wide MCP hub. `install` installs once (first call wins); `hub`
/// returns it. `tools()`/`call()` return empty/Err when no hub is installed so
/// the harness works without one.
static HUB: OnceLock<McpHub> = OnceLock::new();

/// Install the process-wide hub from loaded configs. Only the first call has
/// an effect (mirrors `tools::set_knowledge_db`). Returns true if installed.
pub fn install(hub: McpHub) -> bool {
    HUB.set(hub).is_ok()
}

/// Return the installed hub, if any.
pub fn hub() -> Option<&'static McpHub> {
    HUB.get()
}

#[cfg(test)]
#[path = "../test/mcp/mod.rs"]
mod tests;

/// The end-to-end check that spawns a real child process. Kept separate so it
/// can be `#[ignore]`d without hiding the hermetic suite.
#[cfg(test)]
#[path = "../test/e2e.rs"]
mod e2e_tests;

/// Pure registry parsing + classification: offline fixtures only.
#[cfg(test)]
#[path = "../test/registry_api.rs"]
mod registry_api_tests;
