//! Workflow endpoints: list, view, create/update, delete.

use std::collections::HashMap;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::http::header::CONTENT_TYPE;
use axum::response::{IntoResponse, Response};
use commands::Workflow;
use serde::{Deserialize, Serialize};

use crate::{ApiError, AppState};

#[derive(Serialize)]
pub(crate) struct WorkflowSummary {
    name: String,
    description: String,
}

/// Body of `PUT /api/workflows/{name}`. Steps are plain command strings.
#[derive(Deserialize)]
pub(crate) struct WorkflowInput {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: String,
    steps: Vec<String>,
}

fn check_name(name: &str) -> Result<(), ApiError> {
    agents::validate_name(name)
        .map_err(|error| ApiError::bad_request(format!("invalid workflow name: {error:#}")))
}

pub(crate) async fn list(
    State(state): State<AppState>,
) -> Result<Json<Vec<WorkflowSummary>>, ApiError> {
    let items = state
        .config
        .workflows
        .list()
        .map_err(|error| ApiError::internal(format!("{error:#}")))?;
    Ok(Json(
        items
            .into_iter()
            .map(|item| WorkflowSummary {
                name: item.name,
                description: item.description,
            })
            .collect(),
    ))
}

pub(crate) async fn get_one(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    check_name(&name)?;
    let path = state
        .config
        .workflows
        .workflow_path(&name)
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    if !path.exists() {
        return Err(ApiError::not_found(format!("no workflow named '{name}'")));
    }
    let workflow = state
        .config
        .workflows
        .read(&name)
        .map_err(|error| ApiError::internal(format!("{error:#}")))?;
    if query.get("format").map(String::as_str) == Some("toml") {
        let text = toml::to_string_pretty(&workflow)
            .map_err(|error| ApiError::internal(format!("{error:#}")))?;
        return Ok(([(CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response());
    }
    Ok(Json(workflow).into_response())
}

pub(crate) async fn put_one(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(input): Json<WorkflowInput>,
) -> Result<Json<Workflow>, ApiError> {
    check_name(&name)?;
    if let Some(body_name) = &input.name
        && body_name != &name
    {
        return Err(ApiError::bad_request(
            "workflow name in the body does not match the URL",
        ));
    }
    let workflow = Workflow::new(name.clone(), input.description, input.steps);
    workflow
        .validate(&name)
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    let path = state
        .config
        .workflows
        .workflow_path(&name)
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    let result = if path.exists() {
        state.config.workflows.replace(&workflow)
    } else {
        state.config.workflows.save(&workflow)
    };
    result.map_err(|error| ApiError::internal(format!("{error:#}")))?;
    let saved = state
        .config
        .workflows
        .read(&name)
        .map_err(|error| ApiError::internal(format!("{error:#}")))?;
    Ok(Json(saved))
}

pub(crate) async fn delete_one(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    check_name(&name)?;
    match state.config.workflows.remove(&name) {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(ApiError::not_found(format!("no workflow named '{name}'"))),
        Err(error) => Err(ApiError::internal(format!("{error:#}"))),
    }
}
