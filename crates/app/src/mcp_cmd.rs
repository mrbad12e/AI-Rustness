//! `/mcp` slash-command orchestration: discover and install MCP servers from
//! the Official MCP Registry.
//!
//! Each command builds its own `reqwest::Client` (do not thread one through
//! `run_chat`'s signature) and returns `Result<String, String>` so output is
//! testable without capturing stdout. The manifest directory is resolved from
//! `chat::launch_dir()` and `home_dir()` through `mcp::InstallScope`, mirroring
//! `install_mcp()` in `src/main.rs` — the same two trees the loader reads.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chat::launch_dir;
use mcp::{
    Class, InstallScope, classify, local_name, parse_detail, parse_list, remove_manifest,
    validate_env_value, write_manifest,
};
use reqwest::Client;
use std::io::Write;

/// Re-exported so a front end that already depends on `app::mcp_cmd` can name the
/// scope without taking a dependency on `mcp` itself. `commands` carries the
/// scope as a plain `bool` for the same reason: the parser must not need the MCP
/// crate to describe what it parsed.
pub use mcp::InstallScope as Scope;

const REGISTRY_BASE: &str = "https://registry.modelcontextprotocol.io";

/// `GET {base}/v0/servers?search=<term>&version=latest&limit=20`, classify each
/// entry, and list matches labelled installable vs refused.
pub async fn mcp_search(term: &str) -> Result<String, String> {
    let trimmed = term.trim();
    if trimmed.len() < 3 {
        return Err("/mcp search: the search term must be at least 3 characters".to_string());
    }
    let client = Client::new();
    let url = format!(
        "{REGISTRY_BASE}/v0/servers?search={}&version=latest&limit=20",
        percent_encode(trimmed)
    );
    let text = fetch_text(&client, &url).await?;
    let servers = parse_list(&text).map_err(|e| format!("registry list: {e}"))?;
    if servers.is_empty() {
        return Ok(format!("No active MCP servers match '{trimmed}'."));
    }
    let mut out = String::new();
    out.push_str(&format!("Active MCP servers matching '{trimmed}':\n"));
    for server in &servers {
        let label = match classify(server) {
            Class::Installable => "installable".to_string(),
            Class::RefusedOAuth { required_env } => {
                format!("refused (OAuth: {})", required_env.join(", "))
            }
            Class::RefusedRemoteOnly => "refused (remote only — no stdio transport)".to_string(),
        };
        out.push_str(&format!("  {} — {label}\n", server.name));
    }
    Ok(out)
}

