use anyhow::Result;

pub(super) async fn handle_mcp(action: commands::McpAction) -> Result<String, String> {
    match action {
        commands::McpAction::Search(term) => app::mcp_cmd::mcp_search(&term).await,
        commands::McpAction::Inspect(name) => app::mcp_cmd::mcp_inspect(&name).await,
        commands::McpAction::Add { name, global } => {
            let scope = if global {
                app::mcp_cmd::Scope::Global
            } else {
                app::mcp_cmd::Scope::Project
            };
            app::mcp_cmd::mcp_add(&name, scope).await
        }
        commands::McpAction::List => app::mcp_cmd::mcp_list(),
        commands::McpAction::Remove(name) => app::mcp_cmd::mcp_remove(&name),
        commands::McpAction::Unknown(message) => Err(message),
    }
}
