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

/// Opens a store and a session, then hands them to [`handle`] together with the
/// options and the (empty) history it needs.
///
/// A guard rather than a tuple because `handle` borrows all four at once, so the
/// call has to happen here; `Drop` removes the database files even when the test
/// fails mid-way.
struct HandleCtx {
    store: Store,
    session: store::Session,
    path: std::path::PathBuf,
    options: SessionOptions,
}

impl HandleCtx {
    fn new() -> Self {
        let (store, session, path) = temp_store_and_session();
        Self {
            store,
            session,
            path,
            options: SessionOptions::default(),
        }
    }

    fn handle(&mut self, input: &str) -> Handled {
        let history = Vec::new();
        let mut cx =
            CommandContext::new(&mut self.options, &mut self.store, &self.session, &history)
                .unwrap();
        handle(input, &mut cx).unwrap()
    }
}

impl Drop for HandleCtx {
    fn drop(&mut self) {
        remove_db(&self.path);
    }
}

fn remove_db(path: &std::path::Path) {
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
    }
}

mod agent_commands;
mod cost_commands;
mod effort_feedback;
mod embed_command;
mod handling;
mod help;
mod loops;
mod mcp_commands;
mod memory_commands;
mod parsing;
mod schedule_commands;
mod skills;
mod workflows;
