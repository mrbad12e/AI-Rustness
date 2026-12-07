//! Tests for `src/mcp_cmd.rs`: the classification refusals, the manifest
//! listing/removal wrappers, and the `/mcp add` install path driven end to end
//! against a scripted stdio server.
//!
//! Hermetic. No network: nothing here calls the registry, and the health check
//! talks to a `python3` script written into a temp dir. The `HOME`-dependent
//! entry points take their trees as parameters (`mcp_list_in`/`mcp_remove_in`)
//! so no test can touch the real `~/.agents`.

use mcp::{Class, EnvVar, Package, RegistryServer, Remote};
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

#[test]
fn class_b_refusal_errors_and_writes_nothing() {
	let dir = temp_dir("class-b");
	let mcp_dir = dir.path.join(".agents").join("mcp");
	std::fs::create_dir_all(&mcp_dir).unwrap();

	let server = server(
		vec![stdio_package(vec![env_var(
			"OAUTH_CLIENT_ID",
			true,
			true,
			"string",
		)])],
		vec![],
	);
	assert!(matches!(
		mcp::classify(&server),
		Class::RefusedOAuth { .. }
	));

	let error = run_add(&mcp_dir, &server).unwrap_err();
	assert!(error.contains("refused"), "{error}");
	assert!(error.contains("OAUTH_CLIENT_ID"), "{error}");
	assert!(std::fs::read_dir(&mcp_dir).unwrap().next().is_none(), "nothing written");
}

#[test]
fn class_c_refusal_errors_and_writes_nothing() {
	let dir = temp_dir("class-c");
	let mcp_dir = dir.path.join(".agents").join("mcp");
	std::fs::create_dir_all(&mcp_dir).unwrap();

	let server = server(
		vec![],
		vec![Remote {
			r#type: "streamable-http".to_string(),
			url: "https://example.com/mcp".to_string(),
			headers: vec![],
		}],
	);
	assert_eq!(mcp::classify(&server), Class::RefusedRemoteOnly);

	let error = run_add(&mcp_dir, &server).unwrap_err();
	assert!(error.contains("refused"), "{error}");
	assert!(error.contains("streamable-http"), "{error}");
	assert!(std::fs::read_dir(&mcp_dir).unwrap().next().is_none(), "nothing written");
}

// ---------------------------------------------------------- add flow ----

/// The TUI drives `/mcp add` through these steps instead of stdin: only a
/// required variable with no declared default is asked for, and a default is
/// filled in silently (the REPL does the same in its prompt loop).
#[test]
fn add_flow_asks_only_for_required_vars_without_defaults() {
	let dir = temp_dir("flow-env");
	let mut defaulted = env_var("WITH_DEFAULT", true, false, "string");
	defaulted.default = Some("preset".to_string());
	let mut pkg = stdio_package(vec![env_var("NEEDED", true, true, "string")]);
	pkg.runtime_hint = Some("npx".to_string());
	pkg.environment_variables.push(defaulted);
	pkg.environment_variables
		.push(env_var("OPTIONAL", false, false, "string"));
	let server = server(vec![pkg], vec![]);

	let mut flow = AddFlow::with_server(dir.path.join(".agents/mcp"), server).unwrap();
	match flow.step() {
		AddStep::Env { name, secret, .. } => {
			assert_eq!(name, "NEEDED");
			assert!(secret);
		}
		AddStep::Confirm { .. } => panic!("the required variable must be asked for first"),
	}

	flow.answer("hello").unwrap();
	let screen = match flow.step() {
		AddStep::Confirm { screen } => screen,
		AddStep::Env { name, .. } => panic!("unexpected extra question: {name}"),
	};
	assert!(screen.contains("NEEDED = ••••"), "secret must be masked: {screen}");
	assert!(screen.contains("WITH_DEFAULT = preset"), "{screen}");
	assert!(!screen.contains("OPTIONAL"), "{screen}");
	assert!(screen.contains("Proceed? (y/N)"), "{screen}");
	assert_eq!(
		flow.answer("again").unwrap_err(),
		"mcp add: no environment variable is being asked for"
	);
}

