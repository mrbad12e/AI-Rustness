//! Unit tests for `chat`.

use super::*;
use store::StoredMessage;

fn stored(seq: i64, role: &str, content: Option<&str>) -> StoredMessage {
    StoredMessage {
        seq,
        role: role.to_string(),
        content: content.map(str::to_string),
        reasoning_content: None,
        tool_calls_json: None,
        tool_call_id: None,
        tool_name: None,
        is_error: false,
        assets: Vec::new(),
    }
}

fn session_at(cwd: &str, system_prompt: &str) -> store::Session {
    store::Session {
        id: "s".to_string(),
        title: String::new(),
        provider: "test".to_string(),
        base_url: "http://localhost/v1".to_string(),
        dialect: "openai".to_string(),
        model: "model-a".to_string(),
        cwd: cwd.to_string(),
        system_prompt: system_prompt.to_string(),
        options_json: "{}".to_string(),
        context_summary: String::new(),
        compacted_until: -1,
        context_window: 0,
        permissions: vec![],
        sandbox_grants: vec![],
        parent_id: String::new(),
        agent: String::new(),
        created_at: String::new(),
        updated_at: String::new(),
    }
}

#[derive(Default)]
struct Recorded {
    content: String,
    reasoning: String,
    /// Whether the streamed blocks were closed, which only `finish` does.
    ended: Vec<&'static str>,
}

impl ChatObserver for Recorded {
    fn thinking_delta(&mut self, text: &str) {
        self.reasoning.push_str(text);
    }

    fn assistant_delta(&mut self, text: &str) {
        self.content.push_str(text);
    }

    fn thinking_end(&mut self) {
        self.ended.push("thinking");
    }

    fn assistant_end(&mut self) {
        self.ended.push("assistant");
    }
}

/// Removes a test database and SQLite's sidecar files when the test ends.
struct TempDb(std::path::PathBuf);

impl Drop for TempDb {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm"] {
            let mut path = self.0.clone().into_os_string();
            path.push(suffix);
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Removes a test directory when the test ends, including when it panics part
/// way through an assertion.
struct TempDir(std::path::PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

mod admin;
mod compaction;
mod global_instructions;
mod grants;
mod handoff;
mod history_build;
mod launch_dir;
mod options;
mod policy;
mod prompt;
mod reasoning;
mod responses_tests;
mod settings;
mod steering;
mod stream_tests;
mod usage_tests;
