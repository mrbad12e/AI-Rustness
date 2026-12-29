use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{Config, DEFAULT_PORT};
use agents::{Agent, AgentStore};
use commands::WorkflowStore;
use serde_json::json;

/// Temporary directory removed on drop. Cleanup errors are ignored.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "harness-web-test-{label}-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).expect("create scratch dir");
        Self { root }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn test_config(scratch: &Scratch, token: Option<&str>) -> Config {
    let home = scratch.path("home");
    let project = scratch.path("project");
    std::fs::create_dir_all(&home).expect("create home");
    std::fs::create_dir_all(&project).expect("create project");
    let agents_dir = home.join(".agents").join("agents");
    std::fs::create_dir_all(&agents_dir).expect("create agents dir");
    Config {
        agents: AgentStore::at(agents_dir),
        workflows: WorkflowStore::at(home.join(".agents").join("workflows")),
        project_dir: project,
        home: Some(home),
        port: 0,
        allow_remote: false,
        token: token.map(str::to_string),
        open_browser: false,
    }
}

struct Server {
    base: String,
    client: reqwest::Client,
    _task: tokio::task::JoinHandle<()>,
}

async fn start(config: Config) -> Server {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test port");
    let addr = listener.local_addr().expect("local addr");
    let router = crate::router(config);
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Server {
        base: format!("http://{addr}"),
        client: reqwest::Client::new(),
        _task: task,
    }
}

fn agent_body(name: &str, prompt: &str) -> serde_json::Value {
    json!({
        "name": name,
        "description": "test agent",
        "model": "test-model",
        "provider": "test-provider",
        "system_prompt": prompt,
        "permissions": [],
        "thinking": null,
        "effort": null
    })
}

#[tokio::test]
async fn agent_crud_round_trip() {
    let scratch = Scratch::new("crud");
    let config = test_config(&scratch, None);
    let agents_root = config.agents.dir().to_path_buf();
    let server = start(config).await;

    // Create.
    let created = server
        .client
        .put(format!("{}/api/agents/reviewer", server.base))
        .json(&agent_body("reviewer", "first"))
        .send()
        .await
        .expect("PUT agent");
    assert_eq!(created.status(), 200);
    let created: serde_json::Value = created.json().await.expect("json");
    assert_eq!(created["name"], "reviewer");
    assert_eq!(created["system_prompt"], "first");
    assert!(agents_root.join("reviewer.json").exists());

    // Read.
    let read = server
        .client
        .get(format!("{}/api/agents/reviewer", server.base))
        .send()
        .await
        .expect("GET agent");
    assert_eq!(read.status(), 200);
    let read: serde_json::Value = read.json().await.expect("json");
    assert_eq!(read["system_prompt"], "first");

    // List.
    let list: serde_json::Value = server
        .client
        .get(format!("{}/api/agents", server.base))
        .send()
        .await
        .expect("GET agents")
        .json()
        .await
        .expect("json");
    assert_eq!(list.as_array().map(Vec::len), Some(1));
    assert_eq!(list[0]["name"], "reviewer");
    assert_eq!(list[0]["description"], "test agent");

    // Update.
    let updated = server
        .client
        .put(format!("{}/api/agents/reviewer", server.base))
        .json(&agent_body("reviewer", "second"))
        .send()
        .await
        .expect("PUT update");
    assert_eq!(updated.status(), 200);
    let updated: serde_json::Value = updated.json().await.expect("json");
    assert_eq!(updated["system_prompt"], "second");

    // Delete.
    let deleted = server
        .client
        .delete(format!("{}/api/agents/reviewer", server.base))
        .send()
        .await
        .expect("DELETE agent");
    assert_eq!(deleted.status(), 204);
    assert!(!Path::new(&agents_root.join("reviewer.json")).exists());

    // Delete again: missing item is 404 with JSON error shape.
    let missing = server
        .client
        .delete(format!("{}/api/agents/reviewer", server.base))
        .send()
        .await
        .expect("DELETE missing");
    assert_eq!(missing.status(), 404);
    let body: serde_json::Value = missing.json().await.expect("json");
    assert!(body.get("error").is_some());
    assert!(body.get("detail").is_some());
}

