use axum::Json;
use axum::extract::State;
use serde::{Deserialize, Serialize};
use std::fs;

use crate::{ApiError, AppState};

#[derive(Serialize)]
pub(crate) struct MetadataDocument {
    path: String,
    contents: String,
}

#[derive(Deserialize)]
pub(crate) struct MetadataUpdate {
    contents: String,
}

fn metadata_path(state: &AppState) -> Result<std::path::PathBuf, ApiError> {
    let home = state
        .config
        .home
        .as_ref()
        .ok_or_else(|| ApiError::internal("home directory is unavailable"))?;
    Ok(home.join(".agents").join("api.json"))
}

pub(crate) async fn get(State(state): State<AppState>) -> Result<Json<MetadataDocument>, ApiError> {
    let path = metadata_path(&state)?;
    let contents = match fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "{}\n".to_string(),
        Err(error) => {
            return Err(ApiError::internal(format!(
                "could not read api.json: {error}"
            )));
        }
    };
    Ok(Json(MetadataDocument {
        path: path.to_string_lossy().into_owned(),
        contents,
    }))
}

pub(crate) async fn put(
    State(state): State<AppState>,
    Json(update): Json<MetadataUpdate>,
) -> Result<Json<MetadataDocument>, ApiError> {
    let parsed: serde_json::Value = serde_json::from_str(&update.contents)
        .map_err(|error| ApiError::bad_request(format!("invalid JSON: {error}")))?;
    if !parsed.is_object() {
        return Err(ApiError::bad_request("api.json must contain a JSON object"));
    }
    let path = metadata_path(&state)?;
    let parent = path
        .parent()
        .ok_or_else(|| ApiError::internal("api.json has no parent directory"))?;
    fs::create_dir_all(parent).map_err(|error| {
        ApiError::internal(format!("could not create .agents directory: {error}"))
    })?;
    let mut contents = update.contents;
    if !contents.ends_with('\n') {
        contents.push('\n');
    }
    fs::write(&path, &contents)
        .map_err(|error| ApiError::internal(format!("could not write api.json: {error}")))?;
    Ok(Json(MetadataDocument {
        path: path.to_string_lossy().into_owned(),
        contents,
    }))
}
