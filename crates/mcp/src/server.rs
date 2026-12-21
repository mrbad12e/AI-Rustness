//! The MCP stdio transport: newline-delimited JSON-RPC over a child process's
//! stdin/stdout, abstracted over `AsyncRead + AsyncWrite` so tests can drive it
//! with `tokio::io::duplex` and a scripted fake server — no `npx`, no network.

use std::collections::HashMap;
use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, oneshot};
use tokio::time;

use super::{MCP_CALL_TIMEOUT, MCP_CONNECT_TIMEOUT};

/// Hard cap on `tools/list` pages, so a server that always returns a fresh
/// cursor cannot spin the client forever.
const MAX_TOOL_LIST_PAGES: usize = 50;

/// The only variables a spawned server inherits.
///
/// Enough to run a normal interpreter (a `PATH` that finds it, a `HOME` that is
/// *masked by the caller's sandbox if any*, locale, and terminal type), and
/// nothing that carries a credential: no `KAGGLE_API_TOKEN`, no `SSH_AUTH_SOCK`,
/// no `DISPLAY`. A server needing a variable declares it in its manifest's `env`.
const SERVER_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TERM",
    "LANG",
    "LANGUAGE",
    "TZ",
    "TMPDIR",
    // Windows needs these to find a program at all; harmless elsewhere.
    "SystemRoot",
    "PATHEXT",
];

/// Shared mutable state between the request path (writes + register pending ids)
/// and the read loop (parse lines, deliver responses by id).
#[doc(hidden)]
pub struct PeerState {
    next_id: Mutex<u64>,
    pending: Mutex<HashMap<u64, oneshot::Sender<Value>>>,
}

/// One JSON-RPC message per line: sends requests, matches responses by id, and
/// ignores notifications.
pub struct JsonRpcPeer {
    state: Arc<PeerState>,
    writer: Mutex<Box<dyn AsyncWrite + Unpin + Send>>,
}

impl JsonRpcPeer {
    /// Wrap a reader/writer pair as a JSON-RPC peer and start the read loop.
    /// Returns the peer and the read-loop task so the caller can keep both alive.
    pub fn new(
        reader: impl AsyncRead + Unpin + Send + 'static,
        writer: impl AsyncWrite + Unpin + Send + 'static,
    ) -> (Self, tokio::task::JoinHandle<()>) {
        let state = Arc::new(PeerState {
            next_id: Mutex::new(0),
            pending: Mutex::new(HashMap::new()),
        });
        let peer = Self {
            state: state.clone(),
            writer: Mutex::new(Box::new(writer)),
        };
        let read_task = tokio::spawn(run_read_loop(reader, state));
        (peer, read_task)
    }

    /// Wrap one duplex stream as both halves: what a test uses to talk to a
    /// scripted server over a single in-memory pipe.
    pub fn split(
        stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    ) -> (Self, tokio::task::JoinHandle<()>) {
        let (read_half, write_half) = tokio::io::split(stream);
        Self::new(read_half, write_half)
    }

    /// List every tool, following `nextCursor` until it is absent.
    ///
    /// Pagination is mandatory: a server may return a single page and expect the
    /// client to ask for the rest. The page count is capped so a server that
    /// always returns a fresh cursor cannot spin forever.
    pub async fn tools_list(
        &self,
        timeout: time::Duration,
    ) -> Result<Vec<super::convert::McpTool>, String> {
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        for _page in 0..MAX_TOOL_LIST_PAGES {
            let params = match &cursor {
                Some(cursor) => serde_json::json!({ "cursor": cursor }),
                None => serde_json::json!({}),
            };
            let result: Value = self.request("tools/list", params, timeout).await?;
            let page: super::convert::McpToolsList = serde_json::from_value(result)
                .map_err(|e| format!("mcp: bad tools/list response: {e}"))?;
            tools.extend(page.tools);
            cursor = page.next_cursor;
            if cursor.is_none() {
                return Ok(tools);
            }
        }
        Err(format!(
            "mcp: tools/list still returned a cursor after {MAX_TOOL_LIST_PAGES} pages"
        ))
    }