#[tokio::test]
async fn missing_agent_is_404_and_bad_name_is_400() {
    let scratch = Scratch::new("errors");
    let server = start(test_config(&scratch, None)).await;

    let missing = server
        .client
        .get(format!("{}/api/agents/nobody", server.base))
        .send()
        .await
        .expect("GET missing");
    assert_eq!(missing.status(), 404);

    let traversal = server
        .client
        .get(format!("{}/api/agents/a%2Fb", server.base))
        .send()
        .await
        .expect("GET traversal");
    assert_eq!(traversal.status(), 400);
    let body: serde_json::Value = traversal.json().await.expect("json");
    assert!(body.get("error").is_some());
    assert!(body.get("detail").is_some());

    let put_bad = server
        .client
        .put(format!("{}/api/agents/a%2Fb", server.base))
        .json(&agent_body("a/b", "x"))
        .send()
        .await
        .expect("PUT traversal");
    assert_eq!(put_bad.status(), 400);
}

#[tokio::test]
async fn token_is_required_when_configured() {
    let scratch = Scratch::new("token");
    let server = start(test_config(&scratch, Some("secret-token"))).await;

    let no_header = server
        .client
        .get(format!("{}/api/agents", server.base))
        .send()
        .await
        .expect("GET no token");
    assert_eq!(no_header.status(), 401);
    let body: serde_json::Value = no_header.json().await.expect("json");
    assert!(body.get("error").is_some());
    assert!(body.get("detail").is_some());

    let wrong = server
        .client
        .get(format!("{}/api/agents", server.base))
        .header("Authorization", "wrong")
        .send()
        .await
        .expect("GET wrong token");
    assert_eq!(wrong.status(), 401);

    let ok = server
        .client
        .get(format!("{}/api/agents", server.base))
        .header("Authorization", "Bearer secret-token")
        .send()
        .await
        .expect("GET bearer token");
    assert_eq!(ok.status(), 200);

    let bare = server
        .client
        .get(format!("{}/api/agents", server.base))
        .header("Authorization", "secret-token")
        .send()
        .await
        .expect("GET bare token");
    assert_eq!(bare.status(), 200);

    // Static page does not need the token.
    let page = server
        .client
        .get(format!("{}/", server.base))
        .send()
        .await
        .expect("GET index");
    assert_eq!(page.status(), 200);
}

#[tokio::test]
async fn workflow_and_mcp_read_endpoints() {
    let scratch = Scratch::new("reads");
    let config = test_config(&scratch, None);
    let workflow_path = config.workflows.dir().join("smoke.toml");
    std::fs::create_dir_all(config.workflows.dir()).expect("workflow dir");
    std::fs::write(
        &workflow_path,
        "version = 1\nname = \"smoke\"\ndescription = \"quick check\"\n[[steps]]\ncommand = \"cargo test\"\n",
    )
    .expect("write workflow");

    // Global MCP manifest with a secret-looking env value.
    let mcp_dir = config
        .home
        .as_ref()
        .expect("home")
        .join(".agents")
        .join("mcp");
    std::fs::create_dir_all(&mcp_dir).expect("mcp dir");
    std::fs::write(
        mcp_dir.join("demo.json"),
        r#"{"command":"demo-server","args":["--flag"],"env":{"DEMO_API_KEY":"visible-secret","PLAIN":"value"}}"#,
    )
    .expect("write manifest");

    let server = start(config).await;

    let workflows: serde_json::Value = server
        .client
        .get(format!("{}/api/workflows", server.base))
        .send()
        .await
        .expect("GET workflows")
        .json()
        .await
        .expect("json");
    assert_eq!(workflows.as_array().map(Vec::len), Some(1));
    assert_eq!(workflows[0]["name"], "smoke");

    let workflow = server
        .client
        .get(format!("{}/api/workflows/smoke", server.base))
        .send()
        .await
        .expect("GET workflow");
    assert_eq!(workflow.status(), 200);
    let workflow: serde_json::Value = workflow.json().await.expect("json");
    assert_eq!(workflow["steps"][0]["command"], "cargo test");

    let toml = server
        .client
        .get(format!("{}/api/workflows/smoke?format=toml", server.base))
        .send()
        .await
        .expect("GET workflow toml");
    assert_eq!(toml.status(), 200);
    assert!(toml.text().await.expect("toml text").contains("cargo test"));

    let missing = server
        .client
        .get(format!("{}/api/workflows/none", server.base))
        .send()
        .await
        .expect("GET missing workflow");
    assert_eq!(missing.status(), 404);

    let bad = server
        .client
        .get(format!("{}/api/workflows/a%2Fb", server.base))
        .send()
        .await
        .expect("GET bad workflow");
    assert_eq!(bad.status(), 400);

    let servers: serde_json::Value = server
        .client
        .get(format!("{}/api/mcp", server.base))
        .send()
        .await
        .expect("GET mcp")
        .json()
        .await
        .expect("json");
    assert_eq!(servers.as_array().map(Vec::len), Some(1));
    assert_eq!(servers[0]["name"], "demo");
    assert_eq!(servers[0]["origin"], "global");

    let manifest = server
        .client
        .get(format!("{}/api/mcp/demo", server.base))
        .send()
        .await
        .expect("GET mcp one");
    assert_eq!(manifest.status(), 200);
    let manifest: serde_json::Value = manifest.json().await.expect("json");
    assert_eq!(manifest["command"], "demo-server");
    assert_eq!(manifest["env"]["DEMO_API_KEY"], "***");
    assert_eq!(manifest["env"]["PLAIN"], "value");

    let missing = server
        .client
        .get(format!("{}/api/mcp/none", server.base))
        .send()
        .await
        .expect("GET missing mcp");
    assert_eq!(missing.status(), 404);

    let bad = server
        .client
        .get(format!("{}/api/mcp/a%2Fb", server.base))
        .send()
        .await
        .expect("GET bad mcp");
    assert_eq!(bad.status(), 400);
}

