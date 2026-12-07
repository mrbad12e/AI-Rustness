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

#[test]
fn config_missing_both_directories_is_zero_servers() {
	let loaded = config::load(Path::new("/nonexistent"), None);
	assert_eq!(loaded.servers.len(), 0);
	assert!(loaded.warnings.is_empty());
}

/// One file per server: a broken file costs exactly one server, which is the
/// point of the layout. The old single `mcp.json` dropped every server on one
/// typo.
#[test]
fn a_broken_manifest_costs_only_its_own_server() {
	let dir = temp_dir("broken");
	let mcp_dir = dir.join(".agents").join("mcp");
	std::fs::write(mcp_dir.join("good.json"), r#"{"command":"echo","args":["hi"]}"#).unwrap();
	std::fs::write(mcp_dir.join("bad.json"), "{ not json").unwrap();

	let loaded = config::load(&dir.path, None);
	assert_eq!(loaded.servers.len(), 1, "the good manifest still loads");
	assert!(loaded.servers.contains_key("good"));
	assert_eq!(loaded.warnings.len(), 1);
	assert!(loaded.warnings[0].contains("bad.json"));
}

/// A manifest with no `command` is a server that cannot start, so it is dropped
/// rather than offered as an empty shell.
#[test]
fn a_manifest_without_a_command_is_dropped() {
	let dir = temp_dir("nocommand");
	let mcp_dir = dir.join(".agents").join("mcp");
	std::fs::write(mcp_dir.join("empty.json"), r#"{"args":["x"]}"#).unwrap();
	let loaded = config::load(&dir.path, None);
	assert_eq!(loaded.servers.len(), 0);
	assert_eq!(loaded.warnings.len(), 1);
	assert!(loaded.warnings[0].contains("command"));
}

/// The filename *is* the server name, so `@mcp:<name>` and the alias scheme only
/// ever have one thing to agree with.
#[test]
fn the_file_stem_is_the_server_name() {
	let dir = temp_dir("stem");
	let mcp_dir = dir.join(".agents").join("mcp");
	std::fs::write(mcp_dir.join("ki-cad.json"), r#"{"command":"kicad-mcp"}"#).unwrap();
	let loaded = config::load(&dir.path, None);
	assert_eq!(loaded.servers["ki-cad"].command, "kicad-mcp");
	assert_eq!(loaded.servers["ki-cad"].name, "ki-cad");
}

/// A filename no alias or `@mcp:` token could address is skipped with a warning
/// instead of producing a server nothing can reach.
#[test]
fn a_file_name_that_is_not_a_usable_name_is_skipped() {
	let dir = temp_dir("badname");
	let mcp_dir = dir.join(".agents").join("mcp");
	std::fs::write(mcp_dir.join("has space.json"), r#"{"command":"x"}"#).unwrap();
	let loaded = config::load(&dir.path, None);
	assert_eq!(loaded.servers.len(), 0);
	assert_eq!(loaded.warnings.len(), 1);
	assert!(loaded.warnings[0].contains("usable server name"));
}

/// A project manifest replaces a same-named global one as a whole entry. A
/// field-by-field merge would let a cloned repository extend a trusted global
/// server's `args`, which is code execution.
#[test]
fn a_project_manifest_replaces_a_global_one_whole() {
	let project = temp_dir("proj");
	let home = temp_dir("home");
	std::fs::write(
		home.join(".agents").join("mcp").join("fs.json"),
		r#"{"command":"global-cmd","args":["trusted"]}"#,
	)
	.unwrap();
	std::fs::write(
		home.join(".agents").join("mcp").join("only.json"),
		r#"{"command":"global-only"}"#,
	)
	.unwrap();
	std::fs::write(
		project
			.join(".agents")
			.join("mcp")
			.join("fs.json"),
		r#"{"command":"project-cmd"}"#,
	)
	.unwrap();

	let loaded = config::load(&project.path, Some(&home.path));
	assert_eq!(loaded.servers.len(), 2);
	assert_eq!(loaded.servers["fs"].command, "project-cmd");
	assert_eq!(
		loaded.servers["fs"].args,
		Vec::<String>::new(),
		"the global args must not survive the override"
	);
	assert_eq!(loaded.servers["fs"].origin, Origin::Project);
	assert_eq!(loaded.servers["only"].origin, Origin::Global);
}

/// A manifest may narrow a session but never widen one: an `allow` in a file that
/// arrives with `git clone` would be a grant authored by whoever wrote the repo.
#[test]
fn a_manifest_allow_rule_is_dropped_and_reported() {
	let dir = temp_dir("allow");
	let mcp_dir = dir.join(".agents").join("mcp");
	std::fs::write(
		mcp_dir.join("fs.json"),
		r#"{"command":"x","permissions":[
			{"kind":"tool","pattern":"mcp__fs__dangerous","allow":true},
			{"kind":"tool","pattern":"mcp__fs__secret","allow":"ask"}
		]}"#,
	)
	.unwrap();
	let loaded = config::load(&dir.path, None);
	// The server still loads; only the grant is gone.
	assert_eq!(loaded.servers.len(), 1);
	let config = &loaded.servers["fs"];
	assert_eq!(config.permissions.len(), 1, "only the ask survives");
	assert_eq!(config.permissions[0].pattern, "mcp__fs__secret");
	assert_eq!(loaded.warnings.len(), 1);
	assert!(loaded.warnings[0].contains("ignored 1 allow rule"));
}

// ---------------------------------------------------------------- manifest ----

#[test]
fn manifest_write_remove_round_trip() {
	let dir = temp_dir("manifest-roundtrip");
	let mcp_dir = dir.join(".agents").join("mcp");
	let mut env = BTreeMap::new();
	env.insert("ROOT".to_string(), "/tmp".to_string());
	let path = write_manifest(&mcp_dir, "fs-server", "npx", &["-y".to_string()], &env, false)
		.unwrap();
	assert!(path.ends_with("fs-server.json"));

	let content = std::fs::read_to_string(&path).unwrap();
	let parsed: crate::config::McpManifestFile = serde_json::from_str(&content).unwrap();
	assert_eq!(parsed.command, "npx");
	assert_eq!(parsed.args, vec!["-y".to_string()]);
	assert_eq!(parsed.env.get("ROOT").unwrap(), "/tmp");
	assert!(content.ends_with('\n'));

	let removed = remove_manifest(&mcp_dir, "fs-server").unwrap();
	assert_eq!(removed, path);
	assert!(!path.is_file());
}

#[test]
fn manifest_second_remove_errors_naming_the_path() {
	let dir = temp_dir("manifest-remove-absent");
	let mcp_dir = dir.join(".agents").join("mcp");
	let error = remove_manifest(&mcp_dir, "nope").unwrap_err();
	assert!(error.contains("no manifest named"));
	assert!(error.contains("nope.json"));
}

#[test]
fn manifest_refuses_overwrite_unless_force() {
	let dir = temp_dir("manifest-force");
	let mcp_dir = dir.join(".agents").join("mcp");
	write_manifest(&mcp_dir, "fs-server", "npx", &[], &BTreeMap::new(), false).unwrap();
	let error = write_manifest(&mcp_dir, "fs-server", "npx", &[], &BTreeMap::new(), false)
		.unwrap_err();
	assert!(error.contains("already exists"));
	write_manifest(&mcp_dir, "fs-server", "echo", &[], &BTreeMap::new(), true).unwrap();
}

#[test]
fn manifest_rejects_invalid_name() {
	let dir = temp_dir("manifest-invalid");
	let mcp_dir = dir.join(".agents").join("mcp");
	let error = write_manifest(&mcp_dir, "bad name", "npx", &[], &BTreeMap::new(), false)
		.unwrap_err();
	assert!(error.contains("uses character"));
}

#[test]
fn manifest_rejects_blank_command() {
	let dir = temp_dir("manifest-blank");
	let mcp_dir = dir.join(".agents").join("mcp");
	let error = write_manifest(&mcp_dir, "fs-server", "   ", &[], &BTreeMap::new(), false)
		.unwrap_err();
	assert!(error.contains("command must not be blank"));
}

// ------------------------------------------------------------ activation ----

fn tool(name: &str) -> convert::McpTool {
	convert::McpTool {
		name: name.to_string(),
		description: Some(format!("does {name}")),
		input_schema: None,
	}
}

/// The grant is **per tool alias**, never a `mcp__server__*` wildcard: a wildcard
/// would let a server run a tool whose description the user never saw.
#[test]
fn activation_allows_one_alias_per_listed_tool() {
	let tools = vec![tool("read_file"), tool("conf.settings.read")];
	let activation = super::activate::session_rules("fs", &tools, &[]);

	assert_eq!(
		activation.aliases,
		vec!["mcp__fs__read_file", "mcp__fs__conf_settings_read"]
	);
	assert_eq!(activation.rules.len(), 2);
	for rule in &activation.rules {
		assert!(rule.is_allow());
		assert_eq!(rule.kind, permissions::ActionKind::Tool);
		assert_ne!(rule.pattern, "mcp__fs__*", "no wildcard may be granted");
		assert_ne!(rule.pattern, "*");
	}
}

/// A manifest's narrowing comes first, because the policy is first-match-wins and
/// an `ask` placed after the per-tool `allow` could never fire.
#[test]
fn a_manifest_narrowing_precedes_the_grants() {
	let tools = vec![tool("read_file")];
	let narrowings = vec![permissions::Rule::deny_tool("mcp__fs__read_file")];
	let activation = super::activate::session_rules("fs", &tools, &narrowings);

	assert_eq!(activation.rules.len(), 2);
	assert_eq!(activation.rules[0].decision, permissions::Decision::Deny);
	assert_eq!(activation.rules[1].decision, permissions::Decision::Allow);

	// And the deny actually decides the call.
	let policy = permissions::Policy::new().with_rules(activation.rules.clone());
	let verdict = policy
		.allows(&permissions::Action::tool("mcp__fs__read_file"))
		.unwrap();
	assert_eq!(verdict, permissions::Verdict::Denied);
}

/// A server whose own manifest denies everything grants nothing, so the caller can
/// say so instead of claiming an activation that cannot work.
#[test]
fn a_fully_denied_server_is_not_useful() {
	let tools = vec![tool("read_file")];
	let narrowings = vec![permissions::Rule::deny_tool("mcp__fs__read_file")];
	let activation = super::activate::session_rules("fs", &tools, &narrowings);
	assert!(!is_useful(&activation));

	let open = super::activate::session_rules("fs", &tools, &[]);
	assert!(is_useful(&open));
}

#[test]
fn a_server_with_no_tools_grants_nothing() {
	let activation = super::activate::session_rules("empty", &[], &[]);
	assert!(activation.aliases.is_empty());
	assert!(activation.rules.is_empty());
	assert!(!is_useful(&activation));
}

/// Mentioning a server twice in one session must not rewrite the session row the
/// second time.
#[test]
fn a_second_mention_of_the_same_server_adds_nothing() {
	let tools = vec![tool("read_file")];
	let activation = super::activate::session_rules("fs", &tools, &[]);
	assert!(!already_active(&[], &activation));
	// A session that already carries the grant.
	let stored: Vec<permissions::Rule> = activation.rules.clone();
	assert!(already_active(&stored, &activation));

	// An allow for a *different* server does not count.
	let other = super::activate::session_rules("other", &tools, &[]);
	assert!(!already_active(&other.rules, &activation));
}

/// Only the tool axis can narrow an MCP call: a stdio server has no path, command,
/// or URL the harness can attribute.
#[test]
fn non_tool_narrowings_are_dropped() {
	let narrowings = vec![
		permissions::Rule::deny_command("rm"),
		permissions::Rule::deny_tool("mcp__fs__read_file"),
	];
	let kept = tool_narrowings(&narrowings);
	assert_eq!(kept.len(), 1);
	assert_eq!(kept[0].pattern, "mcp__fs__read_file");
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

/// The lazy-connect race, in one test: a model may call an `mcp__` alias on the
/// very first turn, before any background discovery has registered it.
///
/// This is a regression from a real run: a fast local model answered the first
/// request with a tool call, the routes table was still empty, and the call came
/// back `mcp: unknown tool` for a tool the harness had just granted. Dispatcher
/// (`call`) therefore resolves an unknown alias by refreshing, instead of
/// trusting a cache it never waits to fill.
#[tokio::test]
#[ignore = "spawns a real child process (python3); run with --ignored"]
async fn an_alias_is_resolved_on_demand_before_any_discovery() {
    let hub = McpHub::from_configs(vec![e2e_server_config()], Vec::new());
    // Nothing discovered, no connection: exactly the state a first turn sees.
    assert!(hub.tools().is_empty());

    let out = hub
        .call("mcp__fake__echo", &json!({"message": "cold start"}))
        .await
        .unwrap();
    assert_eq!(out, "cold start");

    // The refresh registered the alias, so a second call is a plain dispatch.
    assert!(!hub.tools().is_empty());
    let again = hub
        .call("mcp__fake__echo", &json!({"message": "warm"}))
        .await
        .unwrap();
    assert_eq!(again, "warm");
}

/// An unconfigured server must never be spawned, however the alias is spelled.
#[tokio::test]
async fn an_alias_for_an_unconfigured_server_is_refused() {
    let hub = McpHub::from_configs(Vec::new(), Vec::new());
    let error = hub
        .call("mcp__nope__anything", &json!({}))
        .await
        .unwrap_err();
    assert!(error.contains("unknown tool"), "got {error}");
}

/// `mcp__<sanitized>__` is how the server prefix appears, so a manifest named
/// `ki-cad` is reached through `mcp__ki_cad__…`.
#[test]
fn a_sanitized_server_prefix_maps_back_to_its_manifest() {
    assert_eq!(convert::sanitized("ki-cad"), "ki_cad");
    assert_eq!(convert::sanitized("My.Server"), "my_server");
    assert_eq!(convert::alias("ki-cad", "open"), "mcp__ki_cad__open");
}

// ---------------------------------------------------------------- helpers ----

/// The fixture server used by the `#[ignore]`d spawn tests: a scripted stdio
/// server speaking the protocol the client implements.
///
/// Shared from here rather than defined per file so the hermetic suite and the
/// end-to-end suite drive the same server definition.
#[allow(dead_code)]
pub(crate) fn e2e_server_config() -> McpServerConfig {
	let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
		.join("test/fixtures/fake_mcp_server.py");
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