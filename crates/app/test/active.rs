//! Unit tests for the last-used model (`active.json`) helpers.

use std::fs;
use std::path::{Path, PathBuf};

use crate::config::{ActiveModel, load_active_at, save_active_at};

fn scratch_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "my-rust-harness-active-{}-{}",
        std::process::id(),
        name
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn cleanup(dir: &Path) {
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn active_model_round_trips_through_nested_path() {
    let dir = scratch_dir("round-trip");
    let path = dir.join("agents").join("active.json");

    assert!(load_active_at(&path).unwrap().is_none());

    let active = ActiveModel {
        provider: "nvidia".to_string(),
        base_url: "https://integrate.api.nvidia.com/v1".to_string(),
        model: "nvidia/nemotron-3.5-super-vl-120b-a12b".to_string(),
    };
    save_active_at(&path, &active).unwrap();

    assert!(path.exists());
    assert_eq!(load_active_at(&path).unwrap(), Some(active));

    cleanup(&dir);
}

#[test]
fn malformed_active_file_is_ignored() {
    let dir = scratch_dir("malformed");
    let path = dir.join("active.json");
    fs::write(&path, "{not json").unwrap();

    assert!(load_active_at(&path).unwrap().is_none());

    cleanup(&dir);
}