/// `GET {base}/v0/servers/{name}/versions/latest`, then print env vars
/// (name/required/secret/default/format) plus the vendor link. Labels B/C.
pub async fn mcp_inspect(name: &str) -> Result<String, String> {
    let client = Client::new();
    let url = format!(
        "{REGISTRY_BASE}/v0/servers/{}/versions/latest",
        percent_encode(name)
    );
    let text = fetch_text(&client, &url).await?;
    let server = parse_detail(&text).map_err(|e| format!("registry detail: {e}"))?;

    let mut out = String::new();
    out.push_str(&format!("Registry server: {}\n", server.name));
    out.push_str(&format!("Title: {}\n", server.title));
    out.push_str(&format!("Description: {}\n", server.description));
    out.push_str(&format!("Version: {}\n", server.version));
    if let Some(url) = &server.website_url {
        out.push_str(&format!("Website: {url}\n"));
    }
    if let Some(url) = &server.repository_url {
        out.push_str(&format!("Repository: {url}\n"));
    }
    out.push_str(&format!(
        "Classification: {}\n",
        class_label(&classify(&server))
    ));
    out.push('\n');

    let mut has_env = false;
    for pkg in &server.packages {
        for env in &pkg.environment_variables {
            if !has_env {
                out.push_str("Environment variables:\n");
                has_env = true;
            }
            let req = if env.is_required {
                "required"
            } else {
                "optional"
            };
            let secret = if env.is_secret { " (secret)" } else { "" };
            let default = match &env.default {
                Some(d) => format!(" default={d}"),
                None => String::new(),
            };
            out.push_str(&format!(
                "  {} ({}) — {}{}{}\n",
                env.name, env.format, env.description, req, secret
            ));
            if !default.is_empty() {
                out.push_str(&format!("    {default}\n"));
            }
        }
    }
    if !has_env {
        out.push_str("Environment variables: none\n");
    }
    out.push('\n');
    out.push_str("Packages:\n");
    if server.packages.is_empty() {
        out.push_str("  (none)\n");
    } else {
        for pkg in &server.packages {
            out.push_str(&format!(
                "  {} {} transport={:?}\n",
                pkg.registry_type, pkg.identifier, pkg.transport_type
            ));
        }
    }
    out.push_str("Remotes:\n");
    if server.remotes.is_empty() {
        out.push_str("  (none)\n");
    } else {
        for remote in &server.remotes {
            out.push_str(&format!("  {} {}\n", remote.r#type, remote.url));
        }
    }
    Ok(out)
}

/// Full `/mcp add` sequence: fetch, classify, prompt env, confirm, write,
/// health-check, and report. Refuses class B and C before writing anything.
///
/// `scope` chooses the tree: the project's `.agents/mcp/` by default, or the
/// user's `~/.agents/mcp/` for an install that should be visible from every
/// project. A global install with no `$HOME` fails here, before anything is
/// fetched, rather than silently writing to the project tree.
pub async fn mcp_add(name: &str, scope: InstallScope) -> Result<String, String> {
    let project = PathBuf::from(launch_dir());
    let mcp_dir = scope.dir(&project, home_dir().as_deref())?;
    let client = Client::new();
    let url = format!(
        "{REGISTRY_BASE}/v0/servers/{}/versions/latest",
        percent_encode(name)
    );
    let text = fetch_text(&client, &url).await?;
    let server = parse_detail(&text).map_err(|e| format!("registry detail: {e}"))?;
    mcp_add_with_server(&client, &mcp_dir, scope, &server).await
}

/// Inner, testable entry point: takes a parsed `RegistryServer` so offline
/// tests can exercise the refusal paths without fetching from the network.
pub(crate) async fn mcp_add_with_server(
    client: &Client,
    mcp_dir: &Path,
    scope: InstallScope,
    server: &mcp::RegistryServer,
) -> Result<String, String> {
    refuse_unless_installable(server)?;

    let local = local_name(&server.name, &[]);
    let (command, args, env_vars) = resolve_command_line(server);
    let mut env_values = BTreeMap::new();

    // Prompt for each required environment variable.
    for env in &env_vars {
        // A declared `default` satisfies the requirement without a prompt.
        let value = match &env.default {
            Some(default) => default.clone(),
            None => {
                let label = format!("{} ({}) — {}: ", env.name, env.format, env.description);
                let entered = if env.is_secret {
                    crate::prompt::prompt_secret(&label)
                } else {
                    crate::prompt::prompt_or_eof(&label)
                };
                let entered = entered.map_err(|e| e.to_string())?.ok_or_else(|| {
                    "/mcp add: input closed before all required fields were provided.".to_string()
                })?;
                if entered.trim().is_empty() {
                    return Err(format!(
                        "/mcp add: {} is required and cannot be blank; nothing was written.",
                        env.name
                    ));
                }
                entered
            }
        };
        validate_env_value(&env.name, &value, &env.format)
            .map_err(|e| format!("{e} Nothing was written."))?;
        env_values.insert(env.name.clone(), value);
    }

    // Keep the client alive for the install step's signature symmetry; the
    // health check itself spawns a child and needs no registry access.
    let _ = client;
    confirm_and_install(mcp_dir, scope, server, &local, &command, &args, env_values).await
}

/// Refuse a server this harness cannot run, before anything is written.
///
/// Split out of the install path so the refusal rules can be tested without a
/// prompt: they are the part that must never regress into writing a manifest
/// for a server that could never start.
pub(crate) fn refuse_unless_installable(server: &mcp::RegistryServer) -> Result<(), String> {
    match classify(server) {
        Class::RefusedOAuth { required_env } => Err(format!(
            "/mcp add '{}': refused — this server requires interactive OAuth \
			 environment variables the harness cannot obtain ({}). \
			 Never emulates a loopback redirect.",
            server.name,
            required_env.join(", ")
        )),
        Class::RefusedRemoteOnly => Err(format!(
            "/mcp add '{}': refused — no stdio package; only streamable-http \
			 remotes, which this harness has no transport for.",
            server.name
        )),
        Class::Installable => Ok(()),
    }
}

/// Show the confirmation screen, then write, health-check and roll back.
///
/// The confirmation lives in its own function so a test can drive the install
/// without a terminal: [`confirmation_screen`] renders the text, and
/// [`install_confirmed`] does everything after the "y".
pub(crate) async fn confirm_and_install(
    mcp_dir: &Path,
    scope: InstallScope,
    server: &mcp::RegistryServer,
    local: &str,
    command: &str,
    args: &[String],
    env_values: BTreeMap<String, String>,
) -> Result<String, String> {
    // Confirmation screen.
    let out = confirmation_screen(mcp_dir, scope, server, local, command, args, &env_values);

    print!("{out}");
    std::io::stdout().flush().map_err(|e| e.to_string())?;
    let answer = match crate::prompt::prompt_or_eof("").map_err(|e| format!("{e}"))? {
        Some(a) => a,
        None => return Err("/mcp add: input closed at confirmation.".to_string()),
    };
    if !answer.eq_ignore_ascii_case("y") {
        return Ok("/mcp add: cancelled — nothing written.".to_string());
    }

    install_confirmed(mcp_dir, scope, server, local, command, args, env_values).await
}

/// The text a user reads before anything is written.
///
/// Rendered separately from the prompt so a test can assert what the
/// confirmation discloses — the resolved command line, the target path, and the
/// plaintext-secret warning — without a terminal.
///
/// The "Target tree" line is derived from `scope` rather than spelled out. It
/// used to be the literal "project (.agents/mcp)", which was invisible while the
/// project tree was the only one that existed and would have gone on saying
/// "project" for a global install — the one line whose whole job is to tell the
/// user what is about to gain code execution.
pub(crate) fn confirmation_screen(
    mcp_dir: &Path,
    scope: InstallScope,
    server: &mcp::RegistryServer,
    local: &str,
    command: &str,
    args: &[String],
    env_values: &BTreeMap<String, String>,
) -> String {
    let command_line = command_line_display(command, args);
    let target = mcp_dir.join(format!("{local}.json"));
    let mut out = String::new();
    out.push_str("/mcp add — confirm installation\n");
    out.push_str(&format!("Registry title: {}\n", server.title));
    out.push_str(&format!("Local name: {local}\n"));
    out.push_str(&format!("Target tree: {}\n", scope_line(scope)));
    out.push_str(&format!("Target path: {}\n", target.display()));
    // The spawn line leads, because it is arbitrary code execution at connect
    // time: a surprise here must be visible before the "y".
    out.push_str(&format!("Command line: {command_line}\n"));
    out.push_str("Environment variables:\n");
    if env_values.is_empty() {
        out.push_str("  (none required)\n");
    } else {
        let mut names: Vec<&String> = env_values.keys().collect();
        names.sort();
        for name in names {
            let value = env_values.get(name).unwrap();
            let masked = if is_secret_env(server, name) {
                "••••"
            } else {
                value.as_str()
            };
            out.push_str(&format!("  {name} = {masked}\n"));
        }
    }
    if let Some(url) = &server.website_url {
        out.push_str(&format!("Vendor: {url}\n"));
    }
    out.push_str(
        "WARNING: secret values are stored in plaintext in this manifest; no vault exists.\n",
    );
    out.push_str("Proceed? (y/N): ");
    out
}

/// Everything after the "y": write the manifest, health-check it, and roll the
/// write back if the server cannot start.
pub(crate) async fn install_confirmed(
    mcp_dir: &Path,
    scope: InstallScope,
    server: &mcp::RegistryServer,
    local: &str,
    command: &str,
    args: &[String],
    env_values: BTreeMap<String, String>,
) -> Result<String, String> {
    let _ = server;
    // Write the manifest.
    write_manifest(mcp_dir, local, command, args, &env_values, true)
        .map_err(|e| format!("could not write manifest: {e}"))?;

    // Health check: spawn + initialize + tools/list.
    match health_check(local, scope.origin(), command, args, &env_values).await {
        Ok(tool_count) => Ok(format!(
            "/mcp add: '{local}' installed into the {} tree and reachable ({tool_count} tool(s)). \
			 The hub is a OnceLock with first-call-wins, so this server is NOT \
			 live in this session — restart the binary and then type @mcp:{local}.",
            scope.origin().label()
        )),
        Err(error) => {
            // A broken server must never sit in `.agents/mcp` looking installed.
            let _ = remove_manifest(mcp_dir, local);
            Err(format!(
                "/mcp add: '{local}' health check failed — manifest deleted. {error}"
            ))
        }
    }
}

/// The "Target tree" line for the confirmation screen.
///
/// One function so the wording cannot drift between the two scopes, and so a test
/// can assert on the exact text a user agrees to.
fn scope_line(scope: InstallScope) -> &'static str {
    match scope {
        InstallScope::Project => "project (.agents/mcp) — this directory only",
        InstallScope::Global => "global (~/.agents/mcp) — every project on this machine",
    }
}

/// One step of the interactive `/mcp add` conversation.
///
/// The REPL asks on stdin; a front end that owns the terminal cannot, so the
/// same decisions are exposed as steps instead of prompts.
pub enum AddStep {
    /// Ask for an environment variable's value.
    Env {
        name: String,
        format: String,
        description: String,
        secret: bool,
    },
    /// Everything the user must see before anything is written, plus the
    /// `Proceed? (y/N)` question at its end.
    Confirm { screen: String },
}

/// A `/mcp add` in progress.
///
/// All the safety rules live here — the refusal check, command-line
/// resolution, value validation, and the confirmation text — so a server the
/// REPL refuses cannot be installed by the TUI either.
pub struct AddFlow {
    target_dir: PathBuf,
    /// Which tree `target_dir` is, kept alongside it so the confirmation screen and
    /// the manifest's `Origin` are derived from one value rather than inferred from
    /// the path string.
    scope: InstallScope,
    server: mcp::RegistryServer,
    local: String,
    command: String,
    args: Vec<String>,
    env_values: BTreeMap<String, String>,
    /// Required variables with no declared default, in declaration order.
    questions: Vec<mcp::EnvVar>,
    asked: usize,
}

impl AddFlow {
    /// Fetch `name` from the registry and plan an install into the requested tree.
    pub async fn start(name: &str, scope: InstallScope) -> Result<Self, String> {
        let project = PathBuf::from(launch_dir());
        let target_dir = scope.dir(&project, home_dir().as_deref())?;
        let server = fetch_detail(name).await?;
        Self::with_server(target_dir, scope, server)
    }

    /// [`AddFlow::start`] with the registry record supplied, so the flow can be
    /// tested offline: fetching is the registry's problem, not this struct's.
    pub(crate) fn with_server(
        target_dir: PathBuf,
        scope: InstallScope,
        server: mcp::RegistryServer,
    ) -> Result<Self, String> {
        refuse_unless_installable(&server)?;
        let local = local_name(&server.name, &[]);
        let (command, args, required) = resolve_command_line(&server);
        let mut env_values = BTreeMap::new();
        let mut questions = Vec::new();
        for var in required {
            match &var.default {
                // A declared default satisfies the requirement without a prompt,
                // exactly like the REPL's prompt loop.
                Some(default) => {
                    env_values.insert(var.name.clone(), default.clone());
                }
                None => questions.push(var.clone()),
            }
        }
        Ok(Self {
            target_dir,
            scope,
            server,
            local,
            command,
            args,
            env_values,
            questions,
            asked: 0,
        })
    }

    /// What the user is being asked for now.
    pub fn step(&self) -> AddStep {
        match self.questions.get(self.asked) {
            Some(var) => AddStep::Env {
                name: var.name.clone(),
                format: var.format.clone(),
                description: var.description.clone(),
                secret: var.is_secret,
            },
            None => AddStep::Confirm {
                screen: self.confirmation(),
            },
        }
    }

    /// Records one answer. An invalid value leaves the flow on the same
    /// question, so the caller can simply ask again.
    pub fn answer(&mut self, value: &str) -> Result<(), String> {
        let Some(var) = self.questions.get(self.asked) else {
            return Err("mcp add: no environment variable is being asked for".to_string());
        };
        if value.trim().is_empty() {
            return Err(format!(
                "mcp add: {} is required and cannot be blank.",
                var.name
            ));
        }
        validate_env_value(&var.name, value, &var.format)?;
        self.env_values.insert(var.name.clone(), value.to_string());
        self.asked += 1;
        Ok(())
    }

    /// The text the user consents to — the same screen the REPL prints.
    pub fn confirmation(&self) -> String {
        confirmation_screen(
            &self.target_dir,
            self.scope,
            &self.server,
            &self.local,
            &self.command,
            &self.args,
            &self.env_values,
        )
    }

    /// Writes the manifest, health-checks it, and rolls the write back if the
    /// server cannot start.
    pub async fn install(self) -> Result<String, String> {
        install_confirmed(
            &self.target_dir,
            self.scope,
            &self.server,
            &self.local,
            &self.command,
            &self.args,
            self.env_values,
        )
        .await
    }
}

/// Fetch and parse the registry's latest detail record for `name`.
async fn fetch_detail(name: &str) -> Result<mcp::RegistryServer, String> {
    let client = Client::new();
    let url = format!(
        "{REGISTRY_BASE}/v0/servers/{}/versions/latest",
        percent_encode(name)
    );
    let text = fetch_text(&client, &url).await?;
    parse_detail(&text).map_err(|e| format!("registry detail: {e}"))
}

/// `mcp list` — list configured servers from the project and global trees.
pub fn mcp_list() -> Result<String, String> {
    mcp_list_in(&PathBuf::from(launch_dir()), home_dir().as_deref())
}

/// [`mcp_list`] with the trees supplied, so a test never reads the real `$HOME`.
pub(crate) fn mcp_list_in(project: &Path, home: Option<&Path>) -> Result<String, String> {
    let loaded = mcp::load(project, home);
    if loaded.servers.is_empty() && loaded.warnings.is_empty() {
        return Ok(format!(
            "No MCP servers configured.\nLooked in:\n  {}\n  {}\n\
			 Add one with /mcp add <registry-name>.",
            project.join(".agents").join("mcp").display(),
            home.map(|h| h.join(".agents").join("mcp").display().to_string())
                .unwrap_or_else(|| "$HOME/.agents/mcp (HOME unset)".to_string()),
        ));
    }
    let mut out = String::new();
    out.push_str("Configured MCP servers:\n");
    for (name, config) in &loaded.servers {
        out.push_str(&format!(
            "  {} [{}]: {}\n    {}\n",
            name,
            config.origin.label(),
            config.command_line(),
            config.source.display()
        ));
    }
    for warning in &loaded.warnings {
        out.push_str(&format!("! {warning}\n"));
    }
    Ok(out)
}

/// `mcp remove <name>` — delete a manifest from the project tree, else the
/// global tree.
pub fn mcp_remove(name: &str) -> Result<String, String> {
    mcp_remove_in(&PathBuf::from(launch_dir()), home_dir().as_deref(), name)
}

/// [`mcp_remove`] with the trees supplied, so a test stays hermetic.
pub(crate) fn mcp_remove_in(
    project: &Path,
    home: Option<&Path>,
    name: &str,
) -> Result<String, String> {
    let project_dir = project.join(".agents").join("mcp");
    let global_dir = home
        .map(|h| h.join(".agents").join("mcp"))
        .unwrap_or_else(|| PathBuf::from(".agents/mcp"));

    // Project first: it is the tree the user is most likely editing.
    if project_dir.join(format!("{name}.json")).is_file() {
        remove_manifest(&project_dir, name)?;
        return Ok(format!("Removed project manifest '{name}'."));
    }
    if global_dir.join(format!("{name}.json")).is_file() {
        remove_manifest(&global_dir, name)?;
        return Ok(format!("Removed global manifest '{name}'."));
    }
    Err(format!(
        "no manifest named '{name}' in {} or {}",
        project_dir.display(),
        global_dir.display()
    ))
}

/// Resolve the command line from the chosen package: runtimeHint (else npx for
/// npm / uvx for pypi) + identifier + @version for npm, then positional
/// runtimeArguments/packageArguments.
pub(crate) fn resolve_command_line(
    server: &mcp::RegistryServer,
) -> (String, Vec<String>, Vec<&mcp::EnvVar>) {
    // Pick the first stdio package.
    let pkg = server
        .packages
        .iter()
        .find(|p| p.transport_type.as_deref() == Some("stdio"))
        .expect("installable server has a stdio package");

    let runtime = pkg
        .runtime_hint
        .as_deref()
        .unwrap_or_else(|| match pkg.registry_type.as_str() {
            "npm" => "npx",
            "pypi" => "uvx",
            _ => "npx",
        });

    let mut args: Vec<String> = Vec::new();
    // npm pins a version with `identifier@version` as ONE argument. Pushing
    // `@{version}` as a second argv entry made `npx` read it as a second package
    // spec: `npx @scope/server@1.0.0 @1.0.0`, which installs `@1.0.0` on a
    // registry entry that omits the scope from `identifier`. This is why the
    // health check exists — it turns that into an ERROR instead of a server that
    // dies at `@mcp:<name>` time.
    match pkg.registry_type.as_str() {
        "npm" => match &pkg.version {
            Some(version) => args.push(format!("{}@{version}", pkg.identifier)),
            None => args.push(pkg.identifier.clone()),
        },
        _ => args.push(pkg.identifier.clone()),
    }
    args.extend(pkg.runtime_arguments.iter().cloned());
    args.extend(pkg.package_arguments.iter().cloned());

    let required: Vec<&mcp::EnvVar> = pkg
        .environment_variables
        .iter()
        .filter(|e| e.is_required)
        .collect();

    (runtime.to_string(), args, required)
}

/// Build a display string for command + args.
fn command_line_display(command: &str, args: &[String]) -> String {
    let mut line = command.to_string();
    for arg in args {
        line.push(' ');
        if arg.contains(char::is_whitespace) {
            line.push_str(&format!("\"{arg}\""));
        } else {
            line.push_str(arg);
        }
    }
    line
}

/// Whether an env var is secret, based on the server's package declarations.
fn is_secret_env(server: &mcp::RegistryServer, name: &str) -> bool {
    server
        .packages
        .iter()
        .flat_map(|p| &p.environment_variables)
        .any(|e| e.name == name && e.is_secret)
}

/// Spawn the server, run the real handshake, count its tools, and always shut
/// the child down.
///
/// This goes through [`mcp::McpServer::connect`] rather than a hand-rolled
/// child: that is the same code path `@mcp:<name>` uses at runtime, so the
/// health check proves the manifest actually works instead of proving a
/// parallel implementation works. It also means the env allowlist, the
/// `initialize` handshake and the timeout all come from `crates/mcp` instead of
/// being restated here.
///
/// The child is killed on every exit path. A leaked stdio server outlives the
/// harness, and its read loop parks a task forever.
async fn health_check(
    name: &str,
    origin: mcp::Origin,
    command: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
) -> Result<usize, String> {
    let config = mcp::McpServerConfig {
        name: name.to_string(),
        command: command.to_string(),
        args: args.to_vec(),
        env: env.clone(),
        permissions: Vec::new(),
        origin,
        source: PathBuf::from("<health-check>"),
    };

    let mut server = mcp::McpServer::connect(&config).await?;

    // `tools_list` on the whole server, so pagination is the crate's problem.
    // The server is dropped at the end of this fn, and `kill_on_drop` takes the
    // child down with it.
    let tools = server.tools_list().await?;
    Ok(tools.len())
}

fn home_dir() -> Option<PathBuf> {
    std::env::var("HOME").ok().map(PathBuf::from)
}

fn class_label(class: &Class) -> &'static str {
    match class {
        Class::Installable => "installable",
        Class::RefusedOAuth { .. } => "refused (OAuth)",
        Class::RefusedRemoteOnly => "refused (remote only)",
    }
}

/// Fetch text from a URL, returning the body or an error string.
async fn fetch_text(client: &Client, url: &str) -> Result<String, String> {
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("network error: {e}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("registry returned {status} for {url}"));
    }
    response
        .text()
        .await
        .map_err(|e| format!("failed to read response body: {e}"))
}

/// Percent-encode a single path segment for the registry detail URL.
fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for byte in s.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char);
            }
            b'/' => out.push_str("%2F"),
            _ => out.push_str(&format!("{byte:02X}")),
        }
    }
    out
}
