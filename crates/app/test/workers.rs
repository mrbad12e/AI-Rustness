//! Tests for the worker roster: parsing, overlay, and the provider filter.

use std::fs;
use std::path::PathBuf;

use crate::workers::{load, parse, read, text_models};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "my-rust-harness-workers-{}-{name}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn parses_use_cases_providers_and_models() {
    let roster = parse(
        r#"{
            "text": { "nvidia": ["nemotron-3.5", "llama-3.1"], "openai": ["gpt-4o"] },
            "image": { "nvidia": ["flux-1"] }
        }"#,
    )
    .expect("a well-formed roster");
    assert_eq!(
        roster.get("text").unwrap().get("nvidia").unwrap(),
        &vec!["nemotron-3.5".to_string(), "llama-3.1".to_string()]
    );
    assert_eq!(roster.get("image").unwrap().len(), 1);
    assert!(parse("not json").is_err());
}

#[test]
fn an_empty_provider_or_model_name_is_refused() {
    assert!(parse(r#"{"text": {"": ["gpt-4o"]}}"#).is_err());
    assert!(parse(r#"{"text": {"openai": [""]}}"#).is_err());
    assert!(
        parse(r#"{"text": {"openai": []}}"#).is_ok(),
        "no models is a legal empty list"
    );
}

#[test]
fn a_missing_file_is_empty_and_a_malformed_one_names_itself() {
    let dir = scratch("read");
    let missing = dir.join("workers.json");
    assert!(read(&missing).unwrap().is_empty());

    let broken = dir.join("broken.json");
    fs::write(&broken, "{ not json").unwrap();
    let error = read(&broken).expect_err("malformed");
    assert!(error.contains("broken.json"), "{error}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_project_roster_overlays_the_users_per_provider() {
    let dir = scratch("overlay");
    let home = dir.join("home");
    let launch = dir.join("launch");
    fs::create_dir_all(home.join(".agents")).unwrap();
    fs::create_dir_all(launch.join(".agents")).unwrap();
    fs::write(
        home.join(".agents/workers.json"),
        r#"{"text": {"nvidia": ["nemotron"], "openai": ["gpt-4o"]}}"#,
    )
    .unwrap();
    fs::write(
        launch.join(".agents/workers.json"),
        r#"{"text": {"nvidia": ["nemotron-3.5"], "local": ["qwen"]}}"#,
    )
    .unwrap();

    // `load` reads `$HOME`, so point it at this scratch home for the assertion.
    // SAFETY: `set_var` is unsafe only because it races with concurrent readers;
    // this test is the only one in this file touching `HOME`.
    let previous = std::env::var("HOME").ok();
    unsafe { std::env::set_var("HOME", &home) };
    let loaded = load(&launch.display().to_string()).unwrap();
    match previous {
        Some(previous) => unsafe { std::env::set_var("HOME", previous) },
        None => unsafe { std::env::remove_var("HOME") },
    }

    let text = loaded.get("text").expect("text use case");
    assert_eq!(
        text.get("nvidia").unwrap(),
        &vec!["nemotron-3.5".to_string()]
    );
    assert_eq!(text.get("openai").unwrap(), &vec!["gpt-4o".to_string()]);
    assert_eq!(text.get("local").unwrap(), &vec!["qwen".to_string()]);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn text_models_only_names_providers_this_machine_has_saved() {
    let roster = parse(
        r#"{
            "text": { "nvidia": ["nemotron"], "stale": ["ghost"] },
            "image": { "nvidia": ["flux"] }
        }"#,
    )
    .unwrap();
    let known = vec!["nvidia".to_string()];
    let models = text_models(&roster, &known);
    assert_eq!(models.len(), 1);
    assert_eq!(models.get("nvidia").unwrap(), &vec!["nemotron".to_string()]);
    assert!(!models.contains_key("stale"), "no credential, no candidate");
    assert!(
        !models.contains_key("image"),
        "only the text use case is offered"
    );
}
