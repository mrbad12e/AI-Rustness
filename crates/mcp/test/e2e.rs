//! End-to-end check of the MCP client against a REAL child process.
//!
//! The unit tests drive the transport over in-memory pipes; this one spawns a
//! scripted stdio server (`python3 test/fixtures/fake_mcp_server.py`), which is
//! the only way to prove spawn + initialize + paginated `tools/list` +
//! `tools/call` work against an actual process rather than a fixture.
//!
//! The script is checked in under `test/fixtures/` (not `.agents/knowledge/`,
//! which is gitignored) so a clean checkout can run this test.
//!
//! Ignored by default so `cargo test` needs neither `python3` nor a process
//! spawn: run it with `cargo test -p mcp -- --ignored`.

use serde_json::json;

use super::*;

fn server_config() -> McpServerConfig {
	let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
		.join("test/fixtures/fake_mcp_server.py");
	McpServerConfig {
		name: "fake".to_string(),
		command: "python3".to_string(),
		args: vec![script.to_string_lossy().to_string()],
		env: Default::default(),
	}
}

#[tokio::test]
#[ignore = "spawns a real child process (python3); run with --ignored"]
async fn a_real_server_connects_lists_every_page_and_calls_a_tool() {
	let mut server = McpServer::connect(&server_config())
		.await
		.expect("the fake server should start and complete the handshake");

	// Pagination: the fixture serves two pages, so every tool must appear.
	let tools = server.tools_list().await.unwrap();
	let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
	assert_eq!(names, vec!["echo", "conf.settings.read", "fail"]);

	// A dot in a real MCP name is sanitized in the alias the model sees.
	assert_eq!(alias("fake", "conf.settings.read"), "mcp__fake__conf_settings_read");

	// A successful call: the server's REAL name goes on the wire, and the text
	// content comes back verbatim.
	let result = server
		.call_tool("echo", &json!({"message": "hello over stdio"}))
		.await
		.unwrap();
	let parsed: convert::CallToolResult = serde_json::from_value(result).unwrap();
	assert_eq!(call_result_text(&parsed).unwrap(), "hello over stdio");
}

/// The production path: the turn loop calls `ensure_discovered`, which must
/// connect off the turn and populate the registry without blocking it.
#[tokio::test]
#[ignore = "spawns a real child process (python3); run with --ignored"]
async fn the_process_hub_discovers_in_the_background() {
    let configured = McpHub::from_configs(vec![server_config()], Vec::new());
    assert!(install(configured), "only one hub is installed per process");
    let hub = hub().expect("hub installed");
    assert!(hub.tools().is_empty(), "nothing is connected at install time");

    hub.ensure_discovered();
    for _ in 0..400 {
        if !hub.tools().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(hub.tools().len(), 3, "the background pass populated the registry");
    let out = hub
        .call("mcp__fake__echo", &json!({"message": "lazy"}))
        .await
        .unwrap();
    assert_eq!(out, "lazy");
}

/// The whole hub, end to end: lazy connect means nothing is spawned until the
/// first discovery, and the alias never crosses the wire.
#[tokio::test]
#[ignore = "spawns a real child process (python3); run with --ignored"]
async fn the_hub_connects_lazily_and_dispatches_by_alias() {
	let hub = McpHub::from_configs(vec![server_config()], Vec::new());

	// Before any use: no tools, and nothing has been spawned.
	assert!(hub.tools().is_empty());

	// Discover, which is the connection attempt.
	hub.refresh().await.unwrap();
	let specs = hub.tools();
	assert_eq!(specs.len(), 3);
	assert!(is_mcp_tool(specs[0].name.as_ref()));

	// Dispatch by alias; the server only ever sees `echo`.
	let out = hub
		.call("mcp__fake__echo", &json!({"message": "via the hub"}))
		.await
		.unwrap();
	assert_eq!(out, "via the hub");

	// A tool execution error (`isError: true`) reaches the caller as an Err, so
	// the turn renders `[tool error: …]` and the model can self-correct.
	let error = hub.call("mcp__fake__fail", &json!({})).await.unwrap_err();
	assert!(error.contains("deliberate failure"), "got {error}");
}