use super::*;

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
