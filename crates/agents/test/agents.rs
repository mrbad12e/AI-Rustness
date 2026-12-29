//! Unit tests for `agents`.

use super::*;
use anyhow::Result;
use std::fs;
use std::path::PathBuf;
use uuid::Uuid;

/// A unique directory under the system temp directory, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("my-rust-harness-agents-{}-{}", tag, Uuid::now_v7()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn store(&self) -> AgentStore {
        AgentStore::at(self.0.clone())
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn project_agent_shadows_global_agent_without_mutating_global_store() -> Result<()> {
    let global = TempDir::new("global");
    let project = TempDir::new("project");
    let global_store = global.store();
    let project_store = AgentStore::for_project(&project.0);
    global_store.save(&Agent::new("reviewer", "global", "global")?)?;
    project_store.save(&Agent::new("reviewer", "project", "project")?)?;

    let resolved = AgentStore::resolve(&project.0, &global_store, "reviewer")?.unwrap();
    assert_eq!(resolved.0.system_prompt, "project");
    assert_eq!(resolved.1, AgentScope::Project);
    assert_eq!(
        global_store.get("reviewer")?.unwrap().system_prompt,
        "global"
    );
    assert!(project_store.delete("reviewer")?);
    assert_eq!(
        global_store.get("reviewer")?.unwrap().system_prompt,
        "global"
    );
    Ok(())
}

#[test]
fn validate_name_rejects_bad_names() {
    assert!(validate_name("").is_err());
    assert!(validate_name("../etc/passwd").is_err());
    assert!(validate_name("a/b").is_err());
    assert!(validate_name("a\\b").is_err());
    assert!(validate_name("a b").is_err());
    assert!(validate_name("code-reviewer").is_ok());
    assert!(validate_name("my_agent_42").is_ok());
}

#[test]
fn store_roundtrips_agents() -> Result<()> {
    let temp = TempDir::new("roundtrip");
    let store = temp.store();
    let agent = Agent::new(
        "reviewer",
        "Review code carefully.",
        "Code review assistant",
    )?;
    store.save(&agent)?;

    let loaded = store.get("reviewer")?;
    assert!(loaded.is_some());
    let loaded = loaded.unwrap();
    assert_eq!(loaded.name, "reviewer");
    assert_eq!(loaded.system_prompt, "Review code carefully.");
    assert_eq!(loaded.description, "Code review assistant");

    let list = store.list()?;
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "reviewer");

    let deleted = store.delete("reviewer")?;
    assert!(deleted);
    assert!(store.get("reviewer")?.is_none());
    Ok(())
}

#[test]
fn save_refreshes_updated_at_and_ignores_temporary_files() -> Result<()> {
    let temp = TempDir::new("timestamps");
    let store = temp.store();
    let mut agent = Agent::new("writer", "Write clearly.", "Writing assistant")?;
    agent.updated_at = "0".to_string();
    store.save(&agent)?;

    let loaded = store.get("writer")?.unwrap();
    assert_ne!(loaded.updated_at, "0");
    assert_eq!(loaded.created_at, agent.created_at);

    // A leftover temporary file from an interrupted save must not be listed.
    fs::write(temp.0.join(".writer.stale.json.tmp"), "{")?;
    assert_eq!(store.list()?.len(), 1);
    Ok(())
}

#[test]
fn delete_missing_returns_false() -> Result<()> {
    let temp = TempDir::new("missing");
    let store = temp.store();
    assert!(!store.delete("nonexistent")?);
    Ok(())
}

#[test]
fn list_ignores_non_json_and_malformed() -> Result<()> {
    let temp = TempDir::new("malformed");
    fs::write(temp.0.join("notes.txt"), "not an agent")?;
    fs::write(temp.0.join("bad.json"), "{ not valid json")?;
    let store = temp.store();
    let agents = store.list()?;
    assert!(agents.is_empty());
    Ok(())
}

#[test]
fn list_rejects_a_file_whose_name_does_not_match() -> Result<()> {
    let temp = TempDir::new("mismatch");
    let agent = Agent::new("actual", "Prompt.", "Desc")?;
    let mut json = serde_json::to_string_pretty(&agent)?;
    json.push('\n');
    fs::write(temp.0.join("other.json"), json)?;
    let store = temp.store();
    assert!(store.list()?.is_empty());
    assert!(store.get("other").is_err());
    Ok(())
}

#[test]
fn loads_agents_saved_before_permissions_existed() -> Result<()> {
    let temp = TempDir::new("legacy");
    // Agent files written before the `permissions` field existed must keep
    // loading instead of being reported as malformed.
    let json = r#"{
  "name": "legacy",
  "system_prompt": "Old prompt.",
  "model": null,
  "provider": null,
  "description": "Saved by an older build",
  "created_at": "0",
  "updated_at": "0"
}
"#;
    fs::write(temp.0.join("legacy.json"), json)?;
    let store = temp.store();
    let agent = store.get("legacy")?.expect("legacy agent should load");
    assert!(agent.permissions.is_empty());
    assert!(agent.fallbacks.is_none());
    assert_eq!(store.list()?.len(), 1);
    Ok(())
}

#[test]
fn agent_fallbacks_round_trip_in_order() -> Result<()> {
    let temp = TempDir::new("fallbacks");
    let store = temp.store();
    let mut agent = Agent::new("explorer", "Explore.", "Explore code")?;
    agent.fallbacks = Some(vec![
        crate::AgentFallback {
            provider: "one".into(),
            model: "model-a".into(),
        },
        crate::AgentFallback {
            provider: "two".into(),
            model: "model-b".into(),
        },
    ]);
    store.save(&agent)?;
    let loaded = store.get("explorer")?.expect("agent should load");
    assert_eq!(loaded.fallbacks, agent.fallbacks);
    Ok(())
}

#[test]
fn save_rejects_invalid_names() -> Result<()> {
    let temp = TempDir::new("invalid");
    let store = temp.store();
    let agent = Agent {
        name: "../escape".to_string(),
        system_prompt: "Nope.".to_string(),
        model: None,
        provider: None,
        fallbacks: None,
        description: String::new(),
        permissions: Vec::new(),
        thinking: None,
        effort: None,
        created_at: "0".to_string(),
        updated_at: "0".to_string(),
    };
    assert!(store.save(&agent).is_err());
    assert_eq!(fs::read_dir(&temp.0)?.count(), 0);
    Ok(())
}
