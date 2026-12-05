//! MCP client tests: config loading, alias derivation, the JSON-RPC transport's
//! pagination and timeout behaviour, and the sub-agent exclusion.
//!
//! No `npx`, no network and no child process: the transport is driven over
//! `tokio::io::duplex` with a scripted fake server, so `cargo test` stays
//! offline and hermetic.

use super::*;
use serde_json::json;
use std::path::Path;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

// ---------------------------------------------------------------- config ----

#[test]
fn config_missing_both_files_is_zero_servers() {
	let loaded = config::load(Path::new("/nonexistent"), None);
	assert_eq!(loaded.servers.len(), 0);
	assert!(loaded.warnings.is_empty());
}

/// A missing file is not an error, but a *broken* one must never contribute
/// servers: `command`+`args` is arbitrary code execution at connect time, so a
/// half-read config would imply a server is available when it is not.
#[test]
fn a_broken_config_file_contributes_zero_servers_and_warns() {
	let dir = temp_dir("broken");
	std::fs::write(dir.join(".agents").join("mcp.json"), "{ not json").unwrap();
	let loaded = config::load(&dir.path, None);
	assert_eq!(loaded.servers.len(), 0);
	assert_eq!(loaded.warnings.len(), 1);
	assert!(loaded.warnings[0].contains("mcp.json"));
}

/// A server with no `command` rejects the whole file rather than silently
/// dropping just that entry, so the others cannot look available by accident.
#[test]
fn a_server_without_a_command_rejects_the_whole_file() {
	let dir = temp_dir("nocommand");
	std::fs::write(
		dir.join(".agents").join("mcp.json"),
		r#"{"servers":{"good":{"command":"echo"},"bad":{"args":["x"]}}}"#,
	)
	.unwrap();
	let loaded = config::load(&dir.path, None);
	assert_eq!(loaded.servers.len(), 0);
	assert_eq!(loaded.warnings.len(), 1);
	assert!(loaded.warnings[0].contains("command"));
}

