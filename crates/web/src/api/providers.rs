//! Provider/model discovery for the dashboard. Credentials are loaded from
//! the same local credential file used by the CLI and are never returned.

use axum::Json;
use axum::extract::{Path, State};
use serde::Serialize;

use crate::{ApiError, AppState};

#[derive(Serialize)]
pub(crate) struct ProviderSummary {
    name: String,
    base_url: String,
}

#[derive(Serialize)]
pub(crate) struct ModelSummary {
    id: String,
}

pub(crate) async fn list(
    State(_state): State<AppState>,
) -> Result<Json<Vec<ProviderSummary>>, ApiError> {
    let providers = app::config::load_config()
        .map_err(|error| ApiError::internal(format!("could not load provider config: {error}")))?;
    let mut result: Vec<_> = providers
        .into_iter()
        .map(|(name, config)| ProviderSummary {
            name,
            base_url: config.base_url,
        })
        .collect();
    result.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Json(result))
}

pub(crate) async fn models(
    State(_state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<Vec<ModelSummary>>, ApiError> {
    let providers = app::config::load_config()
        .map_err(|error| ApiError::internal(format!("could not load provider config: {error}")))?;
    let provider = providers
        .get(&name)
        .ok_or_else(|| ApiError::not_found(format!("no provider named '{name}'")))?;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(12))
        .build()
        .map_err(ApiError::internal)?;
    let models = app::models::fetch_models_timeout(
        &client,
        &provider.base_url,
        &provider.key,
        provider.dialect(),
    )
    .await
    .map_err(|error| ApiError::bad_request(format!("could not fetch models: {error}")))?;
    Ok(Json(
        models
            .data
            .into_iter()
            .map(|model| ModelSummary { id: model.id })
            .collect(),
    ))
}
