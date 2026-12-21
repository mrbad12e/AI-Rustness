//! MCP client tests: config loading, alias derivation, the JSON-RPC transport's
//! pagination and timeout behaviour, and the sub-agent exclusion.
//!
//! No `npx`, no network and no child process: the transport is driven over
//! `tokio::io::duplex` with a scripted fake server, so `cargo test` stays
//! offline and hermetic.

use super::*;
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

// ---------------------------------------------------------------- config ----

fn tool(name: &str) -> convert::McpTool {
    convert::McpTool {
        name: name.to_string(),
        description: Some(format!("does {name}")),
        input_schema: None,
    }
}

/// Drive a peer against a scripted server and return the responses it produced.
///
/// Every scripted entry answers one request, with the request's `id` copied back
/// in, so the fixture reads like a transcript of the exchange.
async fn with_fake_server<F, Fut, T>(script: Vec<serde_json::Value>, body: F) -> T
where
    F: FnOnce(JsonRpcPeer) -> Fut,
    Fut: std::future::Future<Output = T>,
{
    let (client_side, server_side) = tokio::io::duplex(64 * 1024);
    let (peer, _read_task) = JsonRpcPeer::split(client_side);
    let server = tokio::spawn(async move {
        let (read_half, mut write_half) = tokio::io::split(server_side);
        let mut reader = BufReader::new(read_half).lines();
        let mut script = script.into_iter();
        while let Ok(Some(line)) = reader.next_line().await {
            if line.trim().is_empty() {
                continue;
            }
            let request: serde_json::Value = match serde_json::from_str(&line) {
                Ok(value) => value,
                Err(_) => continue,
            };
            if request.get("id").is_none() {
                continue; // a notification
            }
            let mut response = match script.next() {
                Some(response) => response,
                None => break,
            };
            response["id"] = request["id"].clone();
            let mut line = serde_json::to_string(&response).unwrap();
            line.push('\n');
            if write_half.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            write_half.flush().await.unwrap();
        }
    });
    let out = body(peer).await;
    server.abort();
    out
}

/// The fixture server used by the `#[ignore]`d spawn tests: a scripted stdio
/// server speaking the protocol the client implements.
///
/// Shared from here rather than defined per file so the hermetic suite and the
/// end-to-end suite drive the same server definition.
#[allow(dead_code)]
pub(crate) fn e2e_server_config() -> McpServerConfig {
    let script =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("test/fixtures/fake_mcp_server.py");
    McpServerConfig {
        name: "fake".to_string(),
        command: "python3".to_string(),
        args: vec![script.to_string_lossy().to_string()],
        env: Default::default(),
        permissions: Vec::new(),
        origin: Origin::Global,
        source: std::path::PathBuf::from("<test>"),
    }
}

/// A temporary directory holding a `.agents/` subdirectory, removed on drop.
struct TempDir {
    path: std::path::PathBuf,
}

impl std::ops::Deref for TempDir {
    type Target = std::path::Path;
    fn deref(&self) -> &Self::Target {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn temp_dir(tag: &str) -> TempDir {
    let unique = format!(
        "mcp-test-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let path = std::env::temp_dir().join(unique);
    std::fs::create_dir_all(path.join(".agents").join("mcp")).unwrap();
    TempDir { path }
}

// Silence an unused-import warning for DuplexStream when only the peer API is
// used in some configurations.
#[allow(dead_code)]
fn _duplex_type(_: DuplexStream) {}
mod activation;
mod manifests;
mod results;
mod transport;
