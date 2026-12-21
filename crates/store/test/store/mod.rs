//! Unit tests for `store`.

use super::*;
use crate::messages::{DEFAULT_TITLE_LEN, derive_title};
use permissions::{AccessGrant, Rule};
use rusqlite::params;
use std::fs;
use std::path::PathBuf;
use uuid::Uuid;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("my-rust-harness-test-{}-{}", tag, Uuid::now_v7()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn db(&self) -> PathBuf {
        self.0.join("harness.db")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn new_session(store: &mut Store, model: &str) -> Session {
    store
        .create_session(NewSession {
            provider: "test",
            base_url: "http://localhost/v1",
            model,
            cwd: "/tmp",
            system_prompt: "You are a test.",
            options_json: r#"{"thinking":false}"#,
            context_window: 0,
            permissions: &[],
            ..NewSession::default()
        })
        .unwrap()
}

const ASSISTANT_CALLS: &str = r#"[{"id":"c1","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"x\"}"}}]"#;

mod admin;
mod assets;
mod compaction;
mod concurrency;
mod context_window;
mod create_session;
mod listing;
mod messages_tests;
mod migrations;
mod repair;
mod resolution;
mod rewind;
mod session_settings;
mod system_prompt;
mod usage;
