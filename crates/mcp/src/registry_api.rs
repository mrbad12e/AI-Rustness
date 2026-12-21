//! Pure parsing of the Official MCP Registry (v0) responses plus the
//! installability classification. No network, no HTTP crate: the binary fetches
//! the JSON and hands `&str` to these functions, which keeps `crates/mcp`
//! dependency-light and this module testable offline with captured fixtures.

/// One registry entry as the list/detail endpoints return it.
#[derive(Debug, Clone)]
pub struct RegistryServer {
    pub name: String,
    pub title: String,
    pub description: String,
    pub version: String,
    pub website_url: Option<String>,
    pub repository_url: Option<String>,
    pub packages: Vec<Package>,
    pub remotes: Vec<Remote>,
}

/// One `packages[]` entry.
#[derive(Debug, Clone)]
pub struct Package {
    pub registry_type: String,
    pub identifier: String,
    pub version: Option<String>,
    pub runtime_hint: Option<String>,
    pub transport_type: Option<String>,
    pub runtime_arguments: Vec<String>,
    pub package_arguments: Vec<String>,
    pub environment_variables: Vec<EnvVar>,
}

/// One `environmentVariables[]` entry.
#[derive(Debug, Clone)]
pub struct EnvVar {
    pub name: String,
    pub description: String,
    pub is_required: bool,
    pub is_secret: bool,
    pub default: Option<String>,
    pub format: String,
}

/// One `remotes[]` entry.
#[derive(Debug, Clone)]
pub struct Remote {
    pub r#type: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
}

/// Classification of whether a registry server can be installed by this
/// harness, which is stdio-only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Class {
    /// Installable: at least one package carries `transport.type == "stdio"`.
    Installable,
    /// Refused class B: stdio package exists but requires interactive OAuth
    /// files the child process handles; lists the exact required env var names.
    RefusedOAuth { required_env: Vec<String> },
    /// Refused class C: no stdio package, only `remotes[]` (streamable-http),
    /// which this harness has no transport for.
    RefusedRemoteOnly,
}

/// Parse a registry list response body into typed entries, filtering out
/// anything whose `status` is not `"active"`.
///
/// The live `/v0/servers` endpoint answers `{"metadata": …, "servers": […]}`;
/// older captures (and the `limit`-only form) are a bare array. Both are
/// accepted because a parser that insists on the old shape made `/mcp search`
/// fail outright against the current registry.
pub fn parse_list(json: &str) -> Result<Vec<RegistryServer>, String> {
    let value: serde_json::Value = serde_json::from_str(json)
        .map_err(|error| format!("registry list is not valid JSON: {error}"))?;

    let items = match &value {
        serde_json::Value::Array(items) => items,
        serde_json::Value::Object(obj) => match obj.get("servers") {
            Some(serde_json::Value::Array(items)) => items,
            Some(other) => {
                return Err(format!(
                    "registry list 'servers' is expected to be an array, found {}",
                    json_kind(other)
                ));
            }
            None => return Err("registry list response has no 'servers' array".to_string()),
        },
        other => {
            return Err(format!(
                "registry list expected an array or a 'servers' object, found {}",
                json_kind(other)
            ));
        }
    };

    let mut servers = Vec::new();
    for item in items {
        let server = match item.get("server") {
            Some(server) => server,
            None => continue,
        };
        let meta = item.get("_meta").and_then(|m| m.as_object());
        let official = meta
            .and_then(|m| m.get("io.modelcontextprotocol.registry/official"))
            .and_then(|o| o.as_object());
        let status = official
            .and_then(|o| o.get("status"))
            .and_then(|s| s.as_str());
        if status != Some("active") {
            continue;
        }
        let server = parse_server(server)?;
        servers.push(server);
    }
    Ok(servers)
}

/// Parse a detail response body into one typed entry.
pub fn parse_detail(json: &str) -> Result<RegistryServer, String> {
    let value: serde_json::Value = serde_json::from_str(json)
        .map_err(|error| format!("registry detail is not valid JSON: {error}"))?;

    let server = match &value {
        serde_json::Value::Object(obj) => obj
            .get("server")
            .ok_or_else(|| "registry detail response has no 'server' field".to_string())?,
        other => {
            return Err(format!(
                "registry detail expected a JSON object, found {}",
                json_kind(other)
            ));
        }
    };
    parse_server(server)
}

/// The JSON type of a value, so an error names the shape without pasting a
/// multi-kilobyte response body into the transcript.
fn json_kind(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "a boolean",
        serde_json::Value::Number(_) => "a number",
        serde_json::Value::String(_) => "a string",
        serde_json::Value::Array(_) => "an array",
        serde_json::Value::Object(_) => "an object",
    }
}

fn parse_server(value: &serde_json::Value) -> Result<RegistryServer, String> {
    let obj = value
        .as_object()
        .ok_or_else(|| "registry 'server' is not a JSON object".to_string())?;

    let name = obj
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "registry server has no 'name'".to_string())
        .map(str::to_string)?;
    let title = obj
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let description = obj
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let version = obj
        .get("version")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let website_url = obj
        .get("websiteUrl")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let repository_url = obj
        .get("repository")
        .and_then(|v| v.get("url"))
        .and_then(|v| v.as_str())
        .map(str::to_string);

    let mut packages = Vec::new();
    if let Some(pkgs) = obj.get("packages").and_then(|v| v.as_array()) {
        for pkg in pkgs {
            packages.push(parse_package(pkg)?);
        }
    }
    let mut remotes = Vec::new();
    if let Some(rms) = obj.get("remotes").and_then(|v| v.as_array()) {
        for rm in rms {
            remotes.push(parse_remote(rm)?);
        }
    }

    Ok(RegistryServer {
        name,
        title,
        description,
        version,
        website_url,
        repository_url,
        packages,
        remotes,
    })
}