    /// Send a request and wait for the matching response under `timeout`.
    pub async fn request<T: DeserializeOwned>(
        &self,
        method: &str,
        params: Value,
        timeout: time::Duration,
    ) -> Result<T, String> {
        let id = {
            let mut next = self.state.next_id.lock().await;
            let id = *next;
            *next += 1;
            id
        };
        let (tx, rx) = oneshot::channel();
        self.state.pending.lock().await.insert(id, tx);

        let message = serde_json::json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        let mut line = serde_json::to_string(&message).unwrap();
        line.push('\n');
        let mut writer = self.writer.lock().await;
        use tokio::io::AsyncWriteExt;
        writer
            .write_all(line.as_bytes())
            .await
            .map_err(|e| format!("mcp: write failed: {e}"))?;
        writer
            .flush()
            .await
            .map_err(|e| format!("mcp: flush failed: {e}"))?;
        drop(writer);

        match time::timeout(timeout, rx).await {
            Ok(Ok(value)) => {
                // A JSON-RPC `error` is a protocol error, distinct from a tool
                // execution error (`result.isError`). Carry its code and message
                // so the turn can show `mcp <server>: <code> <message>`.
                if let Some(error) = value.get("error") {
                    if !error.is_null() {
                        let code = error.get("code").and_then(|c| c.as_i64()).unwrap_or(0);
                        let message = error
                            .get("message")
                            .and_then(|m| m.as_str())
                            .unwrap_or("unknown error");
                        return Err(format!("{code} {message}"));
                    }
                }
                let result = value.get("result").cloned().unwrap_or(Value::Null);
                serde_json::from_value(result).map_err(|e| format!("mcp: bad response: {e}"))
            }
            Ok(Err(_)) => Err(format!(
                "mcp: did not answer {method} within {}s",
                timeout.as_secs()
            )),
            Err(_) => {
                // The response never arrived. Drop the pending slot; otherwise a
                // hung server leaks one entry per timed-out call for the life of
                // the process.
                self.state.pending.lock().await.remove(&id);
                Err(format!(
                    "mcp: did not answer {method} within {}s",
                    timeout.as_secs()
                ))
            }
        }
    }

    /// Send a notification (no response expected).
    pub async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        let message = serde_json::json!({"jsonrpc":"2.0","method":method,"params":params});
        let mut line = serde_json::to_string(&message).unwrap();
        line.push('\n');
        let mut writer = self.writer.lock().await;
        use tokio::io::AsyncWriteExt;
        writer
            .write_all(line.as_bytes())
            .await
            .map_err(|e| format!("mcp: write failed: {e}"))?;
        writer
            .flush()
            .await
            .map_err(|e| format!("mcp: flush failed: {e}"))?;
        Ok(())
    }
}

/// Drive the read loop over `reader`: one JSON object per line, matched to a
/// pending request by `id`; notifications and unmatched ids are dropped.
pub async fn run_read_loop(reader: impl AsyncRead + Unpin + Send + 'static, state: Arc<PeerState>) {
    let mut reader = BufReader::new(Box::pin(reader));
    let mut line = String::new();
    while {
        line.clear();
        reader.read_line(&mut line).await.is_ok() && !line.is_empty()
    } {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let value: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let id = value.get("id").and_then(|v| v.as_u64());
        if let Some(id) = id {
            if let Some(tx) = state.pending.lock().await.remove(&id) {
                let _ = tx.send(value);
            }
        }
        // Notifications and unmatched ids are dropped.
    }
}

/// A connected MCP server: a tokio child process plus its JSON-RPC peer.
pub struct McpServer {
    peer: JsonRpcPeer,
    _child: Option<Child>,
    _read_task: tokio::task::JoinHandle<()>,
}

