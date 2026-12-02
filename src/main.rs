mod chat;
mod config;
mod models;
mod prompt;

use std::error::Error;

use crate::chat::run_chat;
use crate::config::save_provider_config;
use crate::models::fetch_models;
use crate::prompt::prompt;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let provider_name = prompt("Input provider name:")?;
    let base_url = prompt("Input base url:")?;
    let api_key = prompt("Input api key:")?;

    let client = reqwest::Client::new();

    let models_res = fetch_models(&client, &base_url, &api_key).await?;

    println!("\nModels for provider '{}':", provider_name);
    for (idx, m) in models_res.data.iter().enumerate() {
        println!("[{}] {}", idx, m.id);
    }

    let saved_path = save_provider_config(&provider_name, &base_url, &api_key)?;
    println!("\nĐã lưu cấu hình vào {}", saved_path.display());

    let chosen_idx_str = prompt("\nChọn số thứ tự model để chat (mặc định 0):")?;
    let chosen_idx: usize = chosen_idx_str.parse().unwrap_or(0);
    let model_id = models_res
        .data
        .get(chosen_idx)
        .ok_or("Số thứ tự model không hợp lệ")?
        .id
        .clone();

    run_chat(&client, &model_id, &base_url, &api_key).await?;

    Ok(())
}
