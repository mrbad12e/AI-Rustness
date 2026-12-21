//! Tests for `src/mcp_cmd.rs`: the classification refusals, the manifest
//! listing/removal wrappers, and the `/mcp add` install path driven end to end
//! against a scripted stdio server.
//!
//! Hermetic. No network: nothing here calls the registry, and the health check
//! talks to a `python3` script written into a temp dir. The `HOME`-dependent
//! entry points take their trees as parameters (`mcp_list_in`/`mcp_remove_in`)
//! so no test can touch the real `~/.agents`.

use mcp::{Class, EnvVar, InstallScope, Package, RegistryServer, Remote};
use std::path::{Path, PathBuf};

use crate::mcp_cmd::{AddFlow, AddStep, mcp_add_with_server, mcp_list_in, mcp_remove_in};

// ------------------------------------------------------------- fixtures ----

fn server(packages: Vec<Package>, remotes: Vec<Remote>) -> RegistryServer {
    RegistryServer {
        name: "io.github.User/mcp-filesystem".to_string(),
        title: "Filesystem".to_string(),
        description: "a test server".to_string(),
        version: "1.0.0".to_string(),
        website_url: Some("https://example.com".to_string()),
        repository_url: None,
        packages,
        remotes,
    }
}

fn stdio_package(command_env: Vec<EnvVar>) -> Package {
    Package {
        registry_type: "npm".to_string(),
        identifier: "@scope/server".to_string(),
        version: Some("1.2.3".to_string()),
        runtime_hint: None,
        transport_type: Some("stdio".to_string()),
        runtime_arguments: vec![],
        package_arguments: vec![],
        environment_variables: command_env,
    }
}

fn env_var(name: &str, required: bool, secret: bool, format: &str) -> EnvVar {
    EnvVar {
        name: name.to_string(),
        description: "test variable".to_string(),
        is_required: required,
        is_secret: secret,
        default: None,
        format: format.to_string(),
    }
}

/// A stdio MCP server that answers `initialize`, `notifications/initialized`
/// and `tools/list`, so the health check has something real to talk to.
const FAKE_SERVER: &str = r#"
import json, sys
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    if method == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":{
            "protocolVersion":"2025-11-25","capabilities":{"tools":{}},
            "serverInfo":{"name":"fake","version":"1"}}}), flush=True)
    elif method == "tools/list":
        print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":{"tools":[
            {"name":"one","description":"first","inputSchema":{"type":"object"}},
            {"name":"two","description":"second","inputSchema":{"type":"object"}}]}}), flush=True)
"#;

// -------------------------------------------------------------- refusal ----

fn run_add(mcp_dir: &Path, server: &RegistryServer) -> Result<String, String> {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let client = reqwest::Client::new();
    runtime.block_on(mcp_add_with_server(
        &client,
        mcp_dir,
        InstallScope::Project,
        server,
    ))
}

/// Drive the post-confirmation install path directly: the refusals and the
/// write/health-check/rollback logic, with no terminal in the way.
fn install(mcp_dir: &Path, server: &RegistryServer, local: &str) -> Result<String, String> {
    install_scoped(mcp_dir, InstallScope::Project, server, local)
}

fn install_scoped(
    mcp_dir: &Path,
    scope: InstallScope,
    server: &RegistryServer,
    local: &str,
) -> Result<String, String> {
    let (command, args, _) = crate::mcp_cmd::resolve_command_line(server);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(crate::mcp_cmd::install_confirmed(
        mcp_dir,
        scope,
        server,
        local,
        &command,
        &args,
        std::collections::BTreeMap::new(),
    ))
}

fn write_script(dir: &TempDir, body: &str) -> PathBuf {
    let path = dir.path.join("fake_server.py");
    std::fs::write(&path, body).unwrap();
    path
}

/// A temporary directory removed on drop. Bound to a named local in every test,
/// or the directory disappears before the test writes into it.
struct TempDir {
    path: PathBuf,
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // Never unwrap: this runs while a failing test unwinds.
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn temp_dir(tag: &str) -> TempDir {
    let unique = format!(
        "harness-mcpc-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let path = std::env::temp_dir().join(unique);
    std::fs::create_dir_all(&path).unwrap();
    TempDir { path }
}
mod add_flow;
mod confirmation;
mod install;
mod listing;
mod rewrite;