#[test]
fn add_flow_keeps_the_question_on_an_invalid_value() {
	let dir = temp_dir("flow-invalid");
	let mut pkg = stdio_package(vec![env_var("NEEDED", true, false, "string")]);
	pkg.runtime_hint = Some("npx".to_string());
	let server = server(vec![pkg], vec![]);
	let mut flow = AddFlow::with_server(dir.path.join(".agents/mcp"), server).unwrap();

	let error = flow.answer("   ").unwrap_err();
	assert!(error.contains("NEEDED"), "{error}");
	assert!(
		matches!(flow.step(), AddStep::Env { .. }),
		"a blank answer must not advance the flow"
	);
}

/// The refusal is the whole point of sharing this code with the REPL: an OAuth
/// server must be rejected before any question is asked.
#[test]
fn add_flow_refuses_an_oauth_server_before_asking_anything() {
	let dir = temp_dir("flow-refuse");
	let server = server(
		vec![stdio_package(vec![env_var(
			"OAUTH_CLIENT_ID",
			true,
			true,
			"string",
		)])],
		vec![],
	);
	let error = AddFlow::with_server(dir.path.join(".agents/mcp"), server)
		.err()
		.expect("an OAuth server must be refused");
	assert!(error.contains("refused"), "{error}");
}

/// The flow's last step is the REPL's install path, so a yes writes and
/// health-checks the manifest, and a failed check still rolls it back.
#[test]
fn add_flow_installs_after_confirmation() {
	let dir = temp_dir("flow-install");
	let mcp_dir = dir.path.join(".agents").join("mcp");
	let script = write_script(&dir, FAKE_SERVER);

	let mut pkg = stdio_package(vec![]);
	pkg.registry_type = "pypi".to_string();
	pkg.runtime_hint = Some("python3".to_string());
	pkg.identifier = script.display().to_string();
	pkg.version = None;
	let server = server(vec![pkg], vec![]);

	let flow = AddFlow::with_server(mcp_dir.clone(), server).unwrap();
	assert!(matches!(flow.step(), AddStep::Confirm { .. }));
	let runtime = tokio::runtime::Runtime::new().unwrap();
	let report = runtime.block_on(flow.install()).expect("install");
	assert!(report.contains("2 tool(s)"), "{report}");
	assert!(mcp_dir.join("mcp-filesystem.json").is_file());
}

// ------------------------------------------------------- install / list ----

/// The whole `/mcp add` path, minus the network: an installable server whose
/// manifest is written, health-checked against a real child process, and then
/// visible to `mcp_list_in` with the command line the registry implied.
#[test]
fn install_writes_a_manifest_the_loader_can_read() {
	let dir = temp_dir("install");
	let mcp_dir = dir.path.join(".agents").join("mcp");
	let script = write_script(&dir, FAKE_SERVER);

	// A python3 package with no required env vars, so no prompt is needed.
	let mut pkg = stdio_package(vec![]);
	pkg.registry_type = "pypi".to_string();
	pkg.runtime_hint = Some("python3".to_string());
	pkg.identifier = script.display().to_string();
	pkg.version = None;
	let server = server(vec![pkg], vec![]);

	let report = install(&mcp_dir, &server, "mcp-filesystem").expect("install should succeed");
	assert!(report.contains("2 tool(s)"), "{report}");
	assert!(
		report.contains("restart"),
		"must say a restart is needed: {report}"
	);

	// The name came from the registry name, and the loader reads it back.
	let loaded = mcp::load(&dir.path, None);
	assert_eq!(loaded.servers.len(), 1, "warnings: {:?}", loaded.warnings);
	let config = &loaded.servers["mcp-filesystem"];
	assert_eq!(config.command, "python3");
	assert_eq!(config.args[0], script.display().to_string());

	// And `/mcp list` sees it in the project tree.
	let listing = mcp_list_in(&dir.path, None).unwrap();
	assert!(listing.contains("mcp-filesystem"), "{listing}");
	assert!(listing.contains("project"), "{listing}");
}

