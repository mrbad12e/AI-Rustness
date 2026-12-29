//! Agent endpoints: list, view, create/update, delete.

use agents::{Agent, validate_name};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use chat_protocol::ThinkingEffort;
use permissions::Rule;
use serde::{Deserialize, Serialize};

use crate::{ApiError, AppState};

#[derive(Serialize)]
pub(crate) struct AgentSummary {
    name: String,
    description: String,
}

/// The body of `PUT /api/agents/{name}`. Timestamps are server-owned, so they
/// are not accepted from the browser.
#[derive(Deserialize)]
pub(crate) struct AgentInput {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: String,
    #[serde(default)]
    system_prompt: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    fallbacks: Option<Vec<agents::AgentFallback>>,
    #[serde(default)]
    permissions: Vec<Rule>,
    #[serde(default)]
    thinking: Option<bool>,
    #[serde(default)]
    effort: Option<String>,
}

fn now_timestamp() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs().to_string())
        .unwrap_or_else(|_| "0".to_string())
}

fn check_name(name: &str) -> Result<(), ApiError> {
    validate_name(name).map_err(|error| ApiError::bad_request(format!("{error:#}")))
}

pub(crate) async fn list(
    State(state): State<AppState>,
) -> Result<Json<Vec<AgentSummary>>, ApiError> {
    let agents = state
        .config
        .agents
        .list()
        .map_err(|error| ApiError::internal(format!("{error:#}")))?;
    Ok(Json(
        agents
            .into_iter()
            .map(|agent| AgentSummary {
                name: agent.name,
                description: agent.description,
            })
            .collect(),
    ))
}

pub(crate) async fn get_one(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<Agent>, ApiError> {
    check_name(&name)?;
    match state.config.agents.get(&name) {
        Ok(Some(agent)) => Ok(Json(agent)),
        Ok(None) => Err(ApiError::not_found(format!("no agent named '{name}'"))),
        Err(error) => Err(ApiError::internal(format!("{error:#}"))),
    }
}

pub(crate) async fn put_one(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(input): Json<AgentInput>,
) -> Result<Json<Agent>, ApiError> {
    check_name(&name)?;
    if let Some(body_name) = &input.name
        && body_name != &name
    {
        return Err(ApiError::bad_request(
            "agent name in the body does not match the URL",
        ));
    }
    // Keep the original creation time when overwriting an existing agent.
    let created_at = state
        .config
        .agents
        .get(&name)
        .ok()
        .flatten()
        .map(|existing| existing.created_at)
        .unwrap_or_else(now_timestamp);
    let effort = input
        .effort
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty());
    if let Some(level) = &effort
        && ThinkingEffort::parse(level).is_none()
    {
        return Err(ApiError::bad_request(format!(
            "effort must be one of {}, or empty to inherit",
            ThinkingEffort::ALL
                .iter()
                .map(|level| level.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    let effort = effort.map(|level| ThinkingEffort::parse(&level).expect("validated effort"));
    let agent = Agent {
        name: name.clone(),
        system_prompt: input.system_prompt,
        model: input.model,
        provider: input.provider,
        fallbacks: input.fallbacks,
        description: input.description,
        permissions: input.permissions,
        thinking: input.thinking,
        effort,
        created_at,
        updated_at: now_timestamp(),
    };
    state
        .config
        .agents
        .save(&agent)
        .map_err(|error| ApiError::internal(format!("{error:#}")))?;
    let saved = state
        .config
        .agents
        .get(&name)
        .map_err(|error| ApiError::internal(format!("{error:#}")))?
        .ok_or_else(|| ApiError::internal("saved agent could not be read back"))?;
    Ok(Json(saved))
}

pub(crate) async fn delete_one(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    check_name(&name)?;
    match state.config.agents.delete(&name) {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(ApiError::not_found(format!("no agent named '{name}'"))),
        Err(error) => Err(ApiError::internal(format!("{error:#}"))),
    }
}