#[tokio::test]
async fn api_metadata_editor_reads_and_writes_home_file_without_accepting_invalid_json() {
    let scratch = Scratch::new("api-metadata");
    let config = test_config(&scratch, None);
    let metadata_path = config.home.as_ref().unwrap().join(".agents/api.json");
    std::fs::create_dir_all(metadata_path.parent().unwrap()).expect("create .agents");
    std::fs::write(&metadata_path, r#"{"provider":{"models":{}}}"#).expect("write metadata");
    let server = start(config).await;

    let read = server
        .client
        .get(format!("{}/api/metadata", server.base))
        .send()
        .await
        .expect("GET metadata");
    assert_eq!(read.status(), 200);
    let read: serde_json::Value = read.json().await.expect("metadata json");
    assert!(
        read["path"]
            .as_str()
            .unwrap()
            .ends_with("/.agents/api.json")
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(read["contents"].as_str().unwrap()).unwrap()["provider"]
            ["models"],
        json!({})
    );

    let saved = server
        .client
        .put(format!("{}/api/metadata", server.base))
        .json(&json!({"contents": r#"{"provider":{"models":{"model-a":{"efforts":["high"]}}}}"#}))
        .send()
        .await
        .expect("PUT metadata");
    assert_eq!(saved.status(), 200);
    let raw = std::fs::read_to_string(&metadata_path).expect("read saved metadata");
    assert!(raw.ends_with('\n'));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&raw).unwrap()["provider"]["models"]["model-a"]["efforts"],
        json!(["high"])
    );

    let invalid = server
        .client
        .put(format!("{}/api/metadata", server.base))
        .json(&json!({"contents": "[]"}))
        .send()
        .await
        .expect("PUT invalid metadata");
    assert_eq!(invalid.status(), 400);
    assert_eq!(std::fs::read_to_string(&metadata_path).unwrap(), raw);
}

#[test]
fn default_bind_is_loopback_only() {
    assert!(crate::bind_addr(DEFAULT_PORT, false).ip().is_loopback());
    assert!(!crate::bind_addr(DEFAULT_PORT, true).ip().is_loopback());
}

#[tokio::test]
async fn agent_thinking_effort_and_permissions_round_trip() {
    let scratch = Scratch::new("thinking");
    let server = start(test_config(&scratch, None)).await;
    let body = json!({
        "name": "deep",
        "description": "careful agent",
        "system_prompt": "think",
        "thinking": false,
        "effort": "high",
        "fallbacks": [
            {"provider": "openai", "model": "gpt-test"},
            {"provider": "anthropic", "model": "claude-test"}
        ],
        "permissions": [
            {"kind": "ReadFile", "pattern": "/**", "allow": true},
            {"kind": "RunCommand", "pattern": "cargo *", "allow": "ask"}
        ]
    });
    let saved = server
        .client
        .put(format!("{}/api/agents/deep", server.base))
        .json(&body)
        .send()
        .await
        .expect("PUT agent");
    assert_eq!(saved.status(), 200);
    let saved: serde_json::Value = saved.json().await.expect("json");
    assert_eq!(saved["thinking"], false);
    assert_eq!(saved["effort"], "high");
    assert_eq!(saved["fallbacks"][0]["provider"], "openai");
    assert_eq!(saved["fallbacks"][1]["model"], "claude-test");
    assert_eq!(saved["permissions"][0]["kind"], "ReadFile");
    assert_eq!(saved["permissions"][0]["allow"], true);
    assert_eq!(saved["permissions"][1]["allow"], "ask");

    let mut bad = body.clone();
    bad["effort"] = json!("extreme");
    let rejected = server
        .client
        .put(format!("{}/api/agents/deep", server.base))
        .json(&bad)
        .send()
        .await
        .expect("PUT bad effort");
    assert_eq!(rejected.status(), 400);
}

#[tokio::test]
async fn workflow_write_and_delete_round_trip() {
    let scratch = Scratch::new("workflows-write");
    let config = test_config(&scratch, None);
    let workflows_dir = config.workflows.dir().to_path_buf();
    let server = start(config).await;

    let created = server
        .client
        .put(format!("{}/api/workflows/deploy", server.base))
        .json(&json!({
            "description": "ship it",
            "steps": ["cargo test", "cargo build"]
        }))
        .send()
        .await
        .expect("PUT workflow");
    assert_eq!(created.status(), 200);
    let created: serde_json::Value = created.json().await.expect("json");
    assert_eq!(created["name"], "deploy");
    assert_eq!(created["steps"][0]["command"], "cargo test");
    assert!(workflows_dir.join("deploy.toml").exists());

    let updated = server
        .client
        .put(format!("{}/api/workflows/deploy", server.base))
        .json(&json!({
            "description": "ship it safely",
            "steps": ["cargo test"]
        }))
        .send()
        .await
        .expect("PUT update workflow");
    assert_eq!(updated.status(), 200);
    let updated: serde_json::Value = updated.json().await.expect("json");
    assert_eq!(updated["description"], "ship it safely");
    assert_eq!(updated["steps"].as_array().map(Vec::len), Some(1));

    let empty = server
        .client
        .put(format!("{}/api/workflows/deploy", server.base))
        .json(&json!({"description": "x", "steps": []}))
        .send()
        .await
        .expect("PUT empty workflow");
    assert_eq!(empty.status(), 400);

    let deleted = server
        .client
        .delete(format!("{}/api/workflows/deploy", server.base))
        .send()
        .await
        .expect("DELETE workflow");
    assert_eq!(deleted.status(), 204);
    assert!(!workflows_dir.join("deploy.toml").exists());

    let missing = server
        .client
        .delete(format!("{}/api/workflows/deploy", server.base))
        .send()
        .await
        .expect("DELETE missing workflow");
    assert_eq!(missing.status(), 404);
}

#[tokio::test]
async fn mcp_write_masks_secrets_and_delete_round_trip() {
    let scratch = Scratch::new("mcp-write");
    let config = test_config(&scratch, None);
    let project_mcp = config.project_dir.join(".agents").join("mcp");
    let server = start(config).await;

    let created = server
        .client
        .put(format!("{}/api/mcp/demo", server.base))
        .json(&json!({
            "command": "demo-server",
            "args": ["--flag"],
            "env": {"DEMO_API_KEY": "real-secret", "PLAIN": "value"},
            "permissions": [{"kind": "Tool", "pattern": "danger", "allow": false}],
            "scope": "project"
        }))
        .send()
        .await
        .expect("PUT mcp");
    assert_eq!(created.status(), 200);
    let created: serde_json::Value = created.json().await.expect("json");
    assert_eq!(created["origin"], "project");
    assert_eq!(created["env"]["DEMO_API_KEY"], "***");
    assert_eq!(created["env"]["PLAIN"], "value");
    assert_eq!(created["permissions"][0]["allow"], false);
    assert!(project_mcp.join("demo.json").exists());

    // Saving the masked value keeps the stored secret; no scope means the
    // existing tree (project) is updated.
    let updated = server
        .client
        .put(format!("{}/api/mcp/demo", server.base))
        .json(&json!({
            "command": "demo-server",
            "args": ["--other"],
            "env": {"DEMO_API_KEY": "***", "PLAIN": "changed"},
            "permissions": []
        }))
        .send()
        .await
        .expect("PUT update mcp");
    assert_eq!(updated.status(), 200);
    let raw = std::fs::read_to_string(project_mcp.join("demo.json")).expect("read manifest");
    assert!(raw.contains("real-secret"), "secret must survive: {raw}");
    assert!(raw.contains("changed"));

    let allow_rejected = server
        .client
        .put(format!("{}/api/mcp/demo", server.base))
        .json(&json!({
            "command": "demo-server",
            "permissions": [{"kind": "Tool", "pattern": "x", "allow": true}]
        }))
        .send()
        .await
        .expect("PUT allow rule");
    assert_eq!(allow_rejected.status(), 400);

    let deleted = server
        .client
        .delete(format!("{}/api/mcp/demo", server.base))
        .send()
        .await
        .expect("DELETE mcp");
    assert_eq!(deleted.status(), 204);
    assert!(!project_mcp.join("demo.json").exists());

    let missing = server
        .client
        .delete(format!("{}/api/mcp/demo", server.base))
        .send()
        .await
        .expect("DELETE missing mcp");
    assert_eq!(missing.status(), 404);
}

#[tokio::test]
async fn agents_saved_outside_requests_are_visible() {
    let scratch = Scratch::new("disk");
    let config = test_config(&scratch, None);
    let agent = Agent::new("existing", "prompt", "desc").expect("agent");
    config.agents.save(&agent).expect("save agent");
    let server = start(config).await;
    let response = server
        .client
        .get(format!("{}/api/agents/existing", server.base))
        .send()
        .await
        .expect("GET existing");
    assert_eq!(response.status(), 200);
}

#[tokio::test]
async fn static_assets_are_served_with_expected_content_types() {
    let scratch = Scratch::new("assets");
    let server = start(test_config(&scratch, Some("secret-token"))).await;

    let index = server
        .client
        .get(format!("{}/", server.base))
        .send()
        .await
        .expect("GET index");
    assert_eq!(index.status(), 200);
    let content_type = index
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    assert!(content_type.contains("text/html"), "{content_type}");
    let html = index.text().await.expect("index html");
    assert!(html.contains("Configuration sections"));
    assert!(html.contains("agent-form"));
    assert!(html.contains("confirm-dialog"));
    assert!(html.contains("token-dialog"));
    assert!(html.contains("convert-dialog"));

    for asset in [
        "/app.js",
        "/api.js",
        "/agents.js",
        "/workflows.js",
        "/mcp.js",
        "/permissions.js",
        "/metadata.js",
        "/metadata_format.js",
    ] {
        let response = server
            .client
            .get(format!("{}{asset}", server.base))
            .send()
            .await
            .expect("GET js asset");
        assert_eq!(response.status(), 200, "{asset}");
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string();
        assert!(
            content_type.contains("application/javascript"),
            "{asset}: {content_type}"
        );
    }

    for asset in [
        "/style.css",
        "/styles/base.css",
        "/styles/layout.css",
        "/styles/forms.css",
        "/styles/metadata.css",
        "/styles/responsive.css",
    ] {
        let response = server
            .client
            .get(format!("{}{asset}", server.base))
            .send()
            .await
            .expect("GET css asset");
        assert_eq!(response.status(), 200, "{asset}");
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string();
        assert!(content_type.contains("text/css"), "{asset}: {content_type}");
    }
}

#[tokio::test]
async fn workflow_step_whitespace_is_preserved() {
    let scratch = Scratch::new("workflow-space");
    let server = start(test_config(&scratch, None)).await;
    let steps = ["  cargo test  ", "echo a=b"];
    let saved = server
        .client
        .put(format!("{}/api/workflows/spacing", server.base))
        .json(&json!({"description": "spaces", "steps": steps}))
        .send()
        .await
        .expect("PUT workflow");
    assert_eq!(saved.status(), 200);
    let saved: serde_json::Value = saved.json().await.expect("json");
    assert_eq!(saved["steps"][0]["command"], "  cargo test  ");
    assert_eq!(saved["steps"][1]["command"], "echo a=b");
}

#[tokio::test]
async fn mcp_masked_value_without_stored_secret_is_rejected() {
    let scratch = Scratch::new("mcp-mask");
    let config = test_config(&scratch, None);
    let project_mcp = config.project_dir.join(".agents").join("mcp");
    let server = start(config).await;
    let rejected = server
        .client
        .put(format!("{}/api/mcp/fresh", server.base))
        .json(&json!({
            "command": "fresh-server",
            "env": {"DEMO_API_KEY": "***"},
            "permissions": [],
            "scope": "project"
        }))
        .send()
        .await
        .expect("PUT masked new mcp");
    assert_eq!(rejected.status(), 400);
    let body: serde_json::Value = rejected.json().await.expect("json");
    assert!(body.get("error").is_some());
    assert!(body.get("detail").is_some());
    assert!(!project_mcp.join("fresh.json").exists());
}
