use super::*;

#[test]
fn parses_agent_subcommands() {
    assert_eq!(
        Command::parse("/agents"),
        Some(Command::Agent(AgentSubcommand::List))
    );
    assert_eq!(
        Command::parse("/agents code-reviewer"),
        Some(Command::Agent(AgentSubcommand::Activate(
            "code-reviewer".to_string()
        )))
    );
    assert_eq!(
        Command::parse("/agents add code-reviewer"),
        Some(Command::Agent(AgentSubcommand::Add(
            "code-reviewer".to_string()
        )))
    );
    assert_eq!(
        Command::parse("/agents remove code-reviewer"),
        Some(Command::Agent(AgentSubcommand::Remove(
            "code-reviewer".to_string()
        )))
    );
    assert_eq!(
        Command::parse("/agents show code-reviewer"),
        Some(Command::Agent(AgentSubcommand::Show(
            "code-reviewer".to_string()
        )))
    );
    assert_eq!(
        Command::parse("/agents edit code-reviewer"),
        Some(Command::Agent(AgentSubcommand::Edit(
            "code-reviewer".to_string()
        )))
    );
    assert_eq!(
        Command::parse("/agents add"),
        Some(Command::Agent(AgentSubcommand::Unknown(
            "/agents add <name>".to_string()
        )))
    );
    assert_eq!(
        Command::parse("/agents unknown-subcommand"),
        Some(Command::Agent(AgentSubcommand::Activate(
            "unknown-subcommand".to_string()
        )))
    );
}


