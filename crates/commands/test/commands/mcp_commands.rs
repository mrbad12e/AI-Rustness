use super::*;

#[test]
fn mcp_subcommands_parse_to_the_right_actions() {
    assert_eq!(
        Command::parse("/mcp search filesystem"),
        Some(Command::Mcp(McpAction::Search("filesystem".to_string())))
    );
    assert_eq!(
        Command::parse("/mcp inspect io.github.User/mcp-filesystem"),
        Some(Command::Mcp(McpAction::Inspect(
            "io.github.User/mcp-filesystem".to_string()
        )))
    );
    assert_eq!(
        Command::parse("/mcp add io.github.User/mcp-filesystem"),
        Some(Command::Mcp(McpAction::Add {
            name: "io.github.User/mcp-filesystem".to_string(),
            global: false,
        }))
    );
    // `--global` may lead or trail, and the bare word works too: a flag is
    // normally written first, but `add <name> --global` is the natural mistake.
    for line in [
        "/mcp add --global fs-server",
        "/mcp add fs-server --global",
        "/mcp add global fs-server",
        "/mcp add fs-server global",
    ] {
        assert_eq!(
            Command::parse(line),
            Some(Command::Mcp(McpAction::Add {
                name: "fs-server".to_string(),
                global: true,
            })),
            "{line}"
        );
    }
    // `--project` is the default, and it overrides an earlier `--global`.
    assert_eq!(
        Command::parse("/mcp add --global fs-server --project"),
        Some(Command::Mcp(McpAction::Add {
            name: "fs-server".to_string(),
            global: false,
        }))
    );
    // A second positional is a usage error, not a silently dropped word.
    assert!(matches!(
        Command::parse("/mcp add fs-server extra"),
        Some(Command::Mcp(McpAction::Unknown(_)))
    ));
    assert_eq!(
        Command::parse("/mcp list"),
        Some(Command::Mcp(McpAction::List))
    );
    assert_eq!(
        Command::parse("/mcp remove fs-server"),
        Some(Command::Mcp(McpAction::Remove("fs-server".to_string())))
    );
}

#[test]
fn the_mcp_palette_offers_exactly_the_verbs_the_parser_accepts() {
    let names: Vec<&str> = subcommands("/mcp").iter().map(|verb| verb.name).collect();
    assert_eq!(names, vec!["search", "inspect", "add", "list", "remove"]);
    // Every completed verb must parse to a real action: a palette that offers a
    // word the command rejects is worse than no palette at all.
    for verb in subcommands("/mcp") {
        let line = if verb.arguments.is_empty() {
            format!("/mcp {}", verb.name)
        } else {
            format!("/mcp {} placeholder", verb.name)
        };
        assert!(
            !matches!(
                Command::parse(&line),
                Some(Command::Mcp(McpAction::Unknown(_)))
            ),
            "{line} is offered by the palette but rejected by the parser"
        );
    }
    // A command whose arguments are free-form has no verb list to complete.
    assert!(subcommands("/agents").is_empty());
}

#[test]
fn bare_mcp_is_a_usage_error_not_a_prompt() {
    // Bare `/mcp` must not be treated as a normal prompt: it names the five
    // subcommands.
    assert_eq!(
        Command::parse("/mcp"),
        Some(Command::Mcp(McpAction::Unknown(
            "/mcp: missing subcommand. Usage: /mcp <search|inspect|add|list|remove> <name>"
                .to_string()
        )))
    );
    assert_eq!(
        Command::parse("/mcp bogus"),
        Some(Command::Mcp(McpAction::Unknown(
            "/mcp: unknown subcommand 'bogus'. Usage: /mcp <search|inspect|add|list|remove> <name>"
                .to_string()
        )))
    );
    // Missing required argument is a usage error.
    assert_eq!(
        Command::parse("/mcp search"),
        Some(Command::Mcp(McpAction::Unknown(
            "/mcp search <term>: missing search term".to_string()
        )))
    );
    assert_eq!(
        Command::parse("/mcp add"),
        Some(Command::Mcp(McpAction::Unknown(
            "/mcp add <name> [--global]: missing server name".to_string()
        )))
    );
}

#[test]
fn mcp_appears_in_commands_and_help() {
    assert!(
        COMMANDS.iter().any(|spec| spec.name == "/mcp"),
        "/mcp is missing from COMMANDS"
    );
    let help = help_text();
    assert!(help.contains("/mcp"), "/mcp missing from /help: {help}");
    assert!(help.contains("search|inspect|add|list|remove"), "{help}");
}