impl McpServer {
    /// Spawn `config.command`, run the initialize handshake, and return the
    /// server. Fails fast (connect timeout) on a bad command.
    pub async fn connect(config: &super::config::McpServerConfig) -> Result<Self, String> {
        let mut cmd = Command::new(&config.command);
        cmd.args(&config.args);
        // The environment is an **allowlist**, not an inherited copy.
        //
        // The harness process carries provider API keys and session sockets, and a
        // server is arbitrary third-party code that runs with our privileges: it is
        // spawned without `bwrap`, so `env_clear` is the only thing between a
        // malicious (or merely curious) server and `config.json`'s keys. This
        // mirrors `tools::sandbox::apply_sandbox_env`, which clears the environment
        // for the same reason. A manifest that genuinely needs more says so in its
        // own `env` map, which is applied after the clear — so a server can be given
        // what it needs and nothing else.
        cmd.env_clear();
        for name in SERVER_ENV {
            if let Ok(value) = std::env::var(name) {
                cmd.env(name, value);
            }
        }
        for (k, v) in &config.env {
            cmd.env(k, v);
        }
        let mut child = cmd
            // A server that is dropped — a failed handshake, a health check, a hub
            // entry going away — must not linger: the child is arbitrary
            // third-party code holding our privileges, and its read loop parks a
            // task for as long as the pipe stays open.
            .kill_on_drop(true)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| format!("mcp: failed to spawn {}: {e}", config.command))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| format!("mcp: no stdin for {}", config.command))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| format!("mcp: no stdout for {}", config.command))?;
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(async move {
                use tokio::io::AsyncBufReadExt;
                let mut reader = BufReader::new(stderr);
                let mut line = String::new();
                while reader.read_line(&mut line).await.is_ok() && !line.is_empty() {
                    line.clear();
                }
            });
        }

        let (peer, read_task) = JsonRpcPeer::new(stdout, stdin);

        let init = serde_json::json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "my-rust-harness", "version": env!("CARGO_PKG_VERSION")}
        });
        let result: Value = peer
            .request("initialize", init, MCP_CONNECT_TIMEOUT)
            .await?;
        let proto = result
            .get("protocolVersion")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if proto != "2025-11-25" {
            return Err(format!("mcp: unsupported protocol version {proto}"));
        }
        peer.notify("notifications/initialized", Value::Null)
            .await
            .map_err(|e| format!("mcp: {e}"))?;

        Ok(Self {
            peer,
            _child: Some(child),
            _read_task: read_task,
        })
    }

    /// List all tools, paginating with `params.cursor` until `nextCursor` is
    /// absent (pagination is mandatory; cap at 50 pages).
    pub async fn tools_list(&mut self) -> Result<Vec<super::convert::McpTool>, String> {
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        for _page in 0..50 {
            let mut params = serde_json::Map::new();
            if let Some(ref c) = cursor {
                params.insert("cursor".to_string(), Value::String(c.clone()));
            }
            let result: Value = self
                .peer
                .request("tools/list", Value::Object(params), MCP_CONNECT_TIMEOUT)
                .await?;
            let page: super::convert::McpToolsList =
                serde_json::from_value(result).map_err(|e| format!("mcp: bad tools/list: {e}"))?;
            tools.extend(page.tools);
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        Ok(tools)
    }

    /// Call one tool by its REAL name (the alias never crosses the wire).
    pub async fn call_tool(&mut self, real_name: &str, args: &Value) -> Result<Value, String> {
        let result: Value = self
            .peer
            .request(
                "tools/call",
                serde_json::json!({"name": real_name, "arguments": args}),
                MCP_CALL_TIMEOUT,
            )
            .await?;
        Ok(result)
    }
}

impl Drop for McpServer {
    fn drop(&mut self) {
        self._read_task.abort();
        if let Some(mut child) = self._child.take() {
            // kill_on_drop semantics: kill synchronously so no orphaned server
            // remains when the harness exits.
            let _ = child.start_kill();
        }
    }
}
