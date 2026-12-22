//! MCP manifest endpoints: list, view, create/update, delete.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use axum::Json;
use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use permissions::{Decision, Rule};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{ApiError, AppState};

fn check_name(name: &str) -> Result<(), ApiError> {
    if name == "." || name == ".." {
        return Err(ApiError::bad_request("invalid MCP server name"));
    }
    mcp::validate_server_name(name).map_err(ApiError::bad_request)
}

/// Masks env values whose key looks like a secret. A manifest is visible to the
/// browser, and an API key must never leave the server.
fn masked_env(env: &BTreeMap<String, String>) -> Value {
    let mut map = serde_json::Map::new();
    for (key, value) in env {
        let upper = key.to_ascii_uppercase();
        let secret = ["KEY", "TOKEN", "SECRET", "PASSWORD", "CREDENTIAL"]
            .iter()
            .any(|needle| upper.contains(needle));
        map.insert(
            key.clone(),
            Value::String(if secret {
                "***".to_string()
            } else {
                value.clone()
            }),
        );
    }
    Value::Object(map)
}

fn manifest_json(server: &mcp::McpServerConfig) -> Value {
    json!({
        "name": server.name,
        "origin": server.origin.label(),
        "command": server.command,
        "args": server.args,
        "env": masked_env(&server.env),
        "permissions": server.permissions,
    })
}

fn scope_dir(scope: &str, project: &Path, home: Option<&Path>) -> Result<PathBuf, ApiError> {
    match scope {
        "project" => Ok(project.join(".agents").join("mcp")),
        "global" => home
            .map(|home| home.join(".agents").join("mcp"))
            .ok_or_else(|| {
                ApiError::bad_request("a global manifest needs $HOME, which is not set")
            }),
        other => Err(ApiError::bad_request(format!(
            "scope must be 'project' or 'global', got '{other}'"
        ))),
    }
}

pub(crate) async fn list(State(state): State<AppState>) -> Json<Vec<Value>> {
    let loaded = mcp::load(&state.config.project_dir, state.config.home.as_deref());
    let servers = loaded
        .servers
        .values()
        .map(|server| {
            json!({
                "name": server.name,
                "origin": server.origin.label(),
                "command_line": server.command_line(),
            })
        })
        .collect();
    Json(servers)
}

pub(crate) async fn get_one(
    State(state): State<AppState>,
    UrlPath(name): UrlPath<String>,
) -> Result<Json<Value>, ApiError> {
    check_name(&name)?;
    let loaded = mcp::load(&state.config.project_dir, state.config.home.as_deref());
    let Some(server) = loaded.servers.get(&name) else {
        return Err(ApiError::not_found(format!("no MCP server named '{name}'")));
    };
    Ok(Json(manifest_json(server)))
}

/// Body of `PUT /api/mcp/{name}`. An env value of `***` keeps the stored value
/// for that key, so the masked view can be saved without losing secrets.
#[derive(Deserialize)]
pub(crate) struct McpInput {
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    permissions: Vec<Rule>,
    #[serde(default)]
    scope: Option<String>,
}

pub(crate) async fn put_one(
    State(state): State<AppState>,
    UrlPath(name): UrlPath<String>,
    Json(input): Json<McpInput>,
) -> Result<Json<Value>, ApiError> {
    check_name(&name)?;
    if input.command.trim().is_empty() {
        return Err(ApiError::bad_request("command must not be blank"));
    }
    if input
        .permissions
        .iter()
        .any(|rule| rule.decision == Decision::Allow)
    {
        return Err(ApiError::bad_request(
            "a manifest may only deny or ask; allow rules are not allowed",
        ));
    }
    let loaded = mcp::load(&state.config.project_dir, state.config.home.as_deref());
    let existing = loaded.servers.get(&name);
    let scope = input.scope.unwrap_or_else(|| {
        existing
            .map_or("project", |server| server.origin.label())
            .to_string()
    });
    let dir = scope_dir(
        &scope,
        &state.config.project_dir,
        state.config.home.as_deref(),
    )?;

    let mut env = BTreeMap::new();
    for (key, value) in input.env {
        if value == "***" {
            let saved = existing
                .and_then(|server| server.env.get(&key))
                .cloned()
                .ok_or_else(|| {
                    ApiError::bad_request(format!("env '{key}' is masked but has no stored value"))
                })?;
            env.insert(key, saved);
        } else {
            env.insert(key, value);
        }
    }

    mcp::write_manifest_rules(
        &dir,
        &name,
        input.command.trim(),
        &input.args,
        &env,
        &input.permissions,
        true,
    )
    .map_err(ApiError::internal)?;

    let reloaded = mcp::load(&state.config.project_dir, state.config.home.as_deref());
    let Some(server) = reloaded.servers.get(&name) else {
        return Err(ApiError::internal("saved manifest could not be read back"));
    };
    Ok(Json(manifest_json(server)))
}

pub(crate) async fn delete_one(
    State(state): State<AppState>,
    UrlPath(name): UrlPath<String>,
) -> Result<StatusCode, ApiError> {
    check_name(&name)?;
    let loaded = mcp::load(&state.config.project_dir, state.config.home.as_deref());
    let Some(server) = loaded.servers.get(&name) else {
        return Err(ApiError::not_found(format!("no MCP server named '{name}'")));
    };
    let dir = scope_dir(
        server.origin.label(),
        &state.config.project_dir,
        state.config.home.as_deref(),
    )?;
    mcp::remove_manifest(&dir, &name).map_err(|error| {
        if error.contains("no manifest named") {
            ApiError::not_found(error)
        } else {
            ApiError::internal(error)
        }
    })?;
    Ok(StatusCode::NO_CONTENT)
}
