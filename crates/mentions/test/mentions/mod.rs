//! Unit tests for `mentions`.

use std::fs;
use std::path::{Path, PathBuf};

use super::*;

fn scratch_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "my-rust-harness-mentions-{}-{}",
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

fn reviewer() -> AgentInfo {
    AgentInfo::new(
        "reviewer",
        "Reviews code for bugs",
        "You are a strict code reviewer.",
    )
}

// ---------------------------------------------------------------- expansion

fn filesystem_server() -> McpInfo {
    McpInfo::new(
        "fs",
        "server 'fs' (global config /home/u/.agents/mcp/fs.json, runs: mcp-fs --root /tmp)",
        vec![
            ToolInfo::new(
                "mcp__fs__read_file",
                "Read a file.",
                Some(r#"{"type":"object"}"#.to_string()),
            ),
            ToolInfo::new("mcp__fs__list_dir", "List a directory.", None),
        ],
    )
}


mod paths;
mod agent_mentions;
mod images;
mod mcp_mentions;
mod tokens;
mod ranking;
mod walking;
mod skills;
mod workflows;
