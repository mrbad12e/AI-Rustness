use super::*;

/// Initializes project instructions by writing an  file in the
/// current working directory with a template for coding agents. instructions by writing an `AGENTS.md` file in the
/// current working directory with a template for coding agents.
pub fn init_project() -> Result<PathBuf> {
    let cwd = std::env::current_dir()?;
    let path = cwd.join("AGENTS.md");

    if path.exists() {
        return Err(anyhow::anyhow!(
            "{} already exists; refusing to overwrite",
            path.display()
        ));
    }

    let template = r#"# AGENTS.md

Instructions for coding agents working in this project. Edit this file to
describe the project's conventions, commands, and expectations.

## Role

You are a helpful coding assistant working on this project. You have access
to tools for reading, writing, and editing files and running commands. Use
the tools when they help answer the user's request.

## Planning

For multi-step tasks, create a TODO list with `todo_add`, review it with
`todo_list`, and mark items completed with `todo_toggle` as you finish them.

When a task reaches a genuine fork where the user's preference decides — not a
question you can answer yourself — ask with `decision_ask` and wait for the
answer. Do not use it for questions you can answer on your own.

## Guidelines

- Read files before editing them; do not assume you know their contents.
- Prefer small, targeted edits over large rewrites.
- Run tests after making changes, and report any failures.
- Explain your reasoning briefly; do not dump raw tool output unless asked.
- If a task is ambiguous, ask clarifying questions instead of guessing.
"#;

    fs::write(&path, template)?;
    Ok(path)
}