/// A server that cannot start must leave NO manifest behind: the rollback is
/// the whole reason the health check is not merely advisory.
#[test]
fn failed_health_check_deletes_the_manifest() {
	let dir = temp_dir("rollback");
	let mcp_dir = dir.path.join(".agents").join("mcp");

	let mut pkg = stdio_package(vec![]);
	pkg.registry_type = "pypi".to_string();
	pkg.runtime_hint = Some("true".to_string()); // exits immediately
	pkg.identifier = "does-not-matter".to_string();
	pkg.version = None;
	let server = server(vec![pkg], vec![]);

	let error = install(&mcp_dir, &server, "mcp-filesystem").unwrap_err();
	assert!(error.contains("health check failed"), "{error}");
	assert!(error.contains("deleted"), "{error}");
	assert!(
		!mcp_dir.join("mcp-filesystem.json").is_file(),
		"the manifest must be rolled back"
	);
	assert_eq!(mcp::load(&dir.path, None).servers.len(), 0);
}

/// The confirmation must disclose the three things a user needs to consent to
/// arbitrary code execution: the exact spawn line, the target path, and the
/// plaintext-secret warning — with secret values masked.
#[test]
fn confirmation_screen_discloses_command_path_and_warns_about_secrets() {
	let dir = temp_dir("confirm");
	let mcp_dir = dir.path.join(".agents").join("mcp");

	let mut pkg = stdio_package(vec![env_var("API_KEY", true, true, "string")]);
	pkg.runtime_hint = Some("npx".to_string());
	let server = server(vec![pkg], vec![]);

	let mut env = std::collections::BTreeMap::new();
	env.insert("API_KEY".to_string(), "super-secret-value".to_string());

	let text = crate::mcp_cmd::confirmation_screen(
		&mcp_dir, &server, "my-server", "npx", &["@scope/server@1.2.3".to_string()], &env,
	);
	assert!(text.contains("npx @scope/server@1.2.3"), "spawn line: {text}");
	assert!(text.contains("my-server.json"), "target path: {text}");
	assert!(text.contains("plaintext"), "the secret warning: {text}");
	assert!(
		!text.contains("super-secret-value"),
		"the secret value must be masked: {text}"
	);
	assert!(text.contains("••••"), "masked placeholder: {text}");
}

#[test]
fn list_reports_the_directories_it_looked_in_when_empty() {
	let dir = temp_dir("empty-list");
	let out = mcp_list_in(&dir.path, None).unwrap();
	assert!(out.contains("No MCP servers configured"), "{out}");
	assert!(out.contains(".agents"), "should name the paths: {out}");
	assert!(out.contains("/mcp add"), "should say how to add one: {out}");
}

#[test]
fn remove_reports_which_tree_it_deleted_from() {
	let dir = temp_dir("remove");
	let mcp_dir = dir.path.join(".agents").join("mcp");
	std::fs::create_dir_all(&mcp_dir).unwrap();
	std::fs::write(
		mcp_dir.join("fm.json"),
		r#"{"command":"python3","args":[]}"#,
	)
	.unwrap();

	let out = mcp_remove_in(&dir.path, None, "fm").unwrap();
	assert!(out.contains("project"), "{out}");
	assert!(!mcp_dir.join("fm.json").is_file());

	let error = mcp_remove_in(&dir.path, None, "fm").unwrap_err();
	assert!(error.contains("no manifest named 'fm'"), "{error}");
}

// -------------------------------------------------------------- helpers ----

fn run_add(mcp_dir: &Path, server: &RegistryServer) -> Result<String, String> {
	let runtime = tokio::runtime::Runtime::new().unwrap();
	let client = reqwest::Client::new();
	runtime.block_on(mcp_add_with_server(&client, mcp_dir, server))
}

/// Drive the post-confirmation install path directly: the refusals and the
/// write/health-check/rollback logic, with no terminal in the way.
fn install(mcp_dir: &Path, server: &RegistryServer, local: &str) -> Result<String, String> {
	let (command, args, _) = crate::mcp_cmd::resolve_command_line(server);
	let runtime = tokio::runtime::Runtime::new().unwrap();
	runtime.block_on(crate::mcp_cmd::install_confirmed(
		mcp_dir,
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