#[test]
fn an_empty_servers_map_is_zero_servers_and_no_warning() {
	let dir = temp_dir("empty");
	std::fs::write(dir.join(".agents").join("mcp.json"), r#"{"servers":{}}"#).unwrap();
	let loaded = config::load(&dir.path, None);
	assert_eq!(loaded.servers.len(), 0);
	assert!(loaded.warnings.is_empty());
}

/// The locked decision: both files are read and the project entry wins on a
/// name collision.
#[test]
fn project_config_overrides_a_same_named_global_server() {
	let project = temp_dir("proj");
	let home = temp_dir("home");
	std::fs::write(
		home.join(".agents").join("mcp.json"),
		r#"{"servers":{"fs":{"command":"global-cmd"},"only":{"command":"global-only"}}}"#,
	)
	.unwrap();
	std::fs::write(
		project.join(".agents").join("mcp.json"),
		r#"{"servers":{"fs":{"command":"project-cmd"}}}"#,
	)
	.unwrap();
	let loaded = config::load(&project.path, Some(&home.path));
	assert_eq!(loaded.servers.len(), 2);
	assert_eq!(loaded.servers["fs"].command, "project-cmd");
	assert_eq!(loaded.servers["only"].command, "global-only");
}

// ----------------------------------------------------------------- alias ----

/// OpenAI-compatible endpoints require `^[A-Za-z0-9_-]{1,64}$`, while MCP allows
/// `.` and 128 characters, so the alias is derived rather than passed through.
#[test]
fn alias_is_sanitized_and_capped_at_64() {
	assert_eq!(alias("filesystem", "read_file"), "mcp__filesystem__read_file");
	assert_eq!(alias("my.server", "read.file"), "mcp__my_server__read_file");
	let long = alias(&"a".repeat(60), &"b".repeat(60));
	assert_eq!(long.len(), 64);
	assert!(long.starts_with("mcp__"));
}

/// The hash suffix must be deterministic: a transcript has to replay to the same
/// call, and a stable string keeps the provider's prompt cache valid.
#[test]
fn a_truncated_alias_is_stable_across_calls() {
	let server = "s".repeat(50);
	let tool = "t".repeat(50);
	assert_eq!(alias(&server, &tool), alias(&server, &tool));
}

/// Two different long names may truncate to the same 57-char prefix; the FNV
/// suffix is what keeps them distinct.
#[test]
fn truncated_aliases_with_the_same_prefix_stay_distinct() {
	let server = "x".repeat(50);
	let a = alias(&server, &format!("{}a", "y".repeat(40)));
	let b = alias(&server, &format!("{}b", "y".repeat(40)));
	assert_eq!(a.len(), 64);
	assert_eq!(b.len(), 64);
	assert_ne!(a, b);
}

#[test]
fn is_mcp_tool_is_the_prefix_test_the_turn_loop_uses() {
	assert!(is_mcp_tool("mcp__filesystem__read_file"));
	// Built-ins are all bare snake_case, so the prefix collides with nothing.
	for spec in tools::tools() {
		assert!(!is_mcp_tool(spec.name.as_ref()), "{} must not look like MCP", spec.name);
	}
}

// -------------------------------------------------------------- results ----

#[test]
fn a_text_result_becomes_the_tool_text() {
	let result = convert::CallToolResult {
		content: vec![convert::ContentBlock::Text {
			text: "hello".into(),
		}],
		structured_content: None,
		is_error: false,
	};
	assert_eq!(convert::call_result_text(&result).unwrap(), "hello");
}

/// `isError: true` is a tool *execution* error, which the model should see so it
/// can self-correct — it becomes `Err`, which the turn renders as
/// `[tool error: …]`.
#[test]
fn an_execution_error_becomes_an_err_the_model_can_read() {
	let result = convert::CallToolResult {
		content: vec![convert::ContentBlock::Text {
			text: "invalid date".into(),
		}],
		structured_content: None,
		is_error: true,
	};
	assert_eq!(convert::call_result_text(&result).unwrap_err(), "invalid date");
}

/// A chatty server must not be able to eat the context window in one call.
#[test]
fn oversized_results_are_clipped_to_the_shared_cap() {
	let result = convert::CallToolResult {
		content: vec![convert::ContentBlock::Text {
			text: "x".repeat(90_000),
		}],
		structured_content: None,
		is_error: false,
	};
	let out = convert::call_result_text(&result).unwrap();
	assert!(out.chars().count() <= 40_000 + 200);
	assert!(out.contains("truncated"));
}

// ------------------------------------------------------------ transport ----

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

/// `tools/list` pagination is mandatory: a multi-page fixture must yield every
/// tool, in order, with the cursor carried forward.
#[tokio::test]
async fn tools_list_walks_every_page() {
	with_fake_server(
		vec![
			json!({"jsonrpc":"2.0","result":{"tools":[{"name":"one"}],"nextCursor":"p2"}}),
			json!({"jsonrpc":"2.0","result":{"tools":[{"name":"two"}],"nextCursor":"p3"}}),
			json!({"jsonrpc":"2.0","result":{"tools":[{"name":"three"}]}}),
		],
		|peer| async move {
			let all = peer.tools_list(MCP_CONNECT_TIMEOUT).await.unwrap();
			let names: Vec<&str> = all.iter().map(|tool| tool.name.as_str()).collect();
			assert_eq!(names, vec!["one", "two", "three"]);
		},
	)
	.await;
}

/// A server that never answers must surface as an error within the budget, not
/// hang the turn. `CancelToken` is checked only at tool boundaries, so this
/// timeout is the sole bound.
#[tokio::test]
async fn a_server_that_never_answers_times_out() {
	let (client_side, _server_side) = tokio::io::duplex(1024);
	let (peer, _task) = JsonRpcPeer::split(client_side);
	let started = std::time::Instant::now();
	let error = peer
		.request::<serde_json::Value>(
			"tools/call",
			json!({}),
			std::time::Duration::from_millis(120),
		)
		.await
		.unwrap_err();
	assert!(error.contains("did not answer"), "got {error}");
	assert!(started.elapsed() < std::time::Duration::from_secs(5));
}

/// A JSON-RPC `error` is a protocol error and is reported with its code and
/// message, which the turn maps to `[tool error: …]`.
#[tokio::test]
async fn a_json_rpc_error_carries_its_code_and_message() {
	with_fake_server(
		vec![json!({"jsonrpc":"2.0","error":{"code":-32602,"message":"bad arguments"}})],
		|peer| async move {
			let error = peer
				.request::<serde_json::Value>("tools/call", json!({}), MCP_CONNECT_TIMEOUT)
				.await
				.unwrap_err();
			assert!(error.contains("-32602"), "got {error}");
			assert!(error.contains("bad arguments"), "got {error}");
		},
	)
	.await;
}

// -------------------------------------------------- sub-agent exclusion ----

/// The locked decision "sub-agents never get MCP tools" is enforced
/// structurally: `subagent_tools`/`subagent_tools_scoped` return
/// `Vec<&'static str>`, and a runtime alias cannot satisfy that. This test pins
/// the observable behaviour so a future widening of the return type fails
/// loudly instead of quietly handing a child an external system.
#[test]
fn no_subagent_ever_gets_an_mcp_tool() {
	// Even if an alias were somehow present in the available set, the static
	// return type cannot carry it.
	let available: Vec<String> = tools::tools()
		.iter()
		.map(|spec| spec.name.to_string())
		.chain(std::iter::once("mcp__filesystem__read_file".to_string()))
		.collect();
	let refs: Vec<&str> = available.iter().map(String::as_str).collect();
	for scope in [
		tools::SubagentScope::All,
		tools::SubagentScope::Repo,
		tools::SubagentScope::Web,
	] {
		let child = tools::subagent_tools_scoped(&refs, scope);
		assert!(
			child.iter().all(|name| !is_mcp_tool(name)),
			"scope {} handed a child an MCP tool",
			scope.label()
		);
	}
}

// ---------------------------------------------------------------- helpers ----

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
	std::fs::create_dir_all(path.join(".agents")).unwrap();
	TempDir { path }
}

// Silence an unused-import warning for DuplexStream when only the peer API is
// used in some configurations.
#[allow(dead_code)]
fn _duplex_type(_: DuplexStream) {}