fn parse_package(value: &serde_json::Value) -> Result<Package, String> {
    let obj = value
        .as_object()
        .ok_or_else(|| "registry package is not a JSON object".to_string())?;

    let registry_type = obj
        .get("registryType")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let identifier = obj
        .get("identifier")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let version = obj
        .get("version")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let runtime_hint = obj
        .get("runtimeHint")
        .and_then(|v| v.as_str())
        .map(str::to_string);

    let transport_type = obj
        .get("transport")
        .and_then(|v| v.get("type"))
        .and_then(|v| v.as_str())
        .map(str::to_string);

    let runtime_arguments = obj
        .get("runtimeArguments")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    let package_arguments = obj
        .get("packageArguments")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    let mut environment_variables = Vec::new();
    if let Some(envs) = obj.get("environmentVariables").and_then(|v| v.as_array()) {
        for env in envs {
            environment_variables.push(parse_env_var(env)?);
        }
    }

    Ok(Package {
        registry_type,
        identifier,
        version,
        runtime_hint,
        transport_type,
        runtime_arguments,
        package_arguments,
        environment_variables,
    })
}

fn parse_env_var(value: &serde_json::Value) -> Result<EnvVar, String> {
    let obj = value
        .as_object()
        .ok_or_else(|| "environment variable is not a JSON object".to_string())?;

    let name = obj
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "environment variable has no 'name'".to_string())
        .map(str::to_string)?;
    let description = obj
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let is_required = obj
        .get("isRequired")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let is_secret = obj
        .get("isSecret")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let default = obj
        .get("default")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let format = obj
        .get("format")
        .and_then(|v| v.as_str())
        .unwrap_or("string")
        .to_string();

    Ok(EnvVar {
        name,
        description,
        is_required,
        is_secret,
        default,
        format,
    })
}

fn parse_remote(value: &serde_json::Value) -> Result<Remote, String> {
    let obj = value
        .as_object()
        .ok_or_else(|| "registry remote is not a JSON object".to_string())?;

    let r#type = obj
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let url = obj
        .get("url")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "registry remote has no 'url'".to_string())
        .map(str::to_string)?;

    let mut headers = Vec::new();
    if let Some(hdrs) = obj.get("headers").and_then(|v| v.as_array()) {
        for hdr in hdrs {
            let hobj = hdr
                .as_object()
                .ok_or_else(|| "header is not a JSON object")?;
            let k = hobj
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let v = hobj
                .get("value")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            headers.push((k, v));
        }
    }

    Ok(Remote {
        r#type,
        url,
        headers,
    })
}

/// Classify a registry server per the harness's installability policy.
pub fn classify(server: &RegistryServer) -> Class {
    let has_stdio = server
        .packages
        .iter()
        .any(|pkg| pkg.transport_type.as_deref() == Some("stdio"));

    if !has_stdio {
        if server.packages.is_empty() && !server.remotes.is_empty() {
            return Class::RefusedRemoteOnly;
        }
        return Class::RefusedRemoteOnly;
    }

    let oauth_env: Vec<String> = server
        .packages
        .iter()
        .flat_map(|pkg| &pkg.environment_variables)
        .filter(|env| env.is_required && looks_like_oauth(env))
        .map(|env| env.name.clone())
        .collect();

    if !oauth_env.is_empty() {
        return Class::RefusedOAuth {
            required_env: oauth_env,
        };
    }

    Class::Installable
}

/// Heuristic: an env var whose name or description suggests interactive OAuth
/// files the child must obtain itself (browser redirect / consent), which this
/// harness never emulates.
fn looks_like_oauth(env: &EnvVar) -> bool {
    let name = env.name.to_ascii_uppercase();
    if name.contains("OAUTH") || name.contains("CREDENTIALS") {
        return true;
    }
    let desc = env.description.to_ascii_lowercase();
    desc.contains("browser")
        || desc.contains("redirect")
        || desc.contains("consent")
        || desc.contains("oauth")
}

/// Map a registry name (e.g. `io.github.Digital-Confirmed/mcp-filesystem`) to
/// a usable local manifest name: segment after the last `/`, lowercase, replace
/// only chars outside `[a-z0-9._-]` with `_`, truncate to 64, then on collision
/// append `-2`, `-3`… keeping <= 64.
pub fn local_name(registry_name: &str, existing: &[String]) -> String {
    let base = registry_name
        .rsplit_once('/')
        .map(|(_, after)| after)
        .unwrap_or(registry_name);

    let mut cleaned: String = base
        .chars()
        .map(|ch| {
            if ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '-' | '_') {
                ch
            } else if ch.is_ascii_uppercase() {
                ch.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();

    if cleaned.is_empty() {
        cleaned = "mcp".to_string();
    }

    if cleaned.len() > 64 {
        cleaned.truncate(64);
    }

    if !existing.iter().any(|name| *name == cleaned) {
        return cleaned;
    }

    let mut suffix = 2u64;
    loop {
        let candidate = format!("{cleaned}-{suffix}");
        let truncated = if candidate.len() > 64 {
            let keep = 64usize.saturating_sub(candidate.len() - cleaned.len());
            format!("{}{suffix}", &cleaned[..keep])
        } else {
            candidate.clone()
        };
        if !existing.iter().any(|name| *name == truncated) {
            return truncated;
        }
        suffix += 1;
    }
}
