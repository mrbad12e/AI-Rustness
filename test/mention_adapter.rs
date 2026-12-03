//! Unit tests for the binary's `@`-mention adapter.
//!
//! The tokenizer and block formats are covered in the `mentions` crate. These
//! exercise the wiring the binary owns: turning a loaded agent into an
//! attachment and seeding the palette.

use std::fs;
use std::path::PathBuf;

use crate::mentions::*;

fn scratch_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "my-rust-harness-mention-adapter-{}-{}",
        std::process::id(),
        name
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn an_agent_definition_expands_through_the_adapter() {
    let dir = scratch_dir("agent-expand");
    let agents = [AgentInfo::new(
        "reviewer",
        "reviews code",
        "You are a strict code reviewer.",
    )];

    let expanded = expand_mentions_with("@reviewer please", &dir, &agents);

    assert!(expanded.warnings.is_empty(), "{:?}", expanded.warnings);
    assert!(expanded.text.contains("<agent name=\"reviewer\""));
    assert!(expanded.text.contains("You are a strict code reviewer."));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_file_mention_still_expands_when_agents_are_present() {
    let dir = scratch_dir("file-with-agents");
    fs::write(dir.join("main.rs"), "fn main() {}").unwrap();
    let agents = [AgentInfo::new("reviewer", "reviews code", "prompt")];

    let expanded = expand_mentions_with("look at @main.rs", &dir, &agents);

    assert!(expanded.text.contains("<file path=\"main.rs\">"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn palette_entries_include_agents_then_project_files() {
    let dir = scratch_dir("palette");
    fs::write(dir.join("main.rs"), "").unwrap();
    let agents = [AgentInfo::new("reviewer", "reviews code", "prompt")];

    let entries = collect_entries(&dir, &agents, 100);

    assert_eq!(entries[0].kind, mentions::MentionKind::Agent);
    assert!(entries.iter().any(|entry| entry.target == "main.rs"));
    let _ = fs::remove_dir_all(&dir);
}