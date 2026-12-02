use reqwest::Client;
use serde::Deserialize;

#[derive(Deserialize)]
pub struct ModelItem {
    pub id: String,
}

#[derive(Deserialize)]
pub struct ModelsResponse {
    pub data: Vec<ModelItem>,
}

pub async fn fetch_models(
    client: &Client,
    base_url: &str,
    api_key: &str,
) -> Result<ModelsResponse, Box<dyn std::error::Error>> {
    let clean_base = base_url.trim_end_matches('/');
    let models_url = format!("{}/models", clean_base);

    let mut req = client.get(&models_url);
    if !api_key.is_empty() {
        req = req.bearer_auth(api_key);
    }

    let res: ModelsResponse = req.send().await?.error_for_status()?.json().await?;
    Ok(res)
}
