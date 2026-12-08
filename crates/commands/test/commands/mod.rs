//! Unit tests for `commands`.

use super::*;

/// Opens a throwaway database with one session, for tests that need `handle`.
fn temp_store_and_session() -> (Store, store::Session, std::path::PathBuf) {
    let path = std::env::temp_dir().join(format!(
        "my-rust-harness-commands-test-{}-{}.db",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut store = Store::open(&path).unwrap();
    let session = store
        .create_session(store::NewSession {
            provider: "test",
            base_url: "http://localhost/v1",
            model: "test-model",
            cwd: "/tmp",
            system_prompt: "You are a test.",
            options_json: "{}",
            context_window: 0,
            permissions: &[],
            ..store::NewSession::default()
        })
        .unwrap();
    (store, session, path)
}

fn remove_db(path: &std::path::Path) {
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
    }
}


mod parsing;
mod skills;
mod loops;
mod agent_commands;
mod help;
mod handling;
mod memory_commands;
mod mcp_commands;
mod schedule_commands;
mod cost_commands